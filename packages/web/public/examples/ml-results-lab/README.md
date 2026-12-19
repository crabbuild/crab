# Results lab for classification and forecasting

Compare two model designs at two regularization strengths. The lab uses
fixed seeds and synthetic training, validation and test data. You need
Git, Crab and Python 3.10 or newer. No external packages are required.

```text
prepare ─┬─ train → evaluate → classification metrics
         └─ forecast         → demand and residuals
```

## Run the lab

[The driver](run-demo.py) uses `crab run` from Crab `2.0.0-alpha.1`.
If you built the CLI from this checkout, [run the sweep manually](#run-the-sweep-manually).

For an offline report, run the driver from this directory. Choose a new
destination. The driver initializes Git, starts two workers and saves a
comparison of all four runs.

```bash
python3 run-demo.py --destination /path/to/new/results-lab
```

## Compare the runs

1. Open the new repository in Crab Desktop and choose **Data Workflows → Results**.
2. Select all four runs. Use the linear model with L2 set to `0.001` as your baseline.
3. Open `reports/results-lab.html` for a self-contained offline view.

| View | What to explore |
| --- | --- |
| Learning | Train/validation log loss, eight curves, linked epoch zoom/cursor |
| Classification diagnostics | Precision/recall, ROC, calibration with binomial intervals |
| Cohorts | Precision, recall, accuracy; three customer cohorts; 95% Wilson intervals |
| Decision lab | Move the threshold slider, choose a cohort, brush a score range; confusion matrices update per run |
| Forecast | Demand, fitted forecast, residual bands and residuals; choose validation or test period |

The top-level `plots` list in [crab.yaml](crab.yaml) defines the charts.
Stage-level `plots` entries identify the generated paths. The model JSON
files are artifacts. Results captures parameters, metrics, templates, source
data, logs and stage lineage.

## Run the sweep manually

Start in a standalone copy of this directory with the files committed to
Git. The last command should list four successful runs.

```bash
crab data run --validate
crab exp queue -S train.capacity=linear,interactions -S train.l2=0.001,0.1
crab exp start --jobs 2
crab results list --json
```

Only the driver exports the offline report, IDs, normalized charts and
frozen runs to `reports/`. Use its `--crab /path/to/crab` option to select
the executable.

A remote is optional for local use. Configure one before publishing reports.

## Use your own visualization

`templates/*.json` are ordinary Vega-Lite 5 specifications. Crab supplies
`<DVC_METRIC_DATA>`, selected x/y, revision/grouping, labels and other supported
DVC anchors. All source-row fields remain available to authored templates:
`cohort`, `lower`, `upper`, `panel`, `actual`, `split`, and so on.

| Task | How to build the view |
| --- | --- |
| Plot observations | Select one y field for one row per observation, or several for one row per measure. |
| Preserve types | JSON and YAML retain auxiliary types. CSV and TSV normalize numbers and empty cells. Other cells remain text. |
| Combine views | Put the data anchor on a shared parent. Layer, facet or concatenate the children. |
| Link interactions | Simple compatible curves share a cursor automatically. Define selections and bound parameters for compound views. |
| Describe the chart | Add a top-level `description` and describe meaningful marks. Use live expressions for changing values. |

Generated brush targets stay interactive without adding empty screen-reader
marks. See Vega-Lite [composition](https://vega.github.io/vega-lite/docs/spec.html),
[parameters](https://vega.github.io/vega-lite/docs/parameter.html) and
[selections](https://vega.github.io/vega-lite/docs/selection.html).

**Offline limits.** The bundled renderer rejects external data, URLs and
supplied JavaScript. Results limits runs, series, points and bytes.
If dropping rows would change a diagnostic, Results rejects the view.
Aggregate upstream or split the chart into smaller plots.

## Interpret the results

| Output | What it measures |
| --- | --- |
| Customer labels | A nonlinear stochastic generator creates the example labels. |
| Forecast bands | The trend can include weekly seasonality. Bands use 1.96 times the validation residual RMS. Test coverage can differ from 95%. |
| Wilson intervals | Binomial sampling uncertainty within a run. They do not measure variation across training runs. |
| Decision lab | Sliders filter saved predictions. The trained model and frozen metrics stay unchanged. |
| Confusion matrix | Missing class pairs have zero counts. An empty selection shows no marks. |

The benchmark manifest records hashes for both datasets and the evaluator
source, along with the two held-out split definitions. This lab demonstrates
the visualization workflow and makes no model recommendation.

## Native acceptance

The packaged desktop test `results-complex.spec.ts` captures 14 screenshots.

1. Queue all four configurations and interact with each plot group.
2. Restart the app and verify that selection and zoom persist.
3. Publish and retrieve a report without the workflow or template files.

Compound views use the Results pane width. Wider layouts scroll, and
guide colors follow the application theme.
