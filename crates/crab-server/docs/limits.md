# Resource and lifecycle limits

Product HTTP admission remains bounded. Cellar uses its bounded runtime defaults
and a resident-cell limit derived from process memory and file descriptors.
`cells capacity --json` reports the startup resource and admission envelope; it
is not a throughput or production-scale qualification.

Browser blob reads allow up to 256 MiB per Git object and raw/inline-asset
response; JSON responses retain their separate 8 MiB cap. The `file-preview`
endpoint reads metadata first and returns `preview.state: omitted_size` above
1 MiB without guessing text encoding. The first-party viewer uses this endpoint.
The tagged `file` endpoint retains full inspection within its operation budget:
`text_truncated` is true only for inspected UTF-8 omitted because of size.
Raw/range requests still verify the Git object before returning bytes; this is
not an unbounded server-side streaming reader.
CSV/TSV workbenches above their 50 MiB normalization budget keep HTTP scans;
whole-file browser parsers retain their independent 50 MiB limit.

`local_disk_limit_bytes` bounds Crab's staging envelope. Native cache usage is
managed by Cellar; use a filesystem quota for a hard cache-volume bound. Staging
still checks physical free space and accounts for retained transfer sessions.

Normal termination drains HTTP and Git work, then stops the native node with
`Preserve`. The private scale-down endpoint requests `Handoff`, which requires a
successor. Transport stays alive through the native drain. Incomplete shutdown
returns an error; it does not claim durable completion. See [CELLAR.md](../CELLAR.md).
