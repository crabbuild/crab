# One-byte pushes to Crab Server

[Measurements](hosted-tiny-push.json) · [Original comparison](hosted-push.md) · [Fixture](../../scripts/e2e/benchmark_hosted_transfers.py)

## Why the first result needed a repeat

The [original samples](hosted-push.json) showed a 4.3% increase in
pooled command time. There were only four pushes per client per build.

| Original median | Main | First PR |
| --- | ---: | ---: |
| Git push | 11.73 s | 11.33 s |
| Git receive | 11.50 s | 10.95 s |
| Crab push | 15.00 s | 17.96 s |
| Crab receive | 13.57 s | 10.94 s |
| Crab time outside front proxy requests | 2.14 s | 3.07 s |

Only the Crab command median rose. In one 29.33 s Crab command,
15.28 s elapsed outside any measured HTTPS request. We calculated
each gap from that command's timings before taking the median.
Neither client negotiated on these fast-forwards. Other builds,
swapping and concurrent storage work varied. The original traces
cannot isolate the cause of any one stall.

## What changed

[Receive publication](../../../crates/crab-server/src/git/receive/publish.rs)
used ordinary garbage collection (GC) lease cleanup after every response.
That path checks provider time to keep expired, potentially unreferenced
writes quarantined. Once the committed capsule durably references the
uploaded objects, each writer can instead release its slot with the
version from admission. If the ledger changed, cleanup rereads it and
checks holder and epoch before retrying.

A Git rejection can travel in a successful HTTP response. Only confirmed
native publications with an existing branch and no import grant qualify.
Initial HEAD setup, imports, other publishers, rejections, cancellation
and uncertain outcomes retain ordinary cleanup. Both paths still wait
for ref serialization, LFS lock checks, storage commitment on success
and lease cleanup before replying.

| Pinning and writer release, unchanged ledgers | GET | HEAD | PUT | Total |
| --- | ---: | ---: | ---: | ---: |
| Main | 12 | 6 | 12 | 30 |
| First PR | 10 | 3 | 7 | 20 |
| Updated PR | 6 | 1 | 5 | 12 |

The [request tests](../../../crates/crab-coordination/src/gc_fence/renewal_tests.rs)
measure pinning and release separately. Committed release alone drops
from 12 requests to four. For 10,000 eligible pushes this saves 80,000
requests beyond the first PR, or 180,000 against main, independent of pack
size. No added LISTs, deletes, retained data or polling. Admission, pin
retirement, heartbeats and contention are outside these phase counts.

## Interleaved results

Two runs, each with twelve commands per build, used locked dev builds
on the same shared Mac as the original comparison. We held the baseline
at `b90619d33c3` and compared the first PR (`e07e1ea2a45`) and updated
server (`4966955f7f9`). All three used Cellar 0.2.2. Main advanced to
Cellar 0.2.4 during the experiment. The rebase preserved the patches
(`git range-diff`), but these timings apply to the original dependency set.

The first run overlapped compilation. The repeat ran after our builds
finished. One interrupted attempt lacked a verified clone and was
discarded in full. Two earlier sequential pilot runs used different
client ordering and are excluded from the interleaved comparison.

| Median, 24 pushes per build, 12 per client | Main | First PR | Updated PR |
| --- | ---: | ---: | ---: |
| Git command median | 9.96 s | 10.39 s | 8.26 s |
| Crab command median | 10.35 s | 10.32 s | 10.49 s |
| Pooled command median | 10.05 s | 10.32 s | 10.13 s |
| Receive-pack median | 7.60 s | 6.02 s | 7.40 s |
| Median storage requests | 180.5 | 165 | 158 |
| Median GC fence PUTs | 16 | 11 | 8 |
| Command, forward run only | 13.54 s | 12.74 s | 12.30 s |
| Command, reverse run only | 3.77 s | 3.71 s | 4.83 s |

The updated build was faster in 14 of 24 matched rounds against main and 12 of 24 against the first PR. The pooled median was 0.9% slower than main and 1.8% faster than the first PR. Storage work fell consistently. End-to-end latency remains inconclusive, especially for Crab.

Matching by run, client and commit depth gives a median saving of
436 ms against main and 78 ms against the first PR. Each pair uses
the same client. Comparing medians across all samples gives a different
answer because the middle observations can come from different rounds.
Git beat main in eight of twelve rounds. Crab split six each way.

Before the first HTTP request, Crab took a median 2,884 ms across
builds in the forward run and 289 ms in reverse. Git took 55 and 30 ms.
This window includes startup and local checks. Storage PUTs overlapped
91–92% of aggregate receive time on main and the updated build. Overlap
includes background writes and cannot identify time blocked on any
specific request. Production latency and throughput remain unmeasured.

### Object-store traffic

Totals over the 24 command windows per build include retries and
concurrent maintenance. No standalone DELETEs were observed. POSTs can
include batched deletion. Range reads are counted separately.

| Build | GET | Range GET | HEAD | LIST | PUT | POST | Sent / received, MB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Main | 2,146 | 226 | 267 | 472 | 1,379 | 50 | 4.20 / 9.85 |
| First PR | 2,025 | 128 | 192 | 441 | 1,254 | 50 | 4.06 / 4.47 |
| Updated PR | 1,929 | 208 | 141 | 438 | 1,186 | 50 | 4.00 / 9.59 |

Both windows with more than 1 MB of storage responses occurred on the
first push after seeding. Main saw 84 range reads when it went first.
The updated build saw 80 when it went first. No client sent more than
708 bytes. The two cleanup paths issue no range reads.

## Reproduce

Follow the [build instructions](hosted-push.md#how-to-reproduce) for
each revision. Set `BASE`, `PR` and `UPDATED` to directories holding
the respective binary pairs. Run from the updated checkout.

```sh
export TMPDIR="$HOME/Workspace"
python3 -B crab/scripts/e2e/benchmark_hosted_transfers.py \
  "$BASE/crab" "$BASE/crab-server" --tiny \
  --compare "$PR/crab" "$PR/crab-server" \
  --compare "$UPDATED/crab" "$UPDATED/crab-server"
```

Each build starts an isolated RustFS, HTTPS server and private repository.
The untimed seed includes 500 deterministic 8 KiB blobs. Each edit replaces
one byte in the same file. The clients repeat Crab, Git, Git, Crab three
times. Each round rotates the build that goes first. The proxy requires
one successful receive, no upload-pack and less than 4 KiB of client body
data. Every fixture checks its final tip in a fresh clone and runs
`git fsck --strict`. Require 36 measurements and a final
`{"verified": true}` record for this three-build command.

For the reverse run swap `BASE` and `UPDATED`. The raw JSON preserves
the argument order in each run. Build 0 is the first binary pair,
build 1 the second and build 2 the third. To recreate the pre-rebase
experiment on `b90619d33c3`, apply `5b7c994bb8d` and `28c5dc89e07`
for the first PR, then `5c0baab73c2` for the updated server.
