# Repository catalog performance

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
Operations use persistent loopback HTTP and the local principal. The harness
warms each read path and reverses the order of the two binaries between trials.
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
observations. Provider latency and maximum sustained throughput require a
controlled deployment run with a load ramp and separate ingress and owner
timings. The cutover showed an issue-create throughput gain under this workload,
and the catalog-edit and issue-read regressions block production qualification.

The Git publication drain fix followed the benchmark candidate revision. The four
measured HTTP operations do not call the Git publication path. A separate
fault test verified that the fix preserves the committed result when the caller
cancels after a prepared ref write.

## Production qualification

The focused catalog tests covered page-batch atomicity, snapshot and audit
retention, metadata retries, and stale field versions. The public two-node
handoff test reported an incomplete shutdown proof in a parallel test run, then
passed in isolation, including on the build with the Git publication drain fix.

- Use an epoch-checked Git commit decision at the visibility authority. Recover
  that decision before accepting another write to the affected refs, and
  qualify delayed provider writes and lost replies under owner takeover. Cover
  smart Git, browser edits, pull merges, and background Git writers.
- Move name, repository metadata, and prefix commits to independently
  versioned authorities with durable rename, uniqueness, and grant decisions.
  Cover reservation races, rename recovery, fork grant revocation, and audit
  retention. The snapshot manifest remains the shared catalog commit point.
- Measure owner discovery, peer relay, grant checks, and commit durability
  separately. Catalog installation also verifies and materializes every ready
  repository on a new revision. Bound installation work to affected repositories
  while preserving readiness checks for newly admitted placements.
  [Owner dispatch](../src/server/http/owner.rs), [Catalog installation](../src/server/mod.rs)
- Run the same benchmark and fault cases on deployment providers, with
  production authentication, network topology, catalog sizes, and retention.
  Match the latency and accepted-throughput targets for each deployment. The
  previous qualification restored 65 repositories and 3,604 objects on RustFS.
  It confirmed repository UUIDs, the membership audit head, an issue, a merged
  pull request, a Git ref, and exact LFS bytes after restore.

[Architecture and ownership boundaries](cellar-architecture.md)
