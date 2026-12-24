# Resource and lifecycle limits

Product HTTP admission remains bounded. Cellar uses its bounded runtime defaults
and a resident-cell limit derived from process memory and file descriptors.
`cells capacity --json` reports the startup resource and admission envelope; it
is not a throughput or production-scale qualification.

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

Clones share three quarters of that envelope. A clone of a repository with
several packs needs twice their size while Git joins them. Give the volume at
least 3.5 times the packed size of the largest repository.

Normal termination drains HTTP and Git work, then stops the native node with
`Preserve`. The private scale-down endpoint requests `Handoff`, which requires a
successor. Transport stays alive through the native drain. Incomplete shutdown
returns an error; it does not claim durable completion. See [CELLAR.md](../CELLAR.md).
