# A dedicated staging peer. Install signed software and enroll it separately.
variable "actions_runner" {
  type = object({
    ami_id                 = string
    subnet_id              = string
    peer_security_group_id = string
  })
  description = "Optional staging runner. Supply a trusted ARM64 Ubuntu AMI with SSM Agent, a private subnet and a dedicated API peer security group."
  default     = null
}

locals {
  runner = var.actions_runner == null ? {} : { staging = var.actions_runner }
}

data "aws_subnet" "runner" {
  for_each = local.runner
  id       = each.value.subnet_id
}

resource "aws_security_group" "runner" {
  for_each    = local.runner
  name_prefix = "crab-actions-"
  vpc_id      = data.aws_subnet.runner[each.key].vpc_id
  description = "Dedicated staging runner with private Cellar and HTTPS access"
}

resource "aws_vpc_security_group_ingress_rule" "runner" {
  for_each                     = local.runner
  security_group_id            = aws_security_group.runner[each.key].id
  referenced_security_group_id = each.value.peer_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 8789
  to_port                      = 8789
}

resource "aws_vpc_security_group_egress_rule" "peer" {
  for_each                     = local.runner
  security_group_id            = aws_security_group.runner[each.key].id
  referenced_security_group_id = each.value.peer_security_group_id
  ip_protocol                  = "tcp"
  from_port                    = 8789
  to_port                      = 8789
}

resource "aws_vpc_security_group_ingress_rule" "api" {
  for_each                     = local.runner
  security_group_id            = each.value.peer_security_group_id
  referenced_security_group_id = aws_security_group.runner[each.key].id
  ip_protocol                  = "tcp"
  from_port                    = 8789
  to_port                      = 8789
}

resource "aws_vpc_security_group_egress_rule" "https" {
  for_each          = local.runner
  security_group_id = aws_security_group.runner[each.key].id
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
  cidr_ipv4         = "0.0.0.0/0"
}

resource "aws_iam_role" "runner" {
  for_each    = local.runner
  name_prefix = "crab-actions-"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "ec2.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iam_role_policy" "runner_storage" {
  for_each = local.runner
  role     = aws_iam_role.runner[each.key].id
  policy   = data.aws_iam_policy_document.storage.json
}

# Modern SSM Agent uses message channels. Avoid granting Parameter Store reads.
resource "aws_iam_role_policy" "runner_ssm" {
  for_each = local.runner
  role     = aws_iam_role.runner[each.key].name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect = "Allow"
      Action = [
        "ssm:UpdateInstanceInformation",
        "ssmmessages:CreateControlChannel", "ssmmessages:OpenControlChannel",
        "ssmmessages:CreateDataChannel", "ssmmessages:OpenDataChannel"
      ]
      Resource = "*"
    }]
  })
}

resource "aws_iam_instance_profile" "runner" {
  for_each    = local.runner
  name_prefix = "crab-actions-"
  role        = aws_iam_role.runner[each.key].name
}

resource "aws_instance" "runner" {
  for_each                    = local.runner
  ami                         = each.value.ami_id
  instance_type               = "m7g.xlarge"
  subnet_id                   = each.value.subnet_id
  associate_public_ip_address = false
  iam_instance_profile        = aws_iam_instance_profile.runner[each.key].name
  vpc_security_group_ids      = [aws_security_group.runner[each.key].id]

  metadata_options {
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }
  root_block_device {
    encrypted   = true
    volume_type = "gp3"
    volume_size = 100
  }
  tags = { CrabActionsQualification = "staging" }
}

# No caller-supplied shell or paths. Grant the verifier only this document and host.
resource "aws_ssm_document" "runner" {
  for_each      = local.runner
  name          = "CrabActions-${aws_instance.runner[each.key].id}"
  document_type = "Command"
  content = jsonencode({
    schemaVersion = "2.2"
    description   = "Check or restart the staging Crab Actions service"
    parameters = {
      operation = { type = "String", allowedValues = ["check", "restart"] }
    }
    mainSteps = [{
      action = "aws:runShellScript"
      name   = "runner"
      inputs = {
        timeoutSeconds = "180"
        runCommand = [<<-SCRIPT
          set -eu
          unit=crab-actions-runner.service
          server() { runuser -u crab-runner -- /opt/crab-runner/crab-server --config /etc/crab-runner/runner.toml "$@"; }
          systemctl is-active --quiet "$unit"
          if [ "{{ operation }}" = restart ]; then systemctl restart "$unit"; fi
          for i in $(seq 1 45); do
            if server healthcheck >/dev/null 2>&1; then break; fi
            sleep 2
          done
          server healthcheck >/dev/null
          slots=$(server cells capacity --json --live | jq -er '.admission.actions_slots')
          source=$(server cells runtime | jq -er '.build.source_revision')
          invocation=$(systemctl show "$unit" -p InvocationID --value)
          storage=$(python3 -c 'import tomllib; print(tomllib.load(open("/etc/crab-runner/runner.toml", "rb"))["storage"]["url"])')
          jq -n --arg storage "$storage" --arg source "$source" --arg invocation "$invocation" --argjson slots "$slots" '{storage:$storage,source:$source,invocation:$invocation,slots:$slots}'
        SCRIPT
        ]
      }
    }]
  })
}

output "actions_runner" {
  description = "Staging runner instance, management source CIDR and restricted Systems Manager document."
  value = one([for key, host in aws_instance.runner : {
    instance_id = host.id
    cidr        = "${host.private_ip}/32"
    document    = aws_ssm_document.runner[key].name
  }])
}
