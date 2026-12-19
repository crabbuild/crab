# Hosted push comparison

[End-to-end fixture](../../scripts/e2e/benchmark_hosted_transfers.py) · [Measurements](hosted-push.json) · [Initial investigation](hosted-transfers.md)

For the follow-up on small edits, see [one-byte pushes](hosted-tiny-push.md).
It compares main, paired pin checks and committed writer cleanup at
matching history depths.

## What changed

Crab Server still waits for storage publication before reporting a
successful push. It writes the global recovery pin before the repository
pin. The [paired check](../../../crates/crab-coordination/src/gc_fence/publication_pin.rs)
reads both control records and slot ledgers, then checks the earlier
expiry against provider time. It rejects a released writer or a change
of holder, epoch, schema or incarnation. Heartbeats renew leases. Pinning
does not extend them. Partial failures still retire the exact attempted
pins before a decision. Recovery handles uncertain decisions as before.

| Two recovery pins, no retries | GET | HEAD | PUT | Total |
| --- | ---: | ---: | ---: | ---: |
| Two independent renewals | 6 | 4 | 8 | 18 |
| Shared expiry check | 4 | 1 | 3 | 8 |

The [request-count test](../../../crates/crab-coordination/src/gc_fence/renewal_tests.rs)
compares both paths against the same backend. The new path saves five
PUTs, three HEADs and two GETs per successful pair, independent of pack
size. At 10,000 such pushes this saves 100,000 storage operations. No new
retained objects, idle polls, LISTs or deletes are required.

Git's [optional push negotiation](https://git-scm.com/docs/git-config/2.50.0)
asks which history both sides have before sending a pack. The server and
the standalone helper advertise [protocol v2 wait-for-done](https://git-scm.com/docs/gitprotocol-v2).
They intersect the client's object IDs with authorized reachability in
the captured view. A negotiation-only request receives ACKs or NAK and
a flush. It never produces a pack. The client still needs a normal push
to publish. Git defaults are unchanged.

## Results

Two runs per build compared `origin/main` at `b90619d33c3` with the
candidate code in `1485bd5b93f`. Both used locked Cargo dev builds on a
shared 32 GiB M2 Max, HTTPS, local RustFS and Git 2.50.1. The order was
baseline, candidate, candidate, baseline. Concurrent builds and swap
pressure varied. All four completed runs passed fresh-clone tip checks
and strict Git integrity checks. A premature launch during binary copying,
a sign-in failure and a setup timeout were retried before measurements.

| Per-command metric | Baseline | Candidate |
| --- | ---: | ---: |
| Git stale branch upload, two runs | 4,115,345 and 4,115,344 B | 618 and 618 B |
| Crab stale branch upload, two runs | 4,115,644 and 4,115,645 B | 917 and 917 B |
| Stale branch push median, four per build | 21.73 s | 18.64 s |
| Tiny main push median, eight per build | 12.93 s | 13.48 s |
| Tiny main receive HTTP median | 11.94 s | 10.95 s |
| Tiny main median storage requests | 304 | 293.5 |

**Negotiation saved 99.98% of client upload bytes** across these four
stale pushes. The two clients each sent under 1 KiB including negotiation.
For a 1 GiB history omitted by Git, client savings could approach 1 GiB
per push. The common ancestor and actual object delta determine savings.

**Small-push latency was inconclusive.** The first pair went from 15.29
to 11.02 s. The reverse-order pair went from 9.68 to 19.74 s comparing
baseline to candidate. Pooled command latency increased 4.3% while
receive time fell 8.3%. The deterministic saving applies to recovery
pinning. This experiment cannot establish production latency, sustained
throughput or tail percentiles.

### Storage traffic

Totals by workload across both runs. Range GETs are separate from GETs.
No standalone DELETEs were observed. POSTs can include batched deletion.

| Workload | GET | Range GET | HEAD | LIST | PUT | POST | Sent / received, MB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Main baseline | 1,262 | 123 | 116 | 305 | 660 | 16 | 2.13 / 3.57 |
| Main candidate | 1,171 | 182 | 91 | 281 | 603 | 18 | 2.09 / 8.02 |
| Branch baseline | 746 | 80 | 67 | 184 | 380 | 8 | 17.97 / 27.19 |
| Branch candidate | 567 | 56 | 44 | 152 | 270 | 8 | 0.98 / 1.05 |

GC fence PUTs across the eight main updates fell from 159 to 119.
The increase in main range reads and bytes warrants measurement with
request-level tracing on a dedicated host. The paired check itself
does no range reads. The totals include overlapping maintenance work.

## How to reproduce

Use the [fixture prerequisites](../../scripts/e2e/run_serverless_git_rustfs.py)
and [server build instructions](../../../crates/crab-server/docs/development.md).
Build the baseline and candidate in their own checkouts from each root.

```sh
cargo build --locked -p crab-server -p crab-cli --bin crab --bin crab-server
```

Run the candidate script from the repository root. Set `BASE` to the
directory containing both baseline binaries. Each invocation creates
new storage, a private hosted repository and isolated client accounts.

```sh
export TMPDIR="$HOME/Workspace"
python3 -B crab/scripts/e2e/benchmark_hosted_transfers.py \
  "$BASE/crab" "$BASE/crab-server" --push-only
python3 -B crab/scripts/e2e/benchmark_hosted_transfers.py \
  target/debug/crab target/debug/crab-server --negotiate
```

Both runs seed 500 deterministic 8 KiB files, clone two writers and push
four one-byte edits on main with alternating clients. The stale writers
each push one new branch from the seed without fetching. Only the
candidate's stale checkouts enable `push.negotiate`. A separate untimed
`git fetch --negotiate-only` verifies their common ancestor and may warm
the server. The timed push includes Git's own negotiation. A fresh clone
must match all three tips and pass `git fsck --strict`. Require a final
`"verified": true` record.

The front proxy counts HTTP body bytes without headers. Storage windows
include all completed requests, including maintenance, retries and ticket
handoffs. Per-phase request counts are more repeatable than elapsed time.
