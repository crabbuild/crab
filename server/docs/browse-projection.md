# Git browse projection, format 2

The repository Cell keeps the refs of one captured Git source. Pull request
filters that depend on a branch tip join these refs with discussion rows in one
SQL query. All other Git data stays in object storage.

| Request | Where its Git data comes from |
| --- | --- |
| Pull request list [filtered](../src/api/discussion_search/heads.rs) by the checks or reviews of the current tip, and the [summaries](../src/cells/repository/pulls/rollups.rs) of its rows | Refs in the Cell, and the current refs of forks |
| `tree-attribution`, the last commit of each path in a directory | Commit graph and path-state index in object storage |
| Trees, files, history and blame | Verified Git reader |

The builder is
[`repository/projection.rs`](../src/repository/projection.rs). The Cell side is
[`cells/repository/projection/`](../src/cells/repository/projection/mod.rs).

## Why does the Cell hold no file history?

v2.0.0-alpha.1 to v2.0.0-alpha.4 copied the path-state index into the Cell and
answered `tree-attribution` from there. The copy had one row for every entry of
every directory version. For a repository with 24,000 commits (yt-dlp) that
was 12.7 million rows and 379 MB in about 6,400 transactions. Each follower
stored every one of them. One core of the owner stayed busy for about two
minutes after the import.

The index in object storage already answers the question. Its pages are
immutable, so a server can keep them outside of the Cell. Once a page is there, a
directory takes a few milliseconds with or without a copy in the Cell.

## What does a server keep of the index?

Each page names the next one, so a page that comes from object storage adds a round trip
to the answer. A server keeps verified pages in memory and copies of whole index files in
the [bounded file on its disk](limits.md#disk-and-shutdown).

| Server | How it gets the copies |
| --- | --- |
| Builds the index | Keeps what it uploads |
| Any other, also after a restart | Loads the files in the background once the first request needs the index, 8 MiB with each request |

- The files of a small repository's packs come along, if they are at most eight with
  32 MiB together. Of others, blame and file history load the versions of the file that
  somebody opens.
- The copies are only a cache. A lost or damaged one is read from object storage again.
- Requests don't wait until the background load is complete. A page that is still missing
  comes with the part of the load that brings it, or is read on its own.
- One repository can load up to a quarter of the space at once. Index files beyond that
  are read page by page.

## How does `tree-attribution` find the last commit?

```text
Commit of the page
  → commit graph        its ordinal
  → path-state record   the root node of that commit
  → one step per path component: name → child node
  → entry nodes         the ordinal of the last change
  → path-state records  author, time and title
```

- All entries of a directory page take each step together. A step reads only
  the index pages that it lacks and joins neighboring ones into one range read.
- Without a complete path state the endpoint answers 202. The first page of
  the default branch can come earlier. See
  [Browse indexing](browser.md#browse-indexing).
- After a build that failed, `retry_after_ms` names the time until the next one can
  start. No request starts one before.
- A repository with more than about 230,000 commits gets no index, because its
  [commit graph](../../crates/crab-metadata/docs/browse.md#limit-the-size-of-a-graph) outgrows
  the limit. The log then says `CommitGraphSize`. Its folder pages stay at 202, and
  file histories and blames read the commits one by one.
- The path state always belongs to the commit graph of the same captured
  source, so an answer never mixes two snapshots.

[Path-state pages](../../crates/crab-metadata/docs/browse.md#path-state-pages) describes
the format.

## Tables

An epoch is one source identity and its refs. All tables are `STRICT`. See
[`schema.sql`](../src/cells/repository/projection/schema.sql).

| Table | Key | Holds |
| --- | --- | --- |
| `git_projection_epochs` | `epoch_id` | Source identity and state: `building`, `ready`, `superseded` or `collecting`. `source_token` is unique among epochs that are not `collecting`. |
| `git_projection_state` | One row | The ready epoch and the time of the last probe |
| `git_projection_refs` | `(epoch_id, name)` | Target and peeled object of each ref |

A filter names the source token that it captured. While the ready epoch has another
one, the server starts a repair and answers 503 with `review_index_pending`.

## Build protocol

Maintenance runs these steps after it has built the browse indexes. It also runs them
if that build failed, because the filters above need only the refs:

1. Open the current view and derive its source token. If the ready epoch
   already has it, only resume pending collection.
2. Send `BEGIN`. The Cell selects a ready epoch of this source again, resumes a
   building one or allocates a new one.
3. Send the refs in batches of 128 and hold back the last batch.
4. Read the origin again. If the source moved, send `SUPERSEDE` and stop.
5. Send `PROMOTE_WITH_REFS` with the last batch. A repository without refs
   sends `PROMOTE`. The refs, the ready pointer and one collection step commit
   together.
6. Send `COLLECT` while the last reply reports pending work.

| Operation | Number | Reply |
| --- | --- | --- |
| `BEGIN` | 1 | `Ready { pending }` or `Building { epoch_id }` |
| `REFS` | 2 | `Applied` |
| `PROMOTE` | 6 | `Ready { pending }` |
| `SUPERSEDE` | 7 | `Applied` |
| `COLLECT` | 8 | `Collected { pending }` |
| `PROMOTE_WITH_REFS` | 9 | `Ready { pending }` |

- Every operation except `BEGIN` and `COLLECT` requires a `building` epoch with
  the same source token.
- Released versions copied attribution with 3. Never give 3, 4 or 5 another
  meaning.
- `PROMOTE_WITH_REFS` has its own number because an older peer would ignore the
  refs of a plain `PROMOTE`.

## Collection

The Cell keeps the ready epoch, the two epochs that were verified last and all
building ones. Every other epoch is retired.

- A step deletes at most 2,048 rows by full primary key, over as many retired
  epochs as it reaches.
- It marks an epoch `collecting`, then deletes its refs, then the epoch.
- Never revive a collecting epoch. `BEGIN` allocates a new one for the same
  source instead.
- Reconciling an unchanged source writes nothing unless cleanup is pending.

### Tables of released versions

Collection also removes the attribution tables that the releases above left
([`retired.rs`](../src/cells/repository/projection/retired.rs)). It drops one table
per transaction, and each one before the tables that it refers to.

That order decides the cost. SQLite deletes row by row while another table still
refers to the dropped one. Otherwise it frees whole pages. In a test with 12
million rows (370 MB), one `DROP TABLE` took 0.1 s of CPU time and wrote 0.4 MB
of WAL. Deleting the same rows in batches took 10 s and wrote 365 MB.

The database file keeps its size. SQLite reuses the free pages.

## Cost

| Event | Cell writes |
| --- | --- |
| New source with up to 128 refs | Two transactions |
| Each further 128 refs | One more transaction |
| Unchanged source | None, one state read |

Refs are copied for every epoch, so a repository with many refs pays for all of
them on each rebuild. The
[maintenance scheduler](../DESIGN.md#keep-readiness-separate-from-acceptance)
combines the pushes of up to 30 seconds into one rebuild, and waits longer after
a build that took long. A reader that needs the new source starts it at once.

## Tests

| Contract | Test |
| --- | --- |
| Epochs, promotion, collection and the removal of released tables | [`projection/tests.rs`](../src/cells/repository/projection/tests.rs) |
| Attribution needs no projection and survives a force push | [`repository/tests/browse.rs`](../src/repository/tests/browse.rs) |
| An unchanged source sends no mutation | [`projection_tests.rs`](../src/repository/projection_tests.rs) |
| Lookups match the complete index and stay within their budget | [`reader_tests.rs`](../../crates/crab-metadata/src/path_state/reader_tests.rs) |
