# Three-node Fleet idle S3 trial

The budget is USD 10 per 730-hour month for **all three nodes combined**.
It covers S3 Standard requests in Oregon during idle operation. Storage,
traffic, monitoring, compute, load balancing, user actions and deployment
are outside the budget. Only the isolated builds and three EC2 test nodes
used the experimental timings. Production defaults are unchanged.

```text
Background sweep → unused, current catalog refresh?
  ├─ Yes → reuse the snapshot once
  └─ No  → wait up to 250 ms or read independently
Manual discovery → read the catalog directly
```

The standard build shares the latest successfully installed catalog
snapshot with background audit discovery. Each refresh can serve one
sweep, within five seconds of starting the read. If an unused refresh
has expired, discovery can wait up to 250 ms for the next one.

A timeout,
closed channel or older catalog version forces an independent read.
Manual discovery reads the catalog directly. The request-count test in
`src/server/security_audit_tests.rs` covers the overlapping refresh.
The savings below include the isolated build changes as well.

## Follow-up with seven repositories

After [the owner and audit changes](https://github.com/crabbuild/crab/pull/929),
the three test nodes projected **USD 9.53 per month** after five minutes
of warmup. The first hour including warmup projected to **USD 10.004**.
The margin depends on restart history, repository workload and ownership
distribution. The estimates cover requests to one bucket.

Each row covers 60 idle minutes with three healthy targets, no load balancer
requests, no S3 5xx responses and one scheduled integrity scan. All times
are UTC. Start is inclusive and end is exclusive. The first three rows
are December 14, 2026. The last three share data from December 15.

| Build and window | GET | HEAD | LIST | PUT | POST | DELETE | All | 4xx | 730 h USD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Owner probes 19:38–20:38 | 6,231 | 186 | 1,712 | 584 | 0 | 138 | 8,851 | 1,835 | 10.25 |
| Owner queues 21:38–22:38 | 5,635 | 162 | 1,611 | 463 | 0 | 129 | 8,000 | 1,689 | 9.26 |
| Audit listing 22:54–23:55 | 7,194 | 96 | 2,217 | 567 | 2 | 131 | 10,207 | 1,722 | 12.30 |
| Cleanup 00:00–01:00 | 6,207 | 77 | 1,768 | 470 | 0 | 112 | 8,634 | 1,796 | 10.004 |
| Cleanup 00:05–01:05 | 5,892 | 78 | 1,675 | 457 | 0 | 126 | 8,228 | 1,731 | 9.53 |
| Cleanup 00:20–01:21 | 5,740 | 85 | 1,601 | 465 | 0 | 125 | 8,016 | 1,686 | 9.24 |

The [intervals](idle-s3-trial.csv) exclude traffic at 23:15 and 01:15.
Sum counts for the selected minutes before applying the rates below.
The audit listing hour included an 84 MB upload. The final two samples
downloaded 6.76 and 6.81 GB.

LIST alone accounted for USD 6.11/month in
the 00:05 sample. The 00:05 sample had nine more 4xx responses
than the audit listing hour. Aggregate metrics cannot tell which keys or error codes caused
them. The changes did not eliminate repeated misses.

The first build gated Git projection polling on ownership. The second
also checked ownership before discovering recovery queues. The third
shared a bounded authentication metadata listing within each audit frame.
The last build changed only historical cleanup relative to the third.

Retained bundles used to reset the backoff on every pass. Now only a
verified deletion candidate resets it. With no reclaimable objects,
the delay grows to ten minutes. Every retry checks coverage again.

The intermediate simultaneous restart hit catalog unavailability. All
three nodes restarted five times before recovery. The final rollout used
a verified recovery copy, waited for old leases to expire, then started
one node before the remaining pair. All seven repository state digests
and the audit history matched.

No node restarted or reported a failed
lease attempt after the final rollout. One node used S3 acknowledgements
for about two seconds. Four historical passes timed out without a verified
batch and skipped deletion. No failure was injected.

## Three-AZ EC2 restart

**USD 9.70/month projected for three nodes combined**, down 92.5% from
USD 128.99. The [CloudWatch counts by interval](idle-s3-trial.csv) show
the complete request mix. The following table reports actual counts per
measured window, with prices computed using the Oregon rates below.

| Build | Minutes | GET | HEAD | LIST | PUT | DELETE | All | 4xx | Window USD | 730 h USD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PR #919 | 60 | 153,017 | 4,123 | 16,920 | 5,849 | 3,033 | 182,942 | 79,454 | 0.1767010 | 128.99 |
| First build | 30 | 8,886 | 57 | 943 | 248 | 36 | 10,170 | 604 | 0.0095322 | 13.92 |
| Final build | 60 | 6,080 | 126 | 1,701 | 461 | 72 | 8,440 | 1,177 | 0.0132924 | 9.70 |

Each minute in the table had three healthy ALB targets, zero ALB requests
and an exact match between S3 method totals and AllRequests. POST and
5xx counts were zero. The baseline combines December 13 23:10–23:40 UTC
and December 13 23:54–December 14 00:24 UTC to avoid client traffic.

It includes one diagnostic log inventory LIST. The first build covered
00:38–01:08 UTC on December 14. The final build covered 01:48–02:48 UTC
on December 14. Downloads went from 6,312,904,264 to 6,191,628,181 bytes
per hour, uploads from 26,117,539 to 868,949. The large reads remain.

Two more final-build windows included client activity. The 01:15–01:25
interval had two ALB requests and projected to USD 9.15. The 01:25–02:25
hour had 30 ALB requests and projected to USD 9.77. This hour overlaps
the idle hour. Do not sum the two.

Idle ten-minute projections ranged
from USD 8.71 to 10.55. With only USD 0.30 of monthly headroom, a change
in repository count or periodic work can exceed the target. LIST alone
accounts for USD 6.21/month. One additional LIST every minute would add
USD 0.219/month.

The previous build was PR #919. The first rollout added catalog refresh
sharing, the [trial schedule](idle-s3-trial.patch) with a 120-second wake
period and the historical bundle change in the [Cellar patch](cellar-0.2.2-restart.patch).

The second rollout also skipped redundant reads of retired node records
and used a 600-second wake period. Each binary was built with `provider-cdn`
and checked by SHA-256 on all three nodes. Times are UTC on 2026-12-14
unless specified (December 13 Pacific).

The first [coordinated restart](../deploy/operations.md#replace-a-version-or-restore-a-deployment)
used a maintenance response, clean shutdown proofs and an independent
recovery copy of 837 objects (6,237,884,146 bytes). Source versions,
destination hashes, metadata and tags were verified. The maintenance rule
was removed at 00:36:43.

The public health check still saw HTTP 503 during
propagation and returned HTTP 200 by 00:36:59. The home page and OIDC
session check also returned 200. The three preflight checks passed and
all 13 audit records matched across the restart.

At shutdown the log prefix contained 224 bundles (3,399,039 bytes). At
00:37:07, the current listing contained three new bundles (3,503,125 bytes)
and none of the old keys. The unmodified sealed-session collector can
also retire keys. A logical delete in the versioned bucket leaves prior
versions subject to their retention policy.

The second restart used the same checks. The frozen root held 665 objects
(6,241,873,300 bytes). The maintenance rule took effect by 01:11:46 and
was removed at 01:13:55. All public probes passed by 01:14:07. The 13
original audit records matched again. The three processes reported retiring
5, 5 and 6 historical objects. All 16 old keys (3,710,354 bytes) were
absent from the current listing.

Four new bundles totaled 3,592,412 bytes.
All three processes reported Fleet enabled and no lease failures, degraded
acknowledgement intervals or historical cleanup timeouts through the idle
hour. A second post-window check verified the binary, ownership, catalog
health and audit history on each node. No forced node or zone failure was
performed.

The 00:34–00:38 and 01:11–01:15 windows around the two restarts included
12,479 and 8,485 serving-bucket requests respectively. Their estimated
charges were USD 0.010251 and USD 0.005659. Both windows include normal
background work, recovery copy reads and probes.

They exclude the recovery
bucket's own requests and storage. The source roots differed, so these
figures describe the operations performed and cannot isolate a per-restart
saving. Do not extrapolate a deployment window to continuous monthly usage.

## Retired node records

The first recovery copy held three Fleet node records and 24 tombstones
with zero expiry and no folded log. The dead-leader sweep listed the
prefix every 30 seconds per node and read every other node. The tombstones
alone cost 144 GETs/minute, or USD 2.52/month. Each extra retired node
would add six GETs/minute (USD 0.105/month) at this fleet size.

The second build still lists every 30 seconds. It skips a GET only for a
previously decoded, identity-checked record with zero expiry, no log and
the same provider token in the latest listing. For S3 this is the
[ETag](https://docs.aws.amazon.com/AmazonS3/latest/API/API_Object.html).
It identifies the content relevant to this check and is distinct from
the archived VersionId.

Changed or missing tokens require a read. Live,
recovering and sealed logs keep their original recovery path. The map is
rebuilt each sweep, so a process restart reads the tombstones again.
The retirement scan also skips the redundant pre-CAS read when expiry is
already zero. No tombstone is deleted.

The wake discovery and cleanup loops share a 600-second period. Their
advisory role expires within 120 seconds and a long retirement pass renews
it every 40 seconds. Due work can wait until the next scan. This election
is independent of Fleet log ownership and acknowledgement.

## Historical cleanup after a restart

Cellar 0.2.2 scans older generations of the same node and lineage in
`durability/log/mod.rs` (`gc_other_generations`). It used a single two-second
deadline for scanning and deleting. A slow coverage read could cancel the
entire batch before the first deletion. Once the cursor wrapped, the same
bundles would trigger another round of GETs and LISTs.

The [isolated Cellar patch](cellar-0.2.2-restart.patch) gives scanning the
first 1.5 seconds and leaves the rest of the original two seconds to delete
fully verified objects. The cursor advances even on an interrupted read.
An incomplete scan cannot declare the prefix empty. Skipped objects are
revisited after wraparound. A failed delete grants no permission on retry.

The proof still checks every row against the matching cell and epoch.
`observed_covered_txid` in `durability/replication/backend.rs` checks
retirement or contiguous storage coverage. A missing proof, undecodable
object or live generation stays in storage.

Coverage is shared within a
single pass. The patch leaves current-session cleanup, write acknowledgement,
lease fencing and recovery admission unchanged. Fleet can acknowledge
after follower disk syncs or S3 publication, whichever completes first.

## Reproduce the EC2 trial build

Use a disposable Crab checkout with the [UI assets built](../README.md)
and a clean sibling directory containing the extracted `cellar-main` 0.2.2
crate. Verify the crate archive against its checksum in `Cargo.lock`.

The commands below reproduce the latest experimental settings on the
current source. The measured builds used the previous deployment base
with the five changed files from #929, so these instructions do not
reconstruct a byte-identical binary.

The [discovery patch](cellar-0.2.2-discovery.patch)
adds the historical backoff change and extends the empty retirement queue
rescan from 30 to 120 seconds. A remote abandoned request can wait that
long for discovery. Local wakeups and nonempty queue scans are unchanged.
Omit the discovery patch for the earlier restart experiment.

```sh
set -eu
docs="$PWD/crates/crab-server/docs"
git apply --check "$docs/idle-s3-trial.patch"
(
  cd ../cellar-main-0.2.2
  git apply "$docs/cellar-0.2.2-restart.patch"
  git apply "$docs/cellar-0.2.2-discovery.patch"
)
git apply "$docs/idle-s3-trial.patch"
printf '\n[patch.crates-io.cellar-main]\npath = "../cellar-main-0.2.2"\n' >> Cargo.toml
# Keep all unrelated dependency selections pinned, including platform crates.
sed '/^name = "cellar-main"$/,/^dependencies = /{
  /^source = /d
  /^checksum = /d
}' Cargo.lock > Cargo.lock.trial
mv Cargo.lock.trial Cargo.lock
git diff -- Cargo.lock
```

Only the pinned package's registry source and checksum should disappear.
Build the Linux server with the revision of the checkout recorded in
`GIT_SHA`. Use the [coordinated replacement procedure](../deploy/operations.md#replace-a-version-or-restore-a-deployment)
for all writers of the root.

```sh
GIT_SHA="$(git rev-parse HEAD)" cargo build --release --locked -p crab-server --bin crab-server --features provider-cdn
```

The Cellar test target also needs the
matching upstream v0.2.2 support files and RPC fixtures omitted from the
published package. Run `cargo test --locked --lib -- bundle_index_tests coverage_tests wake:: dead_node_gc`
from the isolated crate.

The new regression test delays GETs, requires
progress before the first deadline and checks that later passes preserve
both an uncovered epoch and the live generation.
Thirteen focused tests passed. The tombstone regression places a 30-second
delay on GETs and requires the unchanged scan to finish within two seconds.

Replacing the same key with a sealed log must cause its bundle to be
retired while the lease record remains. A separate delayed-proof harness
reproduced lost batch progress on the original implementation and checked
that failed deletes are re-proved on retry.

## Single-host AWS trials

The table shows rates per minute for the whole fleet. USD is the monthly
projection. Client errors overlap the method counts. No POST or 5xx was
observed in these windows.

| Run | Minutes | GET | HEAD | LIST | PUT | DELETE | 4xx | All | Bytes up | Bytes down | USD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 5 | 1,625.2 | 64.2 | 243.0 | 108.8 | 0.0 | 1,089.2 | 2,041.2 | 320,793.0 | 1,053,248.8 | 106.64 |
| Longer intervals | 10 | 248.9 | 4.5 | 83.1 | 33.3 | 0.1 | 159.9 | 369.9 | 194,084.2 | 511,278.8 | 29.93 |
| Final, reused peer address | 10 | 82.4 | 1.5 | 47.8 | 8.3 | 0.2 | 24.1 | 140.2 | 14,665.2 | 244,811.3 | 13.76 |
| Final, fresh peer addresses | 10 | 77.0 | 1.2 | 25.4 | 7.4 | 0.0 | 15.0 | 111.0 | 10,794.5 | 98,672.2 | 8.55 |
| Patched Cellar, reused peer address | 10 | 91.6 | 1.2 | 76.8 | 7.9 | 0.4 | 34.2 | 177.9 | 10,390.3 | 327,289.5 | 20.18 |

The patched single-host run (2026-12-14 00:23–00:33 UTC) exceeded the
budget. Six of 14 original bundle keys disappeared. Eight remained after
shutdown and 18 passes timed out without a verified batch. A single large
bundle can still exceed the scan budget over a slower link.

The patch does not carry partial proof across passes. This separate run passed
readiness, repository enumeration, a write on one peer, a read on another,
audit reconciliation on the third and identical audit exports. All three
processes stopped cleanly and the temporary bucket was removed.

On 2026-12-13 UTC, the baseline window covered 22:46–22:53, ending before
the local session expired. CloudWatch delivered 22:46, 22:48 and 22:50–52.
The other unpatched windows were 23:00–23:10, 23:20–23:30 and 23:31–23:41.
Each included scheduled work. Setup, verification and shutdown ran outside
the windows.

The first longer-interval run retained the ordinary webhook and pipeline
intervals and delayed the initial projection and code index checks. The
final runs used the schedule below. Reusing the bootstrap peer address
triggered six historical log cleanup timeouts on one node.

The same final
build had none with three fresh addresses. The peer address determines the
logical node in `crates/crab-server/src/server/mod.rs`. Never change a live
node's identity to avoid cleanup.

After each trial all three nodes passed readiness. A synthetic suspension
on the first node was visible on the second. The third reconciled one audit
event with zero failures. All three exports were byte-identical and shutdown
succeeded.

During the fresh run one follower was evicted. Fleet briefly
used its existing S3 acknowledgement path and reopened its follower group.
This was a functional smoke test, without forced node or AZ loss.

A separate ten-minute loopback RustFS trace of the final build counted 604
GET, 12 HEAD, 249 LIST and 70 PUT requests. There were no range reads,
continuation pages, POSTs or DELETEs.

The largest groups were node discovery
and leases (USD 3.21/month), retirement work outside the catalog (USD 1.71),
wake maintenance (USD 0.94) and authentication (USD 0.91). These are local
attributions. Repository count, outbox size and pagination affect the rates.

## Measurement

Three independent Crab processes on one host used loopback peer TLS,
distinct failure-zone labels and a private S3 bucket in us-west-2. Each
run had two initialized Git repositories, one synthetic administrator,
five inactive OIDC flow records, prepared security audit sources and an
unconfigured SCIM issuer.

Probes used `/livez`. No user requests ran in
the measured windows. This tests real S3 traffic but cannot establish
cross-AZ performance, recovery after losing an AZ or monthly billing.

The baseline included the working tree's catalog refresh sharing on
`1a31c6ac2a5` and Cellar 0.2.2. Each trial used the same locked
`crab-server` build with the `provider-cdn` feature. The temporary
initializer stayed at 10 seconds because it waits up to 30 seconds for
its last lease to expire in `crates/crab-server/src/cells/initializer.rs`. The server's
`crates/crab-server/src/cells/runtime.rs` kept Fleet acknowledgements, conditional writes,
fencing, peer checks and separate heartbeat transport intact.

Use one-minute sums from the **whole bucket** in
[AWS/S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/metrics-dimensions.html).
Compare `AllRequests` against the sum by operation. Include retries,
range GETs, paginated LISTs and unsuccessful attempts in the observed
counts. Errors are already included.

Do not add them again. The estimate
prices every observed GET or HEAD at USD 0.40 per million and every LIST,
PUT or POST at USD 5 per million. DELETEs are free. For per-minute rates,

```text
monthly USD = 0.01752 × (GET + HEAD) + 0.219 × (LIST + PUT + POST)
```

See the [Oregon price list](https://pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonS3/current/us-west-2/index.json)
and [S3 pricing](https://aws.amazon.com/s3/pricing/).
[CloudWatch delivery is best effort](https://docs.aws.amazon.com/AmazonS3/latest/userguide/metrics-configurations.html).
Omitted minutes have no weight. Pricing all attempts can overstate charges
where AWS exempts an error. Short windows can miss hourly integrity work
and rarer recovery or compaction activity.

## Experimental schedule

[The test-only patch](idle-s3-trial.patch) records the changes relative to
the current server source. Apply it only in a disposable
qualification checkout. It changes process-wide worker timings, has no
runtime switch and is unsuitable for production.

| Worker | Ordinary schedule | Isolated trial |
| --- | --- | --- |
| Serving node lease | 10 s | 120 s, normal renewal every 40 s |
| Shared peer capacity sample | 5 s | 120 s |
| Cellar wake maintenance | 60 s | 120 s initially, then 600 s on the second EC2 build |
| Catalog and publication pin discovery | 5 s and 10 s | 600 s, preserve the 5 s audit snapshot age limit |
| Security audit | Up to 10 s idle | 600 s after a complete quiet sweep, 1 s for continuing work, delivery or failure |
| SCIM without issuer or key | 10 s | 600 s |
| Notification filing | 60 s | First check at 60 s, then 600 s when exhausted |
| Mentions, auto-merge, dataset discovery, attachment expiry | 2, 3, 15 and 30 s | 600 s |
| Git projection and code index | 5 and 10 s | First check at 5 and 10 s, then 600 s |
| Pipeline and webhook discovery | 5 and 10 s | 600 s, keep explicit webhook wakeups and scheduled retries |

A 10-second lease renews about 18 times per node per minute. Across the
fleet, 54 PUTs per minute alone project to USD 11.83. This follows
`cellar-logic` 0.2.2's normal `ttl_ms / 3` renewal schedule. Log publication
can request earlier renewals. The tombstone optimization never supplies
lease authority or permission to delete data.

Several discovery timers also run when a queue is active. A 600-second tick
can delay work for multiple ticks when a scan spans batches. It is not an
end-to-end completion bound. The 120-second lease can delay takeover.

Before production use, distinguish idle from busy queues, exercise node loss
and restart, measure foreground latency and backlog drain, and repeat with
the deployment's actual repository and sign-in counts. Requalify the
existing audit and SCIM cadence tests against any proposed scheduling
contract. The trial leaves those defaults and tests unchanged.
