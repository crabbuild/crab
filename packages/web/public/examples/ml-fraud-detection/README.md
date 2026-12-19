# Crab ML fraud-detection example

Run this four-stage workflow with Git, the current Crab CLI and Python 3.
It uses the Python standard library and can run entirely locally.

```text
transactions.csv → ingest → raw.csv
                             ↓
                          features → features.csv
                                          ↓
                                        train → fraud-model.pkl
                                                     ↓
                                                  evaluate
                                                     ↓
                                               metrics + plot
```

## Validate and run

Use a standalone copy of this directory and initialize Git there if needed.
Check that [the workflow](crab.yaml) shows four stages.

These commands use the CLI built from this checkout. With Crab
`2.0.0-alpha.1`, use `crab run` for `crab data run` and `crab workflow`
for `crab data workflow` throughout this example.

```bash
git init
crab data run --validate
crab data workflow dag
crab data run --parallelism 2 --json
```

## Inspect the result

Load the pickle model only if you trust its source and contents.

```bash
crab data workflow status --json
crab metrics show
crab plots show --json
python3 src/smoke_model.py
python3 src/check_quality_gate.py
```

## Verify cache reuse

```bash
crab data run --parallelism 2 --json
```

Expect cache hits for all four stages. Configure a remote before trying
remote cache, experiment sharing or a clean-client run.
