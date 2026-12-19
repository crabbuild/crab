# Self-host the Crab cache service

Use a shared cache when several clients read the same immutable objects.
The service can answer deduplication queries and rebuild its local data
from the object store.

![In strict mode, the shared cache can serve immutable reads. Misses, mutable reads and repository writes go to the origin.](../../../diagram/crab-cache-mechanism/routes.svg)

Start with the [onboarding bundle](enterprise-onboarding/README.md).
Choose Docker, Kubernetes or systemd for deployment.

## Recommended Production Shape

- Run the service in the same region as the object store.
- Use persistent SSD or NVMe storage for `/data/crab-cache`.
- Start with 4 vCPU, 8 GiB RAM, and a cache large enough for the active working
  set. The sample budget is 1 TiB.
- Keep the service on a private network.
- Use native TLS/mTLS, or put the service behind a trusted TLS load balancer,
  ingress, or service mesh.
- Use an authorization policy and `mutable_path_mode = "strict"`.
- Use workload identity, an instance role, or another short-lived credential
  mechanism for read access to the origin bucket.
- Run one service per dedup security boundary. Do not share a dedup index across
  tenants that must not learn about each other's object presence.

Bearer mode does not currently validate token signatures. For an initial
enterprise deployment, use PSK over TLS or mTLS. Do not expose the service
directly to the public internet.

## 1. Build the Server

Build the container from the repository root because the Dockerfile needs the
Cargo workspace:

```bash
export CACHE_SERVICE_IMAGE="registry.example.com/crab-cache-server:VERSION"
docker build \
  -f crab/deploy/cache-service/Dockerfile \
  -t "$CACHE_SERVICE_IMAGE" \
  .
docker push "$CACHE_SERVICE_IMAGE"
```

Pin an immutable version or digest in production. The image runs
`crab-cache-server` with `/etc/crab-cache-server/config.toml` as its default
configuration file.

For a VM deployment, install the `crab-cache-server` binary from the same Crab
release used by your clients.

## Install and deploy

Follow [steps 2 to 5](installation.md) in order.

```text
Render configuration → install files → run preflight → deploy
```

Return here once the server is listening.

## 6. Verify the Running Service

From the intended network path:

```bash
curl -fsS https://crab-cache.example.com:8443/v1/health/live
curl -fsS https://crab-cache.example.com:8443/v1/health
curl -fsS -H "X-Cache-PSK: $CRAB_CACHE_PSK" \
  https://crab-cache.example.com:8443/v1/capabilities
curl -fsS -H "X-Cache-PSK: $CRAB_CACHE_PSK" \
  https://crab-cache.example.com:8443/v1/admin/stats
```

Expected results:

- Liveness succeeds while the process can serve requests.
- Readiness succeeds only when startup state and origin access are healthy.
- Capabilities reports the cache route contract supported by this build.
- Admin stats rejects missing or unauthorized credentials.

Run the generated live onboarding probe against one authorized repository:

```bash
export CRAB_CACHE_PSK="<secret-from-secret-manager>"
crab-cache-server onboarding probe \
  --bundle-dir ./cache-service-enterprise-onboarding \
  --json --trusted-proxy-boundary \
  --client-probe --client-probe-repo my-org/example \
  > onboarding-client-probe.json
```

Again, omit `--trusted-proxy-boundary` for native TLS.

## 7. Roll Out Clients

Install the generated `[cache]` section in user-global or repository Crab
configuration. Supply the PSK at runtime rather than committing it:

```toml
[cache]
service_url = "https://crab-cache.example.com:8443"
service_mode = "cache+dedup"
service_auth = "psk"
push_warming = true
```

```bash
export CRAB_CACHE_SERVICE_URL="https://crab-cache.example.com:8443"
export CRAB_CACHE_PSK="<secret-from-secret-manager>"
```

From a configured test repository, prove both control and data paths before a
broad rollout:

```bash
crab doctor --json
crab doctor --cache-service-active-probe --json
```

Then run a representative `crab push`, clone, or hydrate and confirm cache hit,
miss, origin-fetch, and dedup metrics move as expected.

## Operations

- Scrape `/v1/metrics` and import [`grafana-dashboard.json`](grafana-dashboard.json).
- Use the bundled Prometheus rules as a starting point for alerts.
- Monitor cache fill, eviction pressure, hit rate, origin fallback, readiness,
  authorization failures, and integrity repair counters.
- Re-run enterprise preflight after configuration, policy, TLS, credential, or
  secret changes.
- Use `crab doctor --support-bundle --output cache-service-support.json` for
  incident handoff.
- Back up configuration and policy through your deployment system. Cache data
  itself is disposable and can be reconstructed from origin.
- Roll PSKs by deploying a second cache endpoint and moving clients gradually;
  the server accepts one PSK hash at a time.

## Further Documentation

- [Deployment](https://crab.build/docs/cli/cache-service/deployment)
- [Server configuration](https://crab.build/docs/cli/cache-service/server-configuration)
- [Authentication and authorization](https://crab.build/docs/cli/cache-service/authentication)
- [Client configuration](https://crab.build/docs/cli/cache-service/client-configuration)
- [Monitoring](https://crab.build/docs/cli/cache-service/monitoring)
- [Troubleshooting](https://crab.build/docs/cli/cache-service/troubleshooting)
