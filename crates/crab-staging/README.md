# crab-staging

Crab stages file chunks locally before a push. Segment files hold the bytes.
SQLite records where to find them. Recovery must keep the bytes and their
index entries together.

## Follow a chunk

```text
Clean a file → append chunk bytes → record pending location
  ↓
Flush segment → mark durable → verify before uploading
  ↓
Publish successfully → retire staging rows when no longer owned
```

Simulate a crash before the flush by following the [recovery tests](src/recovery_tests.rs).
Compare the pending rows with the [recovery code](src/recovery.rs).

`StagingArea::open` acquires an exclusive process lock, validates the canonical
schema, runs crash recovery, and opens the current segment.
`StagingAreaReadOnly` acquires a shared lock for concurrent push readers.
In-process index and writer locks are scoped so no synchronous mutex is held
across an async suspension.

`stage_chunks_batch` is the hot path: it deduplicates, appends, inserts
locators atomically, and performs the configured flush check. `flush_pending`
fsyncs the segment and records the durable boundary. Reads verify both the
record checksum and the requested BLAKE3 hash. Recipes, push plans, streaming
helpers, compaction, verification, and retirement build on these primitives.

| Task | Guide |
| --- | --- |
| Understand file ownership and on-disk upgrades | [Staging lifecycle](docs/lifecycle.md) |
| Prepare a push from a staged file | [Git handoff](docs/push.md) |
| Resolve interrupted work | [Recovery contract](docs/lifecycle.md#recovery-contract) |

## Usage

The smallest complete staging cycle is:

```rust
use crab_staging::StagingArea;
use crab_xet::hash::compute_data_hash;
use std::path::PathBuf;

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let staging = StagingArea::open(PathBuf::from(".crab/staging")).await?;
    let data = b"hello Crab";
    let chunk_hash = compute_data_hash(data);
    let file_hash = compute_data_hash(data);

    staging.pre_register_file(&file_hash, data.len() as u64)?;
    staging
        .stage_chunks_batch(&[(&chunk_hash, &data[..])], &file_hash, 0)
        .await?;
    staging.flush_pending().await?;
    assert_eq!(
        staging.get_chunk(&chunk_hash).await?.unwrap(),
        bytes::Bytes::copy_from_slice(data)
    );
    staging.close().await?;
    Ok(())
}
```

Production cleaners normally use `stream` or `recipe` helpers and submit
multiple batches with consecutive chunk offsets. Flush all staged bytes before
publishing a push bundle; otherwise a remote upload can reference data that is
not yet durable locally.

`stream::stage_reader_streaming` accepts an `AsyncRead + Unpin` byte source
without seeking, reopening or reading source metadata. Native file staging uses
the same ingestion engine behind descriptor/path validation. Both paths compute
ordered recipes and use the existing segment/prepared-Xorb ownership machinery.

### Flush or cancel ingestion

Successful ingestion flushes pending segment authority before recording the
version lease. The returned batch stays open until its caller publishes or
rolls back; the supplied logical path is not proof of a Git index update.

Cancel through the token while awaiting the operation so failed attempts clean
up. Production Git-clean adapts packet bytes to this engine without reopening or
seeking the source.

### Reuse prepared inputs

Exact prepared inputs reuse their recipe after byte verification;
changed inputs replay a pinned, bounded prefix and continue through the same engine.
Short reads coalesce into one bounded block before CDC.

The released custom `ChunkStager` injection API retains its byte-to-chunk adapter until a breaking
library release. Real 10-GiB crossover, termination and failure qualification remain
required before declaring the unification complete.

## Boundaries

- [`crab-xet`](../crab-xet/README.md) computes chunk hashes and builds Xorb
  payloads; staging owns local durability and lookup.
- [`crab-diff`](../crab-diff/README.md) compares staged file sequences; it
  does not own the staging database.
- [`crab-storage`](../crab-storage/README.md) publishes remote objects after
  staging has flushed and the push plan is ready.
