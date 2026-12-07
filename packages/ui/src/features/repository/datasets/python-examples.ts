import { browserExamples } from "./python-browser-examples";
import { starter, type ProjectFile } from "./python-project";

type Example = [
  name: string,
  title: string,
  source: string,
  modules?: ProjectFile[],
];
type ExampleGroup = { label: string; items: Example[] };

const profileModule = `def describe_rows(rows):
    columns = list(dict.fromkeys(key for row in rows for key in row))
    return {
        "sample_rows": len(rows),
        "columns": len(columns),
        "missing_cells": sum(row.get(key) is None for row in rows for key in columns),
    }`;

export const examples: ExampleGroup[] = [
  {
    label: "Explore the sample",
    items: [
      ["preview", "Preview rows", starter],
      [
        "columns",
        "Inspect columns and types",
        `columns = dict.fromkeys(key for row in rows for key in row)
[
    {
        "column": key,
        "types": ", ".join(sorted({type(row[key]).__name__ for row in rows
                                   if row.get(key) is not None})),
    }
    for key in columns
]`,
      ],
      [
        "missing_values",
        "Count missing values",
        `columns = dict.fromkeys(key for row in rows for key in row)
[
    {"column": key, "missing": sum(row.get(key) is None for row in rows)}
    for key in columns
]`,
      ],
      [
        "value_counts",
        "Count values",
        `from collections import Counter

# Replace this with the name of the column you want to group by.
column = next(iter(rows[0]), "") if rows else ""
counts = Counter(str(row.get(column)) for row in rows)
[{"value": value, "count": count} for value, count in counts.most_common(10)]`,
      ],
      [
        "filter_columns",
        "Filter rows and select columns",
        `columns = list(dict.fromkeys(key for row in rows for key in row))
if columns:
    # Change the first column to the field you want to check.
    required = columns[0]
    selected = columns[:3]
    display([
        {key: row.get(key) for key in selected}
        for row in rows if row.get(required) is not None
    ][:10])`,
      ],
      [
        "duplicate_rows",
        "Find duplicate rows",
        `from collections import Counter
import json

# Use sorted keys so field order does not affect the comparison.
keys = [json.dumps(row, sort_keys=True, default=str) for row in rows]
counts = Counter(keys)
display([
    {"occurrences": count, "row": json.loads(key)}
    for key, count in counts.most_common() if count > 1
] or "No duplicate rows in the sample.")`,
      ],
    ],
  },
  {
    label: "Analyze with Python libraries",
    items: [
      [
        "pandas_summary",
        "Summarize with pandas",
        `import pandas as pd

frame = pd.DataFrame(rows)
if not frame.empty:
    display(frame.describe(include="all").T.reset_index(names="column"))`,
      ],
      [
        "numpy_percentiles",
        "Calculate NumPy percentiles",
        `import numpy as np

# Crab can represent large integers as strings in the row sample.
def numeric_values(row, column):
    try:
        return float(row[column])
    except (KeyError, TypeError, ValueError):
        return np.nan

columns = dict.fromkeys(key for row in rows for key in row)
summary = []
for column in columns:
    values = np.array([numeric_values(row, column) for row in rows])
    values = values[np.isfinite(values)]
    if values.size:
        p25, median, p75 = np.percentile(values, [25, 50, 75])
        summary.append({"column": column, "p25": p25, "median": median, "p75": p75})
summary`,
      ],
      [
        "polars_filter",
        "Filter and select with Polars",
        `import polars as pl

frame = pl.DataFrame(rows, infer_schema_length=None, strict=False)
if frame.width:
    column = frame.columns[0]
    display(frame.filter(pl.col(column).is_not_null()).select(frame.columns[:3]).head(10))`,
      ],
      [
        "pandas_groupby",
        "Group and aggregate with pandas",
        `import pandas as pd

frame = pd.DataFrame(rows)
if not frame.empty and len(frame.columns):
    # Pick a text column where possible and count the missing group too.
    column = next(
        (key for key in frame if frame[key].dropna().map(lambda value: isinstance(value, str)).all()),
        frame.columns[0],
    )
    counts = frame[column].map(lambda value: str(value)).value_counts(dropna=False)
    display(counts.head(10).rename_axis("value").reset_index(name="sample_rows"))`,
      ],
      [
        "arrow_table",
        "Inspect an Arrow schema",
        `import pyarrow as pa

table = pa.Table.from_pylist(rows)
print(f"{table.num_rows} rows · {table.num_columns} columns")
display([
    {"column": field.name, "type": str(field.type), "nullable": field.nullable}
    for field in table.schema
])`,
      ],
      [
        "hugging_face",
        "Create a Hugging Face dataset",
        browserExamples.datasets.source,
      ],
    ],
  },
  {
    label: "Visualize results",
    items: [
      [
        "matplotlib_chart",
        "Plot value counts with Matplotlib",
        `from collections import Counter

import matplotlib.pyplot as plt

if rows and rows[0]:
    column = next(iter(rows[0]))
    counts = Counter(str(row.get(column))[:30] for row in rows)
    labels, values = zip(*counts.most_common(8))
    fig, ax = plt.subplots(figsize=(6, 3), layout="constrained")
    ax.barh(labels, values)
    ax.invert_yaxis()
    ax.set(xlabel="Sample rows", title=f"Most frequent values in {column}")`,
      ],
      [
        "vega_categories",
        "Build a Vega-Lite chart",
        `from collections import Counter

if rows and rows[0]:
    column = next(iter(rows[0]))
    counts = Counter(str(row.get(column))[:40] for row in rows)
    values = [{"value": value, "count": count} for value, count in counts.most_common(8)]
    spec = {
        "title": f"Most frequent values in {column}",
        "data": {"values": values},
        "mark": "bar",
        "encoding": {
            "x": {"field": "count", "type": "quantitative", "title": "Sample rows"},
            "y": {"field": "value", "type": "nominal", "sort": "-x"},
            "tooltip": [{"field": "value"}, {"field": "count"}],
        },
    }
    display({"application/vnd.vegalite.v5+json": spec}, raw=True)`,
      ],
      [
        "flow_diagram",
        "Show a flow diagram",
        'display({"text/markdown": """\n```mermaid\nflowchart LR\n    A[Dataset sample] --> B[Python analysis] --> C[Result]\n```\n"""}, raw=True)',
      ],
    ],
  },
  {
    label: "Build a reusable project",
    items: [
      [
        "reproducible_sample",
        "Take a reproducible sample",
        `from random import Random

# This samples the rows already loaded into the workbench.
seed = 42
selection = Random(seed).sample(rows, min(10, len(rows)))
display(selection)`,
      ],
      [
        "project_report",
        "Run a multi-file report",
        `from workbench_recipes.profile import describe_rows

report = describe_rows(rows)
print(f"Checked {report['sample_rows']} sample rows")
display([report])`,
        [
          {
            path: "src/workbench_recipes/__init__.py",
            source: '"""Reusable dataset checks."""',
          },
          { path: "src/workbench_recipes/profile.py", source: profileModule },
        ],
      ],
    ],
  },
];

export type OpenExample = (file: ProjectFile, modules?: ProjectFile[]) => void;

export function loadExample(
  [name, , source, modules]: Example,
  open: OpenExample,
) {
  open({ path: `examples/${name}.py`, source }, modules);
}
