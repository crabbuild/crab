# Private Actions runner for staging

Install one dedicated AMD64 or ARM64 Linux peer alongside an API with remote placement.
[Split placement](../../CELLAR.md#private-actions-runners) remains under
qualification. Test with a separate storage root, trusted writers and
non-secret jobs. Never share this host with other workloads. The service
has privileged Docker access and can read repository data.

## Prepare a fresh host

Use Ubuntu 24.04, systemd, Docker CE with the containerd image store,
Python 3.11+, OpenSSL 3, Git, jq and zstd. Start with 4 CPUs, 20 GiB RAM
and an encrypted disk with room for the Cellar limit, images, temporary
archives and at least 64 GiB free per job slot. Check [capacity](../../CELLAR.md#concurrent-jobs).
Provision private routes between the runner and individual API peers.
Restrict management traffic to those peers and trusted operators over mTLS.

1. Stage the [AMD64](https://storage.googleapis.com/gvisor/releases/release/20261225.0/x86_64/gvisor.tar.zstd)
   or [ARM64 gVisor archive](https://storage.googleapis.com/gvisor/releases/release/20261225.0/aarch64/gvisor.tar.zstd)
   as `gvisor.tar.zstd`. Run commands from this directory in a trusted
   checkout. **The runtime installer restarts Docker.** It checks the
   archive digest and refuses an existing daemon config or containers.

   ```sh
   sudo ./install-runtime.sh gvisor.tar.zstd
   sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin crab-runner
   sudo install -d -m 0750 -g crab-runner /etc/crab-runner /etc/crab-runner/approvals
   ```

2. Use [runner.example.toml](runner.example.toml) to create
   `/etc/crab-runner/runner.toml`. Set the private address, storage URL,
   peer TLS identity and [executor enrollment](../../CELLAR.md#actions-executor-enrollment).
   Match the API's storage root, durability, platform, full revision, slots,
   catalog, issuer and executor key. Give the runner its own peer address and
   local data directory. Prefer workload identity for storage.

3. Provision these files under `/etc/crab-runner` with owner `root:crab-runner`
   and mode `0640`. Obtain trust roots independently of the media.

   | Files | Contents |
   | --- | --- |
   | `installer.pub`, `release.pub` | Separate trusted Ed25519 public keys in PEM |
   | `peer.crt`, `peer.key`, `ca.crt` | Peer TLS certificate, private key and trusted CA |
   | `executor.der` | Executor signing key in PKCS#8 DER |
   | `approvals/` | Signed plan pairs, each `NAME.json` and `NAME.sig` |
   | `storage.env` | Optional systemd environment file for storage, root only, mode `0600` |

## Install and verify

1. Put the trusted Linux `crab-server` executable and the three
   [signed distribution files](../../../../crab/docs/architecture/crab-actions-runner.md#standalone-offline-installation)
   in a protected transfer directory. Set `source` and `server_sha256` from
   the independent server build record. Keep the packaging receipt
   `receipt.json` separately. Installation imports verified images but
   leaves activation to the operator.

   ```sh
   sudo ./install.sh "$transfer" "$source" "$server_sha256"
   sudo systemctl enable --now crab-actions-runner
   sudo ./verify.sh receipt.json
   ```

2. Expect one slot and a successful health check. For startup failures
   inspect `sudo journalctl -u crab-actions-runner`. Start the matching
   remote API and confirm `cells capacity --json` shows zero local slots.
3. Run the [two-job smoke test](../../examples/actions/README.md#set-up-an-existing-crab-server).
   Confirm logs and artifact bytes on push, dispatch, rerun and PR. Check
   `run.enrollment` and wait for `executor_jobs` to empty. Test cancellation
   and recovery on independent hosts before admitting real workloads.

For replacement, stop new submissions and drain all claims before stopping
the runner. Keep old hosts, images and keys until retirement is confirmed.
Provision a fresh host and coordinate the matching API release. Never
start a replacement with the same identity while its predecessor may run.
