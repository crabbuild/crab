# Hugging Face Dataset Viewer fixtures

`openapi.json` is the Reference_Viewer OpenAPI document. Viewer responses are
checked against it.

| Field | Value |
| --- | --- |
| Source | <https://github.com/huggingface/dataset-viewer/blob/b575d8a2c488a7d9fccf67ab89760025c6ad57d5/docs/source/openapi.json> |
| Commit | `b575d8a2c488a7d9fccf67ab89760025c6ad57d5` (latest commit touching the file when recorded) |
| SHA-256 | `63ee93eccfbbe320df441711ee777fac632cdd20b6598684c8f8ed733fe1dd11` |

The file is stored unmodified. To refresh it, run this from the repository
root, replacing `<commit>` with the new commit, then update this table and
rerun the Viewer tests.

```sh
curl -fsSL -o crates/crab-server/tests/fixtures/huggingface-viewer/openapi.json \
  https://raw.githubusercontent.com/huggingface/dataset-viewer/<commit>/docs/source/openapi.json
```
