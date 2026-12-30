# Resource and lifecycle limits

Product HTTP admission remains bounded. Cellar uses its bounded runtime defaults
and a resident-cell limit derived from process memory and file descriptors.
`cells capacity --json` reports the startup resource and admission envelope; it
is not a throughput or production-scale qualification.

With a [local Actions executor](../CELLAR.md#concurrent-jobs),
Crab reserves 4 GiB per sandbox slot before sizing resident Cells, Git
caches, Hub writes, dataset projections and Iceberg queries. The reported
memory limit still describes the host or cgroup. Cellar includes the
container reservation in its pressure measurements. Admission fails if
less than 1 GiB remains below the high watermark after that charge.
One slot needs at least 25 resident Cells and two need 27. Allow 17 row
partitions, three catalog indexes, the directory, package registry,
repository and a run and sandbox per slot. A running sandbox keeps its
Cell loaded until the job ends. Larger workloads reload the other Cells
more often. Check capacity under representative load.
An API peer with `placement = "remote"` makes no sandbox reservation.
It still needs capacity for repository, catalog and workflow operations.
Each added runner participates in fleet replication and refreshes the
catalog after a five-second delay. An unchanged catalog costs 17 Cell
head reads per refresh, up to 12,240 per hour per runner. These are
Cell calls. Object-store traffic depends on residency, replication and
catalog changes. Measure those separately before scaling the fleet.

## Locate the limit for a file

| Operation | Bound | What happens |
| --- | --- | --- |
| `file-preview` | 1 MiB | Above the limit, return `preview.state: omitted_size` from metadata without guessing the encoding. |
| JSON response | 8 MiB | Applies independently of the blob limit. |
| CSV/TSV normalization | 50 MiB | Larger workbenches keep using HTTP scans. |
| Whole-file browser parsing | 50 MiB | Separate client-side limit. |
| Git object or raw/inline asset response | 256 MiB | Raw and range requests still verify the Git object. |

The first-party viewer uses [file previews](repository-apis.md#asset-previews).
The tagged `file` endpoint inspects the file within its own budget. Its
`text_truncated` flag applies only to inspected UTF-8 omitted for size.

## Disk and shutdown

`local_disk_limit_bytes` bounds Crab's staging envelope below the data
directory. Native cache usage is managed by Cellar; use a filesystem quota for a
hard cache-volume bound. Staging still checks physical free space. A server that
starts deletes the staging files of processes that have ended.

Up to an eighth of the envelope holds copies of checkpoints, packs and
[browse indexes](browse-projection.md#what-does-a-server-keep-of-the-index). Pushes,
fetches and pages with file history read many small parts of those, one after the other,
and find them there instead of asking object storage. All repositories share this
space, and what nobody used for long makes room for new copies. The copies take at most
four times the memory of the process, and a new process starts without any.

Clones share three quarters of the rest, and each takes the size of its response.
A clone that leaves out part of a long history by depth or by file size takes twice the
size of all packs, because Git then selects the objects from copies of them. Give the
volume at least four times the packed size of the largest repository.

Normal termination drains HTTP and Git work, then stops the native node with
`Preserve`. The private scale-down endpoint requests `Handoff`, which requires a
successor. Transport stays alive through the native drain. Incomplete shutdown
returns an error; it does not claim durable completion. See [CELLAR.md](../CELLAR.md).
