# Fleet Git append latency on Colima

On December 31, 2026, both release builds showed slow first appends when
followers had yet to process writes after restart. The comparison did
not establish a sustained Fleet regression. Build A is the earlier local
release. Build B matches Crab `e6b0c1953e1`. Both acknowledged durable
log appends without waiting for asynchronous installation.

The [restart follow-up](crab-server-fleet-startup.md) measures peer lease
timing and tests earlier recruitment in a local Cellule build.

## Results

All 6,912 timed pushes and 1,536 warmup pushes reached the asynchronous
log and installed at the origin. The runner verified the branch tips
through all three endpoints. Each row shows the median of four trials at
12 writers, except the repeat with eight trials per build. Percentiles
use nearest rank within each trial.

| Pushes | Build | Pushes/s | Git p95 ms | Append p95 ms | Append p99 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Original 96 | A | 126.08 | 123.77 | 50.20 | 55.80 |
| Original 96 | B | 126.80 | 124.99 | 60.09 | 67.38 |
| Fixed 96 | A | 130.25 | 107.25 | 26.53 | 42.03 |
| Fixed 96 | B | 122.88 | 126.58 | 53.94 | 64.35 |
| Fixed 96 after warmup | A | 128.99 | 111.64 | 24.68 | 32.35 |
| Fixed 96 after warmup | B | 128.12 | 112.27 | 27.99 | 34.67 |
| Fixed 384 after warmup | A | 65.74 | 257.14 | 47.73 | 78.11 |
| Fixed 384 after warmup | B | 64.47 | 261.96 | 49.34 | 76.30 |
| Fixed 96 repeat | A | 125.96 | 124.87 | 60.11 | 64.47 |
| Fixed 96 repeat | B | 126.24 | 124.40 | 56.99 | 65.67 |

The fixed 96-push workload used identical timed commits across builds
and warmup conditions. The initial 27.41 ms gap reversed in the repeat.
Across all 12 fixed pairs without warmup, median append p95 was 55.14 ms
on A and 56.08 ms on B. At 384 pushes, each build had the lower append
p95 in two pairs.

At 96 pushes p99 selects the slowest append. A single slow follower
round can delay several pushes in a group. Group command times and
per-push append times have different sample counts.

## Why timing after restart varies

The [trial records](crab-server-fleet-ab.csv) start with five historical
observations excluded from the table. Both previous trials (`rf1`, `rtf`)
had seen both followers serve the active leader before timing. In the
newer series, `fm1` and `fm2` saw only one or neither. Their early
follower setup timings reached 65 and 54 ms. In `fm3` both followers
had served writes. A 96 ms follower sync coincided with the final burst.

Cellule [repairs the follower set in the background](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/log/mod.rs#L8254-L8298).
The first successful push after restart can finish before that repair.
In `fm1` and `fm2` the owner logged `posture_repair` roughly 817 and
944 ms before the first measured append. At least one follower first
served that leader during the measured burst. This shifted journal
initialization into the timer.

Of 16 trials per build without warmup, 9 on A and 14 on B recorded
repair between the resume append and the timed batch. In all 23 of
these trials at least one follower first served the leader during timing.
Within that repair subset, median append p95 was 69.59 ms on A
and 56.99 ms on B. This comparison cannot establish why the
frequency of late repair differed.

The slowest append fell within the first 12 completions in all 23 trials
with a late first follower write. This happened in one of the other 25
trials.
Container CPU samples showed no throttling. The sampler restarted
during the repeat and missed two timed batches (`bd5` and `bd6`).
The three virtual disks shared the same physical storage.

Cellule's [follower journal](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/log/follower_journal.rs#L522-L536)
synchronizes a new file and persists its checkpoint before use. The
[append path](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/log/follower_journal.rs#L642-L715)
also synchronizes journal updates. These operations protect acknowledged
writes. Slow syncs still occur after warmup.

## Repeat the comparison

Use the [Colima procedure](../../server/docs/quorum.md#three-containers-in-colima)
with three servers, each limited to 2 CPUs, 4 GiB without swap and a
private 20 GiB ext4 filesystem. RustFS 1.0.0 ran in the same 8 CPU,
16 GiB VM. Both images used the same Linux arm64 base and Git 2.50.1
ran on the Mac. Use `--mode fleet --ack log --writers 12` throughout.

- A used the earlier local release build with Cellule `f104f938`.
  Server SHA-256 `8b528965895f9d9bd1100e58f4d661bd6edc0d6090d40ef1c845a8d85e71c74a`.
- B matched Crab `e6b0c1953e1` with Cellule `95b8b82e`.
  Server SHA-256 `d9f4d27e541471b0d98096a0fd475f2661e0a508d2dce9a4282ec75fbbefee1e`.

Each trial used a fresh cluster, an initial branch and tag push, a crash
and a retained-disk restart. The CSV lists execution order. The first
letter identifies the build and the last digit pairs runs. The middle
letter identifies the workload.

- `s` used the original runner with `--rounds 8` and fresh Git data.
- `c` and `h` used identical timed commits for eight rounds. Only `h`
  used `--warmup-rounds 8`. The default generates fresh commits. The
  controlled fixture held the blob, ref prefix and commit dates fixed.
- `d` repeated the fixed 96-push case without warmup in a separate
  series to check how often follower activity varied after restart.
- `w` used 32 measured rounds after eight warmup rounds. The diagnostic
  client precomputed both sets of commits together, drained warmup
  installation and verified all 480 tips after timing. The current
  runner prepares and checks each batch separately.

For each trial, count followers with a `log_append_serve` event for the
dominant timed leader after restart and before the first timed append
began. `repair_before_start_ms` is the lead time of the last owner
`posture_repair` after the resume append and before timing, blank if absent.
`last_first_serve_ms` gives the later follower's first observed service
relative to that first timed append start. Positive values fall in the
measurement window. `early_setup_max_ms` uses the maximum `state_directory_us` with
zero rename time in the first 200 ms. This includes preparation work
and cannot isolate one system call. `follower_sync_max_ms` uses the
maximum `state_fsync_us` across the timed append interval. Both are
converted to milliseconds. The observations are local to these two
binaries. Independent-host performance remains unverified.
