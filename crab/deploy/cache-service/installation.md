# Install and deploy the cache service

[Back to cache-service](README.md)

First [build the binary](README.md#1-build-the-server).

## 2. Generate the Enterprise Configuration

Create a long random PSK and store the raw value in your secret manager. Only
its BLAKE3 hash belongs in the server configuration:

```bash
export CRAB_CACHE_PSK="$(openssl rand -base64 48)"
export CRAB_CACHE_PSK_HASH="$(printf '%s' "$CRAB_CACHE_PSK" | b3sum | cut -d' ' -f1)"
```

Use the server binary to render a deployment-specific onboarding bundle:

```bash
crab-cache-server onboarding render \
  --output-dir ./cache-service-enterprise-onboarding \
  --origin-url s3://my-crab-bucket \
  --cache-service-url https://crab-cache.example.com:8443 \
  --repo-prefix 'my-org/*' \
  --psk-hash "$CRAB_CACHE_PSK_HASH"
```

Repeat `--repo-prefix` for additional authorized repository prefixes. The
generated directory contains:

- `server-config.toml`: strict-mode server configuration.
- `policy.yaml`: repository-scoped read, write, dedup, and admin policy.
- `client-config.toml`: Crab client configuration.
- `client.env`: the client environment-variable shape.

Review the origin URL, cache size, repository prefixes, and install paths, then
run the static bundle check:

```bash
crab-cache-server onboarding check \
  --bundle-dir ./cache-service-enterprise-onboarding \
  --json > onboarding-check.json
```

Treat a non-zero exit status as a deployment failure. Automation should route
failures using the stable `checks[].code` values in the JSON report.

There is no `CRAB_CACHE_PSK_HASH` server override. Render the hash into
`server-config.toml`; distribute the raw PSK to clients through your secret
manager.

## 3. Install Config, Policy, Storage, and Origin Credentials

Install the generated server files as:

```text
/etc/crab-cache-server/config.toml
/etc/crab-cache-server/policy.yaml
/data/crab-cache/
```

The process needs:

- Read access to `config.toml`, `policy.yaml`, and any TLS files.
- Read/write access to `/data/crab-cache`.
- Network access and credentials to read the configured origin.
- Port `8443` reachable only through the intended private or TLS boundary.

Provide object-store credentials using your platform's workload identity or
the provider environment expected by Crab's object-store integration. Do not
put cloud credentials in the image, ConfigMap, or repository.

For native TLS, add the server certificate and key to `[tls]`. Set
`client_ca_path` and use `auth.mechanism = "mtls"` for native mTLS. If TLS or
mTLS terminates at a proxy, ensure it is the only network path to the server
and strips client-supplied identity headers.

## 4. Run the Enterprise Preflight

Run preflight with the same configuration, storage mount, TLS files, origin
credentials, and service identity that production will use:

```bash
crab-cache-server \
  --config /etc/crab-cache-server/config.toml \
  check --json --profile enterprise
```

When TLS terminates at a trusted proxy or service mesh, add
`--trusted-proxy-boundary`:

```bash
crab-cache-server \
  --config /etc/crab-cache-server/config.toml \
  check --json --profile enterprise --trusted-proxy-boundary
```

Do not use that flag merely to silence TLS or identity warnings. It asserts
that the upstream boundary is enforced and cannot be bypassed.

Preflight validates configuration, cache metadata, listen binding, TLS,
authentication, policy, cache budget, dedup state, and origin reachability.
Inspect `checks[].remediation` when it fails.

## 5. Deploy

### Docker

```bash
docker run -d \
  --name crab-cache-server \
  -p 8443:8443 \
  -v /data/crab-cache:/data/crab-cache \
  -v /etc/crab-cache-server:/etc/crab-cache-server:ro \
  --env-file /etc/crab-cache-server/env \
  --restart unless-stopped \
  "$CACHE_SERVICE_IMAGE"
```

Run the image preflight before starting or rolling the long-running container:

```bash
docker run --rm \
  -v /data/crab-cache:/data/crab-cache \
  -v /etc/crab-cache-server:/etc/crab-cache-server:ro \
  --env-file /etc/crab-cache-server/env \
  "$CACHE_SERVICE_IMAGE" \
  check --json --profile enterprise --trusted-proxy-boundary
```

Omit `--env-file` when workload identity supplies origin credentials. Omit
`--trusted-proxy-boundary` when the server terminates TLS itself.

### Kubernetes

The manifests in [`kubernetes/`](kubernetes/) are starting templates, not a
ready-to-apply production stack. Before applying them:

1. Replace the image with your pinned registry tag or digest.
2. Create the `crab-cache-data` `ReadWriteOnce` PVC, preferably on SSD or NVMe.
3. Replace the sample config with the rendered enterprise config and mount the
   authorization policy.
4. Inject origin credentials with workload identity or a Secret.
5. Configure native TLS or place the pod behind a private trusted ingress or
   service mesh.
6. Match probe scheme and port to the point where TLS terminates.
7. Keep one replica per cache volume and the `Recreate` rollout strategy.

Validate the bundled manifests from the repository root:

```bash
make cache-service-validate-manifests
```

Apply the customized ConfigMap, policy, workload, PVC, and Service. If you use
Prometheus Operator, also customize and apply `service-monitor.yaml` and
`prometheus-rules.yaml`.

### systemd

Create the service account and directories, then install the binary,
configuration, policy, and unit:

```bash
sudo useradd -r -s /sbin/nologin -d /data/crab-cache crab-cache
sudo install -d -o crab-cache -g crab-cache -m 0750 /data/crab-cache
sudo install -d -o root -g crab-cache -m 0750 /etc/crab-cache-server
sudo install -d -o crab-cache -g crab-cache -m 0750 /var/log/crab-cache
sudo install -m 0755 crab-cache-server /usr/local/bin/crab-cache-server
sudo install -m 0640 server-config.toml /etc/crab-cache-server/config.toml
sudo install -m 0640 policy.yaml /etc/crab-cache-server/policy.yaml
sudo install -m 0644 crab/deploy/cache-service/crab-cache-server.service \
  /etc/systemd/system/crab-cache-server.service
```

Put origin environment values, if needed, in
`/etc/crab-cache-server/env`. Run preflight as the service user with the same
instance role or credential environment the unit will receive, then start:

```bash
sudo -u crab-cache crab-cache-server \
  --config /etc/crab-cache-server/config.toml \
  check --profile enterprise --trusted-proxy-boundary
sudo systemctl daemon-reload
sudo systemctl enable --now crab-cache-server
sudo systemctl status crab-cache-server
```

Omit `--trusted-proxy-boundary` for native TLS. Follow logs with
`journalctl -u crab-cache-server -f`.

Continue with [service verification](README.md#6-verify-the-running-service).
