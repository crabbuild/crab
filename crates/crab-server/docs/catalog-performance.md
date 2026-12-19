# Repository catalog performance

```text
Same UI and workload
  ├─ f23a41a9249   object-backed catalog   two processes
  └─ 0d419684ea8   Cellar catalog          two processes
```

## Method

The benchmark compares the object-backed catalog at `f23a41a9249` with the
Cellar catalog at `0d419684ea8`. Build both binaries with the same embedded UI
and `cargo build --locked --release -p crab-server --bin crab-server`. The
benchmark boots two Crab processes per binary against a fresh, isolated
same-host RustFS bucket in Cellar object durability mode.

The run used an Apple M2 Max with 12 logical CPUs, macOS 26.5.2, Rust 1.99.1,
and RustFS 1.0.0-rc.1. At the end of setup, Repository Cell ownership split
5/3 in the baseline and 4/4 in the Cellar build.

Each deployment starts with eight repositories. The primary repository has
128 synthetic grants to make catalog edits exercise a multi-page shard.
Operations use persistent loopback HTTP and the local principal.

The harness warms each read path and reverses the order of the two binaries between trials.
It measures successful requests per second over the entire workload and
reports successful-response latency alongside all HTTP status counts.

The first and second listener workloads use the same primary repository.
The concurrent workloads use the same repository set and worker count, once
through the first listener and once split between both. This measures ingress
distribution within a two-node deployment. Both nodes run throughout each
trial, and both deployments share the same host resources.

```sh
python3 crates/crab-server/tests/benchmark_catalog.py \
  --server baseline=/path/to/object-catalog/crab-server \
  --server cellar=/path/to/cellar-catalog/crab-server \
  --artifacts /path/on/mounted/workspace \
  --repositories 8 --concurrency 8 --requests 72 --write-requests 16 --trials 3
```

The JSON report includes the binary SHA-256 digests, per-trial status counts,
and latency samples. [Benchmark harness](../tests/benchmark_catalog.py)

## Results

Three paired trials completed 4,224 attempts. The table shows eight workers
on distinct repositories, split across both public listeners. Throughput counts
successful responses over total elapsed time. P95 pools successful responses
across the three trials.

| Request | Baseline success/s | Cellar success/s | Baseline p95 | Cellar p95 |
| --- | ---: | ---: | ---: | ---: |
| Exact-name catalog lookup | 1,087 | 571 | 12.9 ms | 53.0 ms |
| Repository description edit | 1.68 | 0.33 | 1.64 s | 24.72 s |
| Issue read | 748 | 27.8 | 15.2 ms | 2.03 s |
| Issue create | 4.81 | 6.03 | 2.30 s | 2.00 s |

- Issue creation succeeded on all 48 attempts per deployment. Cellar accepted
  25% more creates per second in the aggregate and led in two of three trials.
  The same eight workers using one listener reached 4.04 baseline and 5.47
  Cellar creates/s.
- Description edits succeeded on 6 of 48 attempts in the baseline and 37 of 48
  in Cellar. The baseline returned 42 HTTP 409 responses. Cellar returned six
  HTTP 409 responses and five HTTP 504 responses. More edits succeeded, and
  successful throughput fell 80% as requests waited longer to finish.
- Every timed read in the table returned HTTP 200. Cellar issue-read throughput
  varied from 9.6 to 541 requests/s across individual trials. Its p95 was 21.4 ms,
  23.8 ms, and 3.86 s. The third trial dominated the pooled tail.

The two deployments shared CPU and storage. The host's one-minute load average
ranged from 11.6 to 44.4 on 12 logical CPUs. Treat these short runs as local
observations.

Provider latency and maximum sustained throughput require a
controlled deployment run with a load ramp and separate ingress and owner
timings. The cutover showed an issue-create throughput gain under this workload,
and the catalog-edit and issue-read regressions block production qualification.

The Git publication drain fix followed the benchmark candidate revision. The four
measured HTTP operations do not call the Git publication path. A separate
fault test verified that the fix preserves the committed result when the caller
cancels after a prepared ref write.

## Load-capped catalog refresh comparison

The follow-up reuses the same optimized Cellar baseline (`0d419684ea8`) and
builds it again with only the Rust changes from `dc3b1379e08` in
`repository/catalog.rs` and `server/mod.rs`. This isolates the cost of retaining
unchanged runtime entries and verifying new placements.
Both deployments had a 4/4 owner split.

Three trials sent 1,056 requests using
the `both` route shape with eight workers. The benchmark required a one-minute
host load average at or below 12 before and after every timed sample. Observed
samples ranged from 8.90 to 11.70. Both deployments shared the host and disk.

| Request | Before success/s | Scoped refresh success/s | Before p95 | Scoped refresh p95 |
| --- | ---: | ---: | ---: | ---: |
| Exact-name catalog lookup | 1,229 | 1,580 | 20.3 ms | 10.1 ms |
| Repository description edit | 0.618 | 0.776 | 12.88 s | 11.05 s |
| Issue read | 125.9 | 102.6 | 289.6 ms | 335.4 ms |
| Issue create | 7.29 | 6.95 | 1.31 s | 2.47 s |

The scoped refresh accepted about 26% more description edits per second and
had 14% lower p95. The baseline accepted 39 of 48 edits and the scoped refresh
accepted 37 of 48.

All other edits returned HTTP 409. Every timed issue read,
issue create, and catalog lookup succeeded. Both builds in this comparison used the same shared manifest. Steady-state
issue results varied across the short trials.

To repeat this comparison, run the harness command above with the two Cellar
binaries and add `--route both --max-load 12`. The load guard can reject a
sample when unrelated work raises host load. An isolated deployment remains
necessary for provider latency and saturation measurements.

## Partitioned catalog comparison

Three paired trials compared the scoped-refresh manifest binary described
above with the partitioned catalog implementation. Each deployment had two
Crab nodes, eight repositories, and 128 grants on the primary repository.
Eight workers split requests across both public listeners. The runs used
the same optimized profile, embedded UI, workload counts, and local RustFS
object durability. The direction of each pair alternated by trial.

The original load cap of 12 did not admit a timed sample while both
deployments were ready. The follow-up reused those seeded deployments
before any timed request and raised the one-minute load cap to 22. The
observed one-minute load was 11.48 to 14.38 on 12 logical CPUs. The
deployments shared host CPU and storage with other processes. The paired
run completed 1,056 requests.

| Request | Manifest success/s | Partitioned success/s | Manifest p95 | Partitioned p95 |
| --- | ---: | ---: | ---: | ---: |
| Exact-name catalog lookup | 1,299 | 1,110 | 9.14 ms | 12.60 ms |
| Repository description edit | 0.631 | 1.218 | 15.75 s | 10.62 s |
| Issue read | 188.6 | 451.8 | 24.68 ms | 25.91 ms |
| Issue create | 6.37 | 7.72 | 1.79 s | 1.38 s |

The partitioned catalog accepted 48 of 48 description edits. The manifest
accepted 38 and returned HTTP 409 for the remaining ten. Successful edit
throughput rose 93% and p95 fell 33%. Exact-name lookup throughput fell 15%.

The third trial accounted for the pooled issue-read throughput gain. In the
first two trials, the manifest handled more issue reads per second.
Every timed catalog lookup, issue read, and issue create succeeded.

Use the harness command above with the scoped-refresh manifest and the
partitioned binaries, plus `--route both --max-load 22`, to repeat the
workload. Hosted-provider latency and saturation still need an isolated run.

## Production qualification

The focused catalog tests covered page-batch atomicity, snapshot and audit
retention, metadata retries, and stale field versions. The public two-node
handoff test reported an incomplete shutdown proof in a parallel test run, then
passed in isolation, including on the build with the Git publication drain fix.

- Qualify the Repository Cell's Git publication decisions on deployment
  providers. Test process loss, delayed CAS, lost replies, and recovery pin
  listing. Enforce exclusive managed writer access to the repository prefix.
- Qualify name, UUID, and prefix transaction recovery under production load.
  Include reservation races, fork grant revocation, and retained audit events.
- Measure owner discovery, peer relay, grant checks, and commit durability
  separately. Catalog refresh now reuses unchanged runtimes and continues to
  verify newly admitted placements.
  [Owner dispatch](../src/server/http/owner.rs), [Catalog installation](../src/server/mod.rs)
- Run the same benchmark and fault cases on deployment providers, with
  production authentication, network topology, catalog sizes, and retention.
  Match the latency and accepted-throughput targets for each deployment. The
  previous qualification restored 65 repositories and 3,604 objects on RustFS.
  It confirmed repository UUIDs, the membership audit head, an issue, a merged
  pull request, a Git ref, and exact LFS bytes after restore.

## Hosted creation on RustFS

The hosted [CLI round trip](../../../crab/scripts/e2e/run_serverless_git_rustfs.py)
starts a standalone server with Cellar object durability and a fresh local
RustFS bucket. The first private `crab repo create demo --private --clone`
used to prepare all 17 row partitions during reservation, audit acknowledgement
and publication. Each prepare also scheduled durable recovery. On a USB-backed
APFS volume with RustFS 1.0.0-rc.1 defaults, that exceeded the 30-second request
deadline twice.

| First create and clone | Elapsed | Catalog partitions written | GET | HEAD | LIST | PUT | DELETE | Sent / received body bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Before, timeout | 30 s | 23 | 605 | 7 | 31 | 557 | 93 | 348,348 / 110,599 |
| Before, timeout | 30 s | 21 | 460 | 7 | 32 | 378 | 93 | 261,027 / 92,341 |
| Scoped reservation, success | 7.68 s | 6 | 145 | 2 | 26 | 87 | 8 | 133,303 / 48,810 |

A loopback S3 proxy counted requests started from CLI invocation to the next
command or the deadline, including background work. The partition column
counts distinct CatalogPartition key prefixes receiving PUTs, including
indexes and decisions. Recovery wake keys accounted for 331, 218 and 35 PUTs
respectively. Machine load varied, so measure latency separately on each
deployment.

For an empty repository without an alias collision, the reservation budget
is two row prepares (header and repository) plus the name and prefix claims.
The other 15 row generations are rechecked under the header regardless of
catalog occupancy.

A displaced alias also requires its owning row. The
[regression tests](../src/catalog/cellar_tests.rs) check the row budget
and rejection of stale captures. Existing catalog reads still load changed
pages, so their byte cost depends on catalog size.

[Architecture and ownership boundaries](cellar-architecture.md)
