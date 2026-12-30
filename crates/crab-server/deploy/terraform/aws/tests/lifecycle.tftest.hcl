mock_provider "aws" {}

override_resource {
  target          = aws_s3_bucket.repositories
  override_during = plan
  values = {
    arn = "arn:aws:s3:::test-crab-server"
  }
}

override_data {
  target = data.aws_iam_policy_document.pod_identity_trust
  values = {
    json = "{}"
  }
}

override_data {
  target = data.aws_iam_policy_document.storage
  values = {
    json = "{}"
  }
}

variables {
  region       = "us-west-2"
  cluster_name = "test-cluster"
  bucket_name  = "test-crab-server"
}

run "hardens_the_storage_boundary" {
  command = plan

  assert {
    condition = (
      aws_s3_bucket_public_access_block.repositories.block_public_acls == true &&
      aws_s3_bucket_public_access_block.repositories.block_public_policy == true &&
      aws_s3_bucket_public_access_block.repositories.ignore_public_acls == true &&
      aws_s3_bucket_public_access_block.repositories.restrict_public_buckets == true
    )
    error_message = "S3 public-access protections must all remain enabled."
  }

  assert {
    condition     = one(aws_s3_bucket_ownership_controls.repositories.rule).object_ownership == "BucketOwnerEnforced"
    error_message = "S3 object ownership must remain enforced by the bucket owner."
  }

  assert {
    condition     = one(one(aws_s3_bucket_server_side_encryption_configuration.repositories.rule).apply_server_side_encryption_by_default).sse_algorithm == "AES256"
    error_message = "S3 objects must retain default server-side encryption."
  }

  assert {
    condition     = one(aws_s3_bucket_versioning.repositories.versioning_configuration).status == "Enabled"
    error_message = "S3 object versioning must remain enabled."
  }
}

run "binds_pod_identity_to_the_server" {
  command = plan

  assert {
    condition = (
      aws_eks_pod_identity_association.server.cluster_name == var.cluster_name &&
      aws_eks_pod_identity_association.server.namespace == var.namespace &&
      aws_eks_pod_identity_association.server.service_account == var.service_account_name
    )
    error_message = "EKS Pod Identity must bind the expected cluster, namespace, and ServiceAccount."
  }
}

run "bounds_recovery_versions_and_multipart_uploads" {
  command = plan

  assert {
    condition = one([
      for rule in aws_s3_bucket_lifecycle_configuration.repositories.rule :
      one(rule.noncurrent_version_expiration).noncurrent_days
      if rule.id == "expire-noncurrent-recovery-versions"
    ]) == 90
    error_message = "S3 must retain noncurrent Crab-root versions for the configured recovery window."
  }

  assert {
    condition = one([
      for rule in aws_s3_bucket_lifecycle_configuration.repositories.rule :
      one(rule.abort_incomplete_multipart_upload).days_after_initiation
      if rule.id == "abort-incomplete-multipart-uploads"
    ]) == 1
    error_message = "S3 must abort Crab-root multipart uploads left incomplete for one day."
  }
}

run "preserves_the_scim_directory_during_auth_cleanup" {
  command = plan

  assert {
    condition = toset([
      for rule in aws_s3_bucket_lifecycle_configuration.repositories.rule : one(rule.filter).prefix
      if length(rule.expiration) != 0
      ]) == toset([
      for path in ["flows", "git-tokens", "identity-sessions", "preflight", "sessions"] :
      "${var.root_prefix}/.crab/http-server/v1/auth/${path}/"
    ])
    error_message = "Current objects may expire only in the five short-lived auth namespaces."
  }

  assert {
    condition = alltrue([
      for rule in aws_s3_bucket_lifecycle_configuration.repositories.rule :
      rule.status == "Enabled" && one(rule.expiration).days == 1 &&
      one(rule.noncurrent_version_expiration).noncurrent_days == 1
      if length(rule.expiration) != 0
    ])
    error_message = "Short-lived auth objects and their previous versions must expire after one day."
  }
}

run "grants_only_runtime_storage_actions" {
  command = plan

  variables {
    root_prefix = "tenants/private"
  }

  assert {
    condition = toset(local.bucket_list_actions) == toset([
      "s3:ListBucket",
    ])
    error_message = "The pod identity may list objects only through the prefix-restricted ListBucket action."
  }

  assert {
    condition = toset(local.object_actions) == toset([
      "s3:AbortMultipartUpload",
      "s3:DeleteObject",
      "s3:GetObject",
      "s3:PutObject",
    ])
    error_message = "The pod identity must grant exactly the object operations used by Crab and object_store multipart uploads."
  }

  assert {
    condition = one([
      for statement in data.aws_iam_policy_document.storage.statement : {
        effect    = statement.effect
        actions   = toset(statement.actions)
        resources = toset(statement.resources)
      }
      if contains(statement.actions, "s3:GetObjectVersion")
      ]) == {
      effect    = "Allow"
      actions   = toset(["s3:GetObjectVersion"])
      resources = toset(["arn:aws:s3:::test-crab-server/tenants/private/*/v2/root"])
    }
    error_message = "The pod identity must read exact repository root versions without access to other object versions."
  }
}

run "denies_insecure_storage_transport" {
  command = plan

  assert {
    condition = local.secure_transport_conditions == {
      "aws:PrincipalIsAWSService" = "false"
      "aws:SecureTransport"       = "false"
    }
    error_message = "The S3 bucket policy must deny non-service-principal requests made without TLS."
  }
}

run "rejects_an_unsafe_recovery_window" {
  command = plan

  variables {
    recovery_version_retention_days = 29
  }

  expect_failures = [var.recovery_version_retention_days]
}

run "omits_runner_by_default" {
  command = plan
  assert {
    condition     = length(aws_instance.runner) == 0 && length(aws_ssm_document.runner) == 0
    error_message = "Ordinary installations must not create staging resources."
  }
}

run "private_actions_host" {
  command = plan
  variables {
    actions_runner = {
      ami_id                 = "ami-0123456789abcdef0"
      subnet_id              = "subnet-0123456789abcdef0"
      peer_security_group_id = "sg-0123456789abcdef0"
    }
  }
  assert {
    condition = (
      !aws_instance.runner["staging"].associate_public_ip_address &&
      aws_instance.runner["staging"].metadata_options[0].http_tokens == "required" &&
      aws_instance.runner["staging"].root_block_device[0].encrypted &&
      aws_vpc_security_group_ingress_rule.runner["staging"].referenced_security_group_id == var.actions_runner.peer_security_group_id &&
      aws_vpc_security_group_ingress_rule.runner["staging"].from_port == 8789 &&
      aws_vpc_security_group_ingress_rule.runner["staging"].to_port == 8789
    )
    error_message = "The runner must be private, encrypted and limited to API peer ingress."
  }
}
