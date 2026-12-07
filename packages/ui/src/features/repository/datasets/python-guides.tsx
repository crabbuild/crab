import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  BookOpenIcon,
  ChevronDownIcon,
  CodeIcon,
  CommandIcon,
  DatabaseIcon,
  PackageIcon,
  TerminalIcon,
} from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
import { browserExamples } from "./python-browser-examples";
import { starter, type ProjectFile } from "./python-project";
import { PythonCode } from "./python-syntax";

const datasetsExample = browserExamples.datasets.source;

const examples = [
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
      ["hugging_face", "Create a Hugging Face dataset", datasetsExample],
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
        "flow_diagram",
        "Show a flow diagram",
        'display({"text/markdown": """\n```mermaid\nflowchart LR\n    A[Dataset sample] --> B[Python analysis] --> C[Result]\n```\n"""}, raw=True)',
      ],
    ],
  },
];

const menuWidth = "w-72 max-w-[calc(100vw-1rem)]";

export function PythonExamples({
  onSelect,
}: {
  onSelect: (file: ProjectFile) => void;
}) {
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="sm">
          <CodeIcon /> Examples <ChevronDownIcon />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className={menuWidth}>
        {examples.map(({ label, items }, index) => (
          <DropdownMenuGroup key={label}>
            {index > 0 && <DropdownMenuSeparator />}
            <DropdownMenuLabel>{label}</DropdownMenuLabel>
            {items.map(([name, title, source]) => (
              <DropdownMenuItem
                key={name}
                onSelect={() =>
                  onSelect({ path: `examples/${name}.py`, source })
                }
              >
                {title}
              </DropdownMenuItem>
            ))}
          </DropdownMenuGroup>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

const documents: {
  title: string;
  icon: typeof CodeIcon;
  description: string;
  content: ReactNode;
}[] = [
  {
    title: "Workbench basics",
    icon: TerminalIcon,
    description: "Explore the selected split and organize your analysis.",
    content: (
      <ul className="list-disc space-y-2 pl-5">
        <li>
          <strong>Rows</strong> browses the split. <strong>Profile</strong>{" "}
          summarizes it, and <strong>SQL workbench</strong> can filter and
          aggregate it.
        </li>
        <li>
          <strong>Python workbench</strong> starts with up to 100 rows from the
          selected commit. Use <strong>Examples</strong> to open a runnable file
          and <strong>Run Python</strong> to run the active tab.
        </li>
        <li>
          Create Python modules in <strong>Files</strong> and import them by
          path, such as <code>from metrics.summary import total</code>. Put
          packages under <code>src/</code> or alongside your scripts.{" "}
          <strong>Dependencies</strong> edits <code>pyproject.toml</code>.
        </li>
        <li>
          <strong>Commit project…</strong> reviews and saves your changes to
          <code> workbench/python/</code> in Git. Open the branch to find the
          saved project from any split. Before a commit, drafts stay in this
          browser tab.
        </li>
        <li>
          Resize the panes or open <strong>Full screen</strong>.{" "}
          <strong>Reset session</strong> clears Python variables and keeps the
          files.
        </li>
      </ul>
    ),
  },
  {
    title: "Data and output APIs",
    icon: DatabaseIcon,
    description: "Use the sample and return tables, charts, or console output.",
    content: (
      <>
        <p>
          <code>rows</code> is a list of dictionaries from the selected split. A
          file’s final expression is displayed automatically. Use{" "}
          <code>print()</code> for console text and <code>display()</code> for
          one or more results. Results can include DataFrames, Matplotlib
          figures, Markdown, and Vega or Vega-Lite charts.
        </p>
        <PythonCode
          code={`print(f"{len(rows)} rows in the sample")
display(rows[:5])
display({"text/markdown": "## Analysis complete"}, raw=True)`}
        />
      </>
    ),
  },
  {
    title: "Packages and Pyodide",
    icon: PackageIcon,
    description: "Install packages that can run in browser Python.",
    content: (
      <>
        <p>
          The workbench loads Pyodide packages such as pandas, NumPy and
          Matplotlib when your active file imports them. To save a package
          requirement with the project, open <strong>Dependencies</strong>.
          Browse the Pyodide catalog, search by package or import name, or enter
          a requirement directly, such as <code>pandas&gt;=3</code>. Type{" "}
          <code>pandas==</code> to complete the bundled version, then choose{" "}
          <strong>Install package</strong>.
        </p>
        <p>
          Enter an exact package name and choose <strong>Check on PyPI</strong>{" "}
          to inspect the latest release and complete its version. A pure Python
          wheel can still depend on packages that need a Pyodide build.
        </p>
        <p>
          To use Hugging Face Datasets, install <code>datasets</code> in
          Dependencies, then build a dataset from the sample.
        </p>
        <PythonCode code={datasetsExample} />
        <p>
          Packages with native extensions need a Pyodide build. The browser uses
          a Datasets version compatible with its bundled PyArrow.
        </p>
      </>
    ),
  },
  {
    title: "Editor and shortcuts",
    icon: CommandIcon,
    description: "Navigate, edit, and inspect Python code.",
    content: (
      <ul className="list-disc space-y-2 pl-5">
        <li>
          <strong>Ctrl or ⌘ + Enter</strong> runs the active file.
        </li>
        <li>
          <strong>Ctrl or ⌘ + F</strong> finds and replaces text.{" "}
          <strong>Ctrl or ⌘ + /</strong> toggles comments on selected lines.
        </li>
        <li>
          Use <strong>Python code actions</strong> for line navigation, editing,
          completion, definitions, references, renaming, and diagnostics.
        </li>
        <li>
          Hover over a symbol for its type or documentation. Hover over an
          underline to read a diagnostic.
        </li>
      </ul>
    ),
  },
  {
    title: "Load the full split",
    icon: BookOpenIcon,
    description:
      "Use the complete dataset from a terminal or external notebook.",
    content: (
      <>
        <p>
          Open <strong>Use with…</strong> in Data Studio, choose a library, and
          select <strong>Copy Python</strong>. Run the block in a Python virtual
          environment or external notebook. For private data on a server with
          sign-in, generate a repository read token under{" "}
          <strong>Git access</strong>.
        </p>
        <p>
          Crab’s <code>/datasets/source</code> endpoint lists the Parquet files
          for a configuration, split, and commit. Follow <code>next</code> to
          collect all pages. The generated example passes the file URLs to{" "}
          <code>load_dataset</code>. To process rows in batches, add{" "}
          <code>streaming=True</code> and iterate with{" "}
          <code>data.iter(batch_size=…)</code>.
        </p>
      </>
    ),
  },
];

export function PythonDocuments() {
  const [document, setDocument] = useState<(typeof documents)[number] | null>(
    null,
  );
  const trigger = useRef<HTMLButtonElement>(null);

  return (
    <>
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button ref={trigger} variant="outline" size="sm">
            <BookOpenIcon /> Documents <ChevronDownIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          className={menuWidth}
          onCloseAutoFocus={(event) => {
            if (document) event.preventDefault();
          }}
        >
          {documents.map((item) => (
            <DropdownMenuItem
              key={item.title}
              onSelect={() => setDocument(item)}
            >
              <item.icon aria-hidden /> {item.title}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
      <Dialog
        open={document !== null}
        onOpenChange={(open) => !open && setDocument(null)}
      >
        <DialogContent
          className="flex max-h-[calc(100dvh-2rem)] flex-col overflow-hidden sm:max-w-xl"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            trigger.current?.focus();
          }}
        >
          <DialogHeader className="pr-8">
            <DialogTitle>{document?.title}</DialogTitle>
            <DialogDescription>{document?.description}</DialogDescription>
          </DialogHeader>
          <div className="min-h-0 space-y-3 overflow-y-auto leading-relaxed [&_code]:font-mono [&_code]:text-xs">
            {document?.content}
          </div>
        </DialogContent>
      </Dialog>
    </>
  );
}
