# Quorum qualification

**Experimental. Use a new, isolated storage root.** Keep Bucket as the default
when every server disk must be disposable. Git success requires publication in
object storage. Cellule can archive the corresponding Quorum metadata later. Retain all voter disks and the complete bucket.
A bucket snapshot alone can omit acknowledged collaboration state.
See the [local Git results and failure observations](../../docs/benchmarks/crab-server-quorum.md).

## Storage and enrollment

The [application registry](../src/cells/application/mod.rs) uses the same
eleven Cell factories for all modes. Cellule 0.5.0 requires every bound class
in a Raft application to have a Raft factory. Each class has a separate
full-range group, with the same three voters. Each group admits at most
512 names. Capacity is shared by repositories, or by partitions for classes
such as Catalog. Count retired names toward the limit.

The [provisioner](../src/cells/quorum/mod.rs) publishes ranges and archive
identities. Cellule resolves a new name and replicates its empty database
on first fetch. Crab still runs explicit Repository initialization before
marking it ready in Catalog. A read cannot create missing Repository tables.

For established Cells, [linearizable queries](../src/cells/quorum/queries.rs)
read the Catalog view, applicable organization rules and tenant binding from
a pinned image. Only a resolved Cell history is retained by the query client.
An absent history needs a native fetch for enrollment. During startup the
first read barrier can lag the listener. History resolution and queries
back off on Cellule's `NotReady` within the original request deadline.
Other failures propagate immediately. This retry never sends a mutation.

A Repository activation records its own increasing generation in the
replicated database. The owner reply waits for the output gate. Grouped
appends and publication decisions check that generation. Process-local
authorization deadlines also carry their issuer. A replay of a committed
request can still return its receipt.

Each Quorum log session sends one group at a time. Other pushes can join the
next group. [Recovery](../src/cells/repository/git_log/mod.rs) splits pages
to fit a 1 MiB Raft command result including 32 KiB reserved for framing.
Entries too large to recover individually take the direct path before log
acceptance. The [peer transport](../src/cells/quorum/limits.rs) must also
carry the encoded native request and response.

The storage marker under the Cellule prefix separates Quorum from a shared
Bucket or Fleet history. Its request budget is independent of repository size.
Ordinary startup adds one GET, plus a conditional PUT on first use and one
GET if that PUT loses a race. Quorum startup adds two GETs and one conditional
PUT per voter. Provisioning a fresh root adds one GET, one bounded LIST and
one conditional PUT before Cellule initializes the groups. The markers need
less than 1 KiB of payload in total. They add no per-push or idle requests.
These counts exclude retries and Cellule's own archives, leases and discovery.

## Run an isolated drill

Build the [server](development.md#build-the-embedded-application-and-server)
first. From the workspace root, with Docker, AWS CLI, Git and OpenSSL installed,
use a fresh private artifact directory on a volume with space for three voters.
The runner creates and removes a disposable RustFS container. Its files include
private test keys. Keep them out of source control.

```sh
work=$(mktemp -d "$HOME/Workspace/quorum.XXXXXX")
for mode in bucket fleet quorum; do
  python3 scripts/e2e/quorum/server.py target/release/crab-server \
    "$work/$mode" --mode "$mode" --ack installation --cli target/release/crab || exit 1
done
```

The [runner](../../scripts/e2e/quorum/server.py) uses the live
organization and repository creation endpoints. It kills all processes after
a successful branch and tag push. Bucket restarts with three empty data
directories. Fleet and Quorum retain their disks. Quorum also needs three
fresh process IDs. The runner checks clone bytes and both tips, runs
`git fsck --full`, then writes again. Its timing includes the Git subprocess.
This is a loopback drill.

### Three containers in Colima

Use a dedicated, already running Colima profile. Select its Docker context.
Allow at least 8 CPUs, 16 GiB RAM and space for three private 20 GiB disks
plus RustFS, images and logs. Use a local Linux image with the server at
`/usr/local/bin/crab-server` and `tar` on its path. The server
[Dockerfile](../deploy/Dockerfile) uses this layout.

```sh
work=$(mktemp -d "$HOME/Workspace/quorum.XXXXXX")
for mode in bucket fleet quorum; do
  python3 scripts/e2e/quorum/server.py crab-voter:local "$work/$mode" \
    --colima q --mode "$mode" --ack installation --writers 12 --rounds 8 || exit 1
done
```

Replace `q` with the dedicated profile name. The runner checks the Docker
daemon identity, then uses guest sudo to mount three temporary ext4 filesystems
on the VM data volume. Each server gets 2 CPUs, 4 GiB RAM without swap, a
read-only root and one disk. RustFS runs in a fourth container. The servers
share the guest network and listen on separate loopback ports. Use Colima's
loopback port forwarding and keep other workloads off this VM because these
disposable repositories have authentication disabled. The runner
removes the test disks after each drill. All containers share a kernel, host
and physical storage. Keep compiler jobs out of the measurement window.

Each run saves `traffic.json` after verifying all timed pushes. Require one
logged acceptance per push and zero direct uploads. Use `--ack log` for a pre-change baseline
that drains outside the timer. Use `--ack installation` for this build.
That check requires a confirmation for every timed push. Neither flag
changes server behavior. Compare only runs with the same acknowledgement.

For Fleet comparisons, run both versions first without warmup, then add
`--warmup-rounds 8` to each command. Alternate build order. At 12 writers
this adds 96 verified pushes before the timed batch. The runner waits for
warmup installation, takes fresh log offsets and reports the first batch
under `warmup`. This separates first use of follower journals from subsequent
traffic. Keep both results because a restart can expose that cost to users.
See the [Fleet comparison](../../docs/benchmarks/crab-server-fleet-ab.md).

`append_ms` measures the server append phase per push. Inspect
`committed_groups` and `max_accepted_per_append` for batching. The percentiles
in `sender_queue_ms` cover the sender of each accepted group.
`append_command_ms` covers the Cell command through the durable reply.
`installation_wait_ms` measures the wait for each push’s own installed position.
With `--cli`, a fresh standalone clone verifies the exact refs and runs
`git fsck --strict` while every voter is down, before any recovery.

The Quorum drill then kills the owner and checks all branch tips at both
survivors. It records discovery 503s during election, attempts a single new
push with 192 KiB of random data, then requires the
last voter to reject a push after the second failure. Check the final JSON
and exit status as well as the timing sample.

After minority refusal the runner restarts the original voters, compares
all branch tips, clones the failover branch, verifies the bytes and runs
`git fsck --full`. It then starts one member on an empty data directory.
That member must refuse to start under its old disk identity. This checks a
guard against accidental reinitialization. A lost voter still needs repair.

## Configure dedicated test voters

1. Configure the same fresh storage prefix on three machines with separate
   disks and a private peer CA. Each host needs its own certificate, matching
   server DNS name and key. Restrict the three Raft addresses per voter to
   the private network. Cellule uses TLS and authenticates the declared
   node, disk and process through the peer key.
2. Set `durability = "quorum"` and `quorum = "/etc/crab/voters.json"`
   under `[cells]`. Disable the Actions and Agent executors. Use the same ordered JSON
   roster on all three hosts. Generate UUIDs independently. The local
   `peer_advertise` must match exactly one voter.

| Manifest field | Value |
| --- | --- |
| `cluster` | Permanent cluster UUID |
| `version_key` | Absolute path to the same private 32 random bytes on each voter |
| `voters` | Array of three objects in permanent member order |
| `node`, `disk` per voter | Permanent UUIDs for the node and disk lineage |
| `process` per voter | Fresh UUID for this boot |
| `advertise`, `server_name` per voter | HTTPS peer URL and certificate DNS name |
| `control`, `data`, `query` per voter | Distinct private IP and port pairs that the host can bind |

3. On one voter run `crab-server --config server.toml quorum-provision`.
   Retain `quorum-initialization` in its data directory. A retry reopens
   archived identities. Stop if verification fails. Never remove a journal
   to retry an uncertain archive commit.
4. Start `crab-server --config server.toml serve` on all three voters.
   Check `/api/repos` on every host and exercise a new repository through
   the live service. Offline catalog commands cannot participate.
5. For a retained restart, stop all three, preserve their original disks,
   issue three new process IDs and distribute the identical manifest before
   starting any voter. Automatic restarts with the previous roster fail.

## Independent-host measurements

Use dedicated writable test repositories with a seeded `main` branch. Supply
a JSON object mapping each of `bucket`, `fleet`, and `quorum` to three
HTTPS Git URLs for the same repository within that deployment. Authenticate
through Git's credential helper. Verify physical hosts, mode, versions, disk
placement and bucket locality independently. Different hostnames alone do
not establish failure isolation.

```sh
python3 scripts/e2e/quorum/traffic.py deployments.json --writers 8 --rounds 16
```

The driver leaves uniquely named branches. It measures concurrent stock Git
pushes of new commits reusing one tree, then checks all advertised tips at
every endpoint. Record errors, throughput and p50, p95 and p99 across repeated
runs. Measure pack-heavy pushes and clone throughput separately.

## Release blockers

- No rolling membership or disk replacement. Missing disks or changed voter
  lineages must stop startup. Preserve evidence, including the bucket, logs
  and manifests. Never initialize a replacement under a lost member's identity.
- No automated disaster restore. After majority loss, fence the old deployment
  and retain all recoverable disks. Do not serve from a new incarnation
  until its selected archive and any acknowledged tail have been reconciled.
- No in-place migration between ordinary and Raft histories. Older binaries
  cannot enforce the new storage marker. Never mix versions on this root.
- Qualify leader loss during publication, minority refusal, archive recovery,
  backlog bounds and independent-host performance before production use.
