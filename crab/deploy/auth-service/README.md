# Crab Auth reference service

Crab Auth checks a developer's identity and repository permissions.
It can issue temporary storage credentials or coordinate a protected push.

## Architecture

![Crab Auth checks the requested push, grants staging access and rechecks policy before publishing the verified bundle.](../../../diagram/crab-auth-acl/protected-push.svg)

| Task | Guide |
| --- | --- |
| Register an identity provider | [Enterprise onboarding](GUIDE.md) |
| Set environment variables and repository policy | [Service configuration](configuration.md) |
| Verify the credentials and push APIs | [Protocol](protocol.md) |
| Run with local object storage | [RustFS smoke test](configuration.md#local-rustfs-smoke) |
| Package for AWS or Google Cloud | [Deployment options](deployment.md) |

## Quick Start (Docker)

Run from the repository root. Configure your OpenID Connect issuer,
audience and AWS role. Replace the example values below.

Review [the example policy](config/policy.example.yaml) and edit
`config/policy.yaml` for your own users and repositories. Keep a copy of
any existing policy before making changes.

```bash
docker build -f crab/deploy/auth-service/Dockerfile -t crab-auth .
docker run -p 8080:8080 \
  -v "$PWD/crab/deploy/auth-service/config:/etc/crab-auth:ro" \
  -e CRAB_AUTH_JWKS_URL=https://your-idp.example.com/.well-known/jwks.json \
  -e CRAB_AUTH_ISSUER=https://your-idp.example.com \
  -e CRAB_AUTH_AUDIENCE=crab-cli \
  -e CRAB_AUTH_AWS_ROLE_ARN=arn:aws:iam::123456789012:role/crab-auth-base \
  -e CRAB_AUTH_AWS_EXTERNAL_ID=crab-auth \
  crab-auth
```

Before sharing the endpoint, check both responses for `"status":"ok"`.

```bash
curl http://localhost:8080/health
curl http://localhost:8080/ready
```

`/ready` checks the auth settings, policy, provider configuration and JWKS
signing keys. It runs `crab-auth-receive doctor` and `crab-auth-view doctor`.
A healthy response includes these fields along with the key count and Git
versions.

```json
{"status":"ok","auth_config":"ok","policy":"ok","provider_config":"ok",
 "jwks":"ok","receive_helper":"ok","view_helper":"ok"}
```

If `/ready` returns `503`, keep traffic off the instance and check the
component named in the response.

## CDN viewer grants

For signed downloads, match the [viewer grant configuration](configuration.md#cdn-viewer-grants)
to the provider and repository prefix. Check the policy before enabling a viewer.

## Security

- **JWT signature verification**: All ID tokens are verified against the IdP's
  JWKS (RS256/ES256). Tokens with invalid signatures are rejected with 401.
- **Claims validation**: `iss`, `aud`, and `exp` are all verified.
- **Scoped credentials**: AWS uses inline session policies for repo/view reads
  and staging-only protected-push writes. Azure protected push returns one exact
  staging-write SAS. GCP uses Cloud Storage Credential Access Boundaries for
  repo/view reads and staging-only protected-push writes. Providers fail closed
  when they cannot issue credentials scoped to the requested read view or push
  staging prefix.
- **No secrets in logs**: Token values are never logged. Only identity (email/sub)
  and operation metadata appear in structured logs.
- **Rate limiting**: Built-in per-instance token bucket limiter returns `429`
  with `Retry-After` when clients exceed the configured rate.

## Development

See [development and packaging](deployment.md#development) for local tests
and the source tree.
