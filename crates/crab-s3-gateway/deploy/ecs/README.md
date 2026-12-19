# ECS Fargate deployment profile

Use [the CloudFormation template](crab-s3-gateway.yaml) to evaluate
two gateway tasks in an existing VPC. The profile still needs live AWS
qualification.

```text
Client → internal HTTPS load balancer :443
           ├─ S3 :8080 → Fargate tasks → backend bucket
           └─ Health checks :8081 → private management listener
```

| Supplied by you | Created by the stack |
| --- | --- |
| ECS cluster, VPC, subnets and security groups | Load balancer and two-task Fargate service |
| ACM certificate, backend bucket and Secrets Manager values | ECR repository, task and execution roles, retained logs |

## Prepare task storage and credentials

The task uses an immutable `sha256:` image digest, a read-only root filesystem,
all Linux capabilities dropped, separate bounded scratch/cache volumes, a
45-second target deregistration delay, and a 100% minimum healthy deployment.
ECS retrieves the two secret
values with the execution role.

The task's entrypoint writes them as protected
files in the disposable scratch volume, unsets the injected environment
variables, and only then starts the gateway:

- `ConfigSecretArn` contains the complete validated TOML configuration. Its
  `secret_key_file` must be `/var/lib/crab/tmp/client-secret`, and its
  `[cache].directory` must be `/var/lib/crab/cache-volume/cache`.
- `GatewayCredentialSecretArn` contains the client S3 credential secret only.
  Backend object-store access uses the task role's container credential chain;
  backend keys must not be placed in either secret.

The existing security groups must allow the selected client sources to the ALB
on 443, ALB-to-task traffic on 8080 and the target health probe on 8081, and task egress to the backend, ECR,
Secrets Manager, CloudWatch Logs, and the configured KMS keys.

The management
port 8081 is not exposed by the load balancer. The ALB terminates TLS and
forwards the original S3 path and query to the gateway; configure the
certificate and DNS name for the client hostname used in SigV4 signing.

## Validate and deploy

Use a clean checkout and the same image digest that passed the packaged-image
qualification. The parameter example contains placeholders only:

```sh
aws cloudformation validate-template \
  --template-body file://crates/crab-s3-gateway/deploy/ecs/crab-s3-gateway.yaml

aws cloudformation deploy \
  --template-file crates/crab-s3-gateway/deploy/ecs/crab-s3-gateway.yaml \
  --stack-name crab-s3-gateway \
  --capabilities CAPABILITY_NAMED_IAM \
  --parameter-overrides file://crates/crab-s3-gateway/deploy/ecs/parameters.example.json
```

Before deployment, push the qualified image to the output ECR repository and
replace `ImageDigest` with the complete digest. Confirm that the task CPU and
memory are a valid Fargate combination, that service and load-balancer subnets
span at least two availability zones, and that the gateway TOML names the
existing Crab bucket/prefix selected by `BackendBucketName` and
`BackendPrefix`.

Keep the backend bucket and prefix outside this stack's
deletion scope.

Inspect the rollout and endpoint without exposing secret values:

```sh
aws ecs describe-services --cluster CLUSTER_ARN --services crab-s3-gateway
aws ecs wait services-stable --cluster CLUSTER_ARN --services crab-s3-gateway
aws cloudformation describe-stacks --stack-name crab-s3-gateway \
  --query 'Stacks[0].Outputs'
aws logs tail /ecs/crab-s3-gateway --since 10m
```

Run the unchanged AWS CLI or SDK through the output HTTPS DNS name. Required
qualification still includes signed discovery, PUT/GET/range, multipart
completion, forced task replacement, active-transfer rolling upgrade,
credential rotation/revocation, and safe teardown. Those checks require a
dedicated AWS account and are not claimed by static template validation.

## Replacement and teardown

The ECS deployment circuit breaker rolls back an unhealthy revision while
retaining the previous task set. Stop one task only after another task is
healthy, then verify that durable upload state and completion receipts allow the
replacement to continue. Never use task-local scratch or cache as recovery
state.

Deleting the stack removes compute, load-balancer, IAM, and task-owned logging
resources according to their retention policies. The ECR repository is not
emptied automatically, and the existing ECS cluster, VPC, security groups,
Secrets Manager values, ACM certificate, backend bucket, and Crab repository
prefix remain caller-owned. Do not delete those resources as part of a gateway
incident or rollback.
