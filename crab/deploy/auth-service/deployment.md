# Deploy and develop Crab Auth

[Back to auth-service](README.md)

## Deployment Options

| Method | Best For | Directory |
|--------|----------|-----------|
| Docker | Any environment, Kubernetes | `./Dockerfile` |
| AWS Lambda + Terraform | AWS-native, serverless | `./terraform/` |
| AWS SAM | AWS developers familiar with SAM | `./sam/` |
| Cloud Run | GCP-native, serverless | `./cloudrun/` |

### AWS Lambda (Terraform)

```bash
cd crab/deploy/auth-service/terraform
cp terraform.tfvars.example terraform.tfvars
# Edit terraform.tfvars with your settings

terraform init
terraform plan
terraform apply
```

Terraform builds the Lambda zip locally, including Python dependencies and the
Linux `crab-auth-receive` and `crab-auth-view` helpers for
`lambda_architecture`. Docker must be running because the helpers are compiled
in a Linux builder image.

The package step runs on each apply so a clean
checkout with remote Terraform state cannot reuse a missing or stale local zip.
Zip-based Lambda deployments must attach a Lambda layer that provides
`/opt/bin/git`; both helpers use Git plumbing for protected push verification
and filtered read-view materialization.

### AWS Lambda (SAM)

```bash
cd crab/deploy/auth-service
./scripts/build-receive-helper.sh --linux-amd64

cd sam/
sam build
sam deploy --guided
```

When prompted, provide `GitLayerArn`, a versioned Lambda layer ARN containing a
`git` executable at `/opt/bin/git`.

### Google Cloud Run

From the repository root, replace `YOUR_PROJECT` and the example issuer values.

```bash
docker build -f crab/deploy/auth-service/cloudrun/Dockerfile -t gcr.io/YOUR_PROJECT/crab-auth .
docker push gcr.io/YOUR_PROJECT/crab-auth
gcloud run deploy crab-auth \
  --image gcr.io/YOUR_PROJECT/crab-auth \
  --region us-central1 \
  --set-env-vars "CRAB_AUTH_JWKS_URL=https://your-idp.example.com/.well-known/jwks.json,CRAB_AUTH_ISSUER=https://your-idp.example.com,CRAB_AUTH_AUDIENCE=crab-cli"
```

## Development

```sh
cd crab/deploy/auth-service

# Install dependencies
pip install -r requirements.txt

# Local Python testing on this machine
./scripts/build-receive-helper.sh --host

# AWS Lambda zip packaging
./scripts/build-receive-helper.sh --linux-amd64

# Run locally
python -m src.app

# Run tests
pytest tests/ -v

# Lint
ruff check .
ruff format --check .
```

## File Structure

```text
crab/deploy/auth-service/
├── README.md                  Docker quick start
├── Dockerfile                 Standalone container
├── requirements.txt           Python dependencies
├── src/                       Application source
│   ├── __init__.py
│   ├── app.py                 FastAPI application
│   ├── auth.py                JWT verification
│   ├── policy.py              RBAC policy engine
│   ├── providers/             Cloud credential generators
│   │   ├── __init__.py
│   │   ├── aws.py             AWS STS AssumeRole
│   │   ├── gcp.py             GCP token generation
│   │   └── azure.py           Azure SAS/bearer generation
│   └── lambda_handler.py      AWS Lambda entry point
├── config/
│   └── policy.example.yaml    Example RBAC policy
├── terraform/                 AWS Lambda + API Gateway
│   ├── main.tf
│   ├── variables.tf
│   ├── outputs.tf
│   └── terraform.tfvars.example
├── sam/                       AWS SAM template
│   └── template.yaml
├── cloudrun/                  GCP Cloud Run config
│   └── Dockerfile
└── tests/                     Test suite
    ├── conftest.py
    ├── test_auth.py
    ├── test_policy.py
    └── test_providers.py
```
