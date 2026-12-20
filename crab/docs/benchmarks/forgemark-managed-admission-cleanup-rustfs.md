# Managed Git admission and cleanup on RustFS

[Raw ForgeMark runs](forgemark-managed-admission-cleanup-rustfs.json) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes) · [Previous comparison](forgemark-managed-batches-rustfs.md)

**One writer completed 19.2% more pushes with 12.2% fewer storage calls
per receive. Four writers completed 94.3% more pushes with 23.0% fewer
calls.** Both paired runs improved at both concurrency levels. Four writers
averaged 106.4 calls, 14.9% below the previous study's 125.0. The same
baseline build measured 138.2 in this comparison. Use the paired results
for comparisons. Both local-disk controls remained substantially faster.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76f67bb | 1 | 180 | 26 | 0.144 | 0/33 | 7,339 | 222.4 |
| Updated | 1 | 180 | 31 | 0.172 | 0/37 | 7,223 | 195.2 |
| Git 2.50.1 | 1 | 90 | 737 | 8.189 | – | – | – |
| Enroute 0.4.2 | 1 | 90 | 1486 | 16.511 | – | – | – |
| 76f67bb | 4 | 180 | 53 | 0.294 | 54/63 | 8,705 | 138.2 |
| Updated | 4 | 180 | 103 | 0.572 | 107/115 | 12,239 | 106.4 |
| Git 2.50.1 | 4 | 90 | 3034 | 33.711 | – | – | – |
| Enroute 0.4.2 | 4 | 90 | 1537 | 17.078 | – | – | – |

ForgeMark pushed a random 1 KiB file per commit on a separate branch for
each writer over loopback HTTPS. The CLI set up a private repository.
The client used Git smart HTTP. Git CGI and Enroute dev mode used local
disk. Crab also handled authentication, policy, durable Cellar and proxied
RustFS. These numbers describe the tested configurations on a shared
Apple M2 Max.

## What changed

1. [Managed upload admission](../../../crates/crab-remote/src/publication.rs)
   pins both GC domains before reading their gates. Overlapping writers
   share protection on the same placement and owner epoch. They retain
   separate ref leases. Each decision gets a separate pair of pins.
2. [The request-count test](../../../crates/crab-coordination/src/gc_fence/renewal_tests.rs)
   checks four pin PUTs and two gate GETs for warm admission and one
   decision. Four deletes retire the two pairs. The first admission after
   a sweep can require two history CAS writes plus contention retries.
   This cost is independent of repository size. Immutable content, ref
   discovery, locks and Cellar persistence add separate storage costs.
3. [Cellar](../../../crates/crab-server/src/cells/repository/git_publication.rs)
   persists a decision, then records completion and the exact cleanup
   identity together. This saves one command per eligible batch, including
   singletons. The object-store activation CAS still commits the refs.
   The server waits for the marker and verifies the ref epoch before
   returning success. [Recovery](../../../crates/crab-server/src/git/receive/fence.rs)
   can replay pending work or retry a completed decision's deletes.
   A failed upload cleanup can hold GC until owner replacement.

## Storage costs per receive

The [proxy](../../scripts/e2e/benchmark_hosted_git.py) counts all completed
RustFS calls during a level, including discovery, warmup, retries, cleanup
and overlapping maintenance. Sampling ends 300 ms after ForgeMark exits.
Later work and restart verification are outside the window. A receive is
an HTTP 200 receive-pack response and may include a Git rejection. Timed
throughput counts successful pushes divided by measured seconds. Grouped
receives count members of accepted multi-push decisions.

RANGE and LIST are separate from GET. Batch deletes count as POST.
KiB in and out measure request and response bodies. The new pins have
empty bodies. Cellar keeps one cleanup token per active repository.
Retained storage was not measured.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76f67bb | 1 | 108.4 | 18.0 | 8.3 | 22.7 | 62.9 | 2.0 | 0.0 | 125.6 | 124.0 |
| Updated | 1 | 90.6 | 20.5 | 5.1 | 21.1 | 53.9 | 4.0 | 0.0 | 110.5 | 118.2 |
| 76f67bb | 4 | 66.1 | 20.0 | 3.5 | 12.4 | 35.4 | 0.8 | 0.0 | 105.3 | 209.3 |
| Updated | 4 | 50.1 | 17.3 | 1.7 | 9.0 | 27.2 | 1.1 | 0.0 | 91.9 | 236.6 |

Clock probes, marker PUTs, terminal PUTs and precondition responses (412)
overlap the path counts. The owner sweep still lists pins every ten seconds.

| Crab | Writers | GC | Pins | Transactions | Cellar | Clock | Markers | Terminal | 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76f67bb | 1 | 41.2 | 2.7 | 16.4 | 29.8 | 14.1 | 1.1 | 0.1 | 5.9 |
| Updated | 1 | 20.1 | 4.8 | 15.7 | 25.2 | 7.9 | 1.1 | 0.1 | 5.4 |
| 76f67bb | 4 | 15.7 | 1.2 | 11.4 | 15.1 | 5.7 | 0.5 | 0.1 | 5.0 |
| Updated | 4 | 6.2 | 1.4 | 8.5 | 10.6 | 2.6 | 0.4 | 0.1 | 4.1 |

Service times sum overlapping requests. PUT share is the fraction of total
provider time. Mean PUT latency is per call.

| Crab | Writers | Mean PUT ms | PUT share | GC s | Cellar s | Transactions s | Clock s | PUT s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76f67bb | 1 | 202 | 97.6% | 2.29 | 5.04 | 0.64 | 1.14 | 12.71 |
| Updated | 1 | 190 | 98.4% | 1.32 | 3.11 | 0.60 | 0.88 | 10.24 |
| 76f67bb | 4 | 246 | 97.6% | 1.02 | 2.93 | 0.21 | 0.56 | 8.70 |
| Updated | 4 | 182 | 97.8% | 0.37 | 1.36 | 0.14 | 0.25 | 4.95 |

**One writer.** Median latency fell from 12.18 to 7.99 seconds in pair A
and from 4.19 to 3.47 seconds in pair B. The new path saves a durable
Cellar completion round and removes GC slot clock probes even without
another writer. Extra pin writes and deletes offset part of the savings.
At 53.9 PUTs per receive, PUTs still account for 98.4% of provider time.
Cellar remains the largest of the three timed paths above.

**Four writers.** The server grouped 107 of 115 receives. It used 8.2 fewer
PUTs per receive and sent 13% more bytes back from storage. The number of
total storage calls rose as the server handled more pushes in the same time.

**Uncertainty.** The previous study saw slower PUTs on the updated build.
Here PUTs were faster in both updated pairs. Background work per receive
falls as throughput rises. Neither timing nor total request savings isolate
the code change. With only 26 and 31 timed single-writer successes, these
results show a reversal in this sample. They do not establish a stable
throughput ceiling.

## Individual windows

Load is the one-minute host load at the start of the sweep. Each window
used a 15-second warmup and 90 measured seconds. The two Crab pairs ran in
opposite orders. Other jobs shared the machine, including Rust builds.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-ownerA | 1 | 7 | 0.078 | 12184 | 16001 | 0/10 | 254.8 | 306 | 9.5 |
| old-ownerA | 4 | 15 | 0.167 | 11735 | 22635 | 15/19 | 174.3 | 322 | 9.5 |
| new-ownerA | 1 | 9 | 0.100 | 7991 | 14009 | 0/11 | 232.1 | 294 | 4.5 |
| new-ownerA | 4 | 34 | 0.378 | 6156 | 17660 | 35/39 | 109.9 | 240 | 4.5 |
| git-ownerA | 1 | 737 | 8.189 | 99 | 246 | – | – | – | 4.6 |
| git-ownerA | 4 | 3034 | 33.711 | 101 | 237 | – | – | – | 4.6 |
| enroute-ownerA | 1 | 1486 | 16.511 | 44 | 133 | – | – | – | 9.5 |
| enroute-ownerA | 4 | 1537 | 17.078 | 207 | 492 | – | – | – | 9.5 |
| new-ownerB | 1 | 22 | 0.244 | 3473 | 6562 | 0/26 | 179.6 | 135 | 4.0 |
| new-ownerB | 4 | 69 | 0.767 | 5069 | 7677 | 72/76 | 104.6 | 149 | 4.0 |
| old-ownerB | 1 | 19 | 0.211 | 4189 | 12349 | 0/23 | 208.3 | 148 | 4.6 |
| old-ownerB | 4 | 38 | 0.422 | 6813 | 16957 | 39/44 | 122.6 | 200 | 4.6 |

Every timed push succeeded. The HTTP proxy saw one 429 in the first
four-writer baseline window. All six sweeps passed strict Git fsck and
mirror comparison against advertised heads. Crab restarted before each
mirror clone. The final rebase changed only desktop and CLI terminal code
relative to the tested sources.

The [interoperability run](../../scripts/e2e/hosted_interop.py) passed
direct and hosted Git, native Xet and historical LFS recovery on RustFS.

## Reproduce

Follow the [build and tool instructions](forgemark-group-release-rustfs.md#reproduce).
Run the [harness](../../scripts/e2e/benchmark_forgemark.py) from the repository
root with `BIN` set to each release directory. The baseline used the
previous PR binaries built at `5e6aa667c57`, corresponding to `76f67bb`
before its desktop and CLI terminal rebase. The updated build includes
the standalone CLI ref grants from `077b0c4c3d8`. The server benchmark
uses neither direct CLI pushes nor those grants.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

Preserve the whole storage root, including shared Xet objects. Pending
decisions and collaboration require durable Cellar state. These runs do
not test concurrent large-file batches, multi-node failover or cloud latency.
