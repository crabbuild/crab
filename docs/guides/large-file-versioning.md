# Large-File Versioning Guide

Crab diff compares committed Crab pointer files by chunk sequence. It reports
changed files, changed byte ranges, and reuse metrics without hydrating the full
payload.

## Chunk Diff

From a checkout containing both tags, substitute your own revisions
and tracked model path.

```sh
crab diff model-v1 model-v2 --byte-ranges -- models/model.safetensors
```

```text
Changed byte range → check the model header or dataset footer
                      ├─ mapping exists → identify affected records
                      └─ no mapping     → report byte offsets only
```

See [diff options](diff.md) for statistics and per-segment output.

## Format Hints

Safetensors and Parquet examples should treat annotations as hints. Use
verified range reads, file headers, Parquet footers, or sidecar metadata before
claiming that a tensor, row group, document chunk, or embedding unit changed.

## RAG and Model Evaluation

For incremental embeddings, enqueue changed files and byte ranges first, then
map those ranges to document spans only when sidecar metadata proves the
mapping. For evaluation, record dataset rev, model rev, prompt rev, metrics
path, and diff summary in an evidence bundle.
