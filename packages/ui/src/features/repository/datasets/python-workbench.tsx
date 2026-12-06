import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Spinner } from "@/components/ui/spinner";
import { endpoint, request, useRequest, type Repository } from "@/lib/api";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { python } from "@codemirror/lang-python";
import {
  indentOnInput,
  indentUnit,
  syntaxHighlighting,
} from "@codemirror/language";
import {
  drawSelection,
  EditorView,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import {
  ChevronDownIcon,
  PlayIcon,
  SquareFillIcon,
  SyncIcon,
} from "@primer/octicons-react";
import { useEffect, useId, useRef, useState } from "react";
import type { DatasetRow } from "./chart-data";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";
import { pythonHighlight } from "./python-syntax";
import type { PythonMessage, PythonOutput, PythonRun } from "./python-worker";

const sampleSize = 100;
const examples = {
  "Preview rows": "# Show the first five rows.\nrows[:5]",
  "Count missing values": [
    "columns = list(dict.fromkeys(key for row in rows for key in row))",
    "[",
    '    {"column": key, "missing": sum(row.get(key) is None for row in rows)}',
    "    for key in columns",
    "]",
  ].join("\n"),
  "Count values": [
    "from collections import Counter",
    "",
    "# Replace this with the name of a column to group by.",
    'column = next(iter(rows[0]), "") if rows else ""',
    "counts = Counter(str(row.get(column)) for row in rows)",
    '[{"value": value, "count": count} for value, count in counts.most_common(10)]',
  ].join("\n"),
};

type Props = {
  repo: Repository;
  rev: string;
  config: string;
  split: string;
  csrf: string;
};
type Sample = {
  commit: string;
  config: string;
  split: string;
  rows: DatasetRow[];
  next_offset: number | null;
  next_cursor?: string | null;
};
type RunState =
  | PythonMessage
  | { state: "idle" }
  | { state: "starting" }
  | { state: "stopped" };

const editorTheme = EditorView.theme({
  "&": { color: "var(--foreground)", backgroundColor: "var(--background)" },
  ".cm-scroller": {
    fontFamily: "var(--font-mono)",
    fontSize: "var(--text-caption)",
    lineHeight: "1.65",
  },
  ".cm-content": {
    minHeight: "14rem",
    paddingBlock: "10px",
    caretColor: "var(--foreground)",
  },
  ".cm-line": { paddingInline: "10px" },
  ".cm-gutters": {
    backgroundColor: "var(--muted)",
    color: "var(--muted-foreground)",
    border: "0",
  },
  ".cm-lineNumbers .cm-gutterElement": { paddingInline: "8px" },
  ".cm-selectionBackground, ::selection": {
    backgroundColor: "var(--secondary) !important",
  },
  ".cm-cursor": { borderLeftColor: "var(--foreground)" },
  "&.cm-focused": { outline: "none" },
});

async function loadSample(
  ...args: Parameters<typeof request<Sample | PendingPreparation>>
) {
  const result = await request<Sample | PendingPreparation>(...args);
  const { data } = result;
  const selection = new URL(args[0], window.location.origin).searchParams;
  if (
    !("state" in data) &&
    (data.commit !== selection.get("rev") ||
      data.config !== selection.get("config") ||
      data.split !== selection.get("split"))
  )
    throw new Error("The sample changed revisions. Try loading it again.");
  return result;
}

export default function PythonWorkbench({
  repo,
  rev,
  config,
  split,
  csrf,
}: Props) {
  const sample = useRequest(
    endpoint(repo, "datasets/rows", {
      rev,
      config,
      split,
      length: String(sampleSize),
    }),
    repo.id,
    loadSample,
    {
      interval: (data) => ("state" in data ? preparationPoll(data) : null),
    },
  );
  return (
    <Result state={sample} timingLabel="Python sample">
      {(data) =>
        "state" in data ? (
          <IndexPreparing
            repo={repo}
            rev={rev}
            config={config}
            split={split}
            csrf={csrf}
            job={data.job}
            onRetry={sample.retry}
          />
        ) : (
          <Worksheet sample={data} />
        )
      }
    </Result>
  );
}

function Worksheet({ sample }: { sample: Sample }) {
  const help = useId();
  const container = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView>(null);
  const worker = useRef<Worker>(null);
  const active = useRef(false);
  const runRef = useRef(() => {});
  const [canRun, setCanRun] = useState(true);
  const [result, setResult] = useState<RunState>({ state: "idle" });
  const busy = result.state === "starting" || result.state === "running";

  function disposeWorker() {
    active.current = false;
    worker.current?.terminate();
    worker.current = null;
  }

  function run() {
    const code = editor.current?.state.doc.toString();
    if (!code?.trim() || active.current) return;
    active.current = true;
    try {
      const current =
        worker.current ??
        new Worker(new URL("./python-worker.ts", import.meta.url), {
          type: "module",
        });
      const starting = !worker.current;
      if (starting) {
        worker.current = current;
        current.onmessage = ({ data }: MessageEvent<PythonMessage>) => {
          if (worker.current !== current) return;
          if (data.state !== "running") active.current = false;
          setResult(data);
          if (data.state === "error" && data.restart) disposeWorker();
        };
        current.onerror = () => {
          if (worker.current !== current) return;
          disposeWorker();
          setResult({
            state: "error",
            message:
              "The Python worker stopped. Run again to start a new session.",
            console: "",
            restart: true,
          });
        };
      }
      setResult({ state: starting ? "starting" : "running" });
      current.postMessage({
        code,
        rows: starting ? sample.rows.map(({ row }) => row) : [],
      } satisfies PythonRun);
    } catch (error) {
      disposeWorker();
      setResult({
        state: "error",
        message: String(error),
        console: "",
        restart: true,
      });
    }
  }
  runRef.current = run;

  useEffect(() => {
    if (!container.current) return;
    const runFromEditor = () => {
      runRef.current();
      return true;
    };
    const view = new EditorView({
      parent: container.current,
      doc: examples["Preview rows"],
      extensions: [
        python(),
        syntaxHighlighting(pythonHighlight),
        lineNumbers(),
        history(),
        drawSelection(),
        indentOnInput(),
        indentUnit.of("    "),
        EditorView.lineWrapping,
        editorTheme,
        keymap.of([
          { key: "Ctrl-Enter", run: runFromEditor },
          { mac: "Cmd-Enter", run: runFromEditor },
          ...defaultKeymap,
          ...historyKeymap,
        ]),
        EditorView.contentAttributes.of({
          "aria-label": "Python code",
          "aria-describedby": help,
          "aria-multiline": "true",
          autocapitalize: "off",
          spellcheck: "false",
        }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged)
            setCanRun(!!update.state.doc.toString().trim());
        }),
      ],
    });
    editor.current = view;
    return () => {
      editor.current = null;
      view.destroy();
      disposeWorker();
    };
  }, [help]);

  const count = sample.rows.length;
  const partial = sample.next_offset != null || !!sample.next_cursor;
  return (
    <section
      aria-label="Python workbench"
      className="min-w-0 overflow-hidden rounded-lg border bg-background"
    >
      <header className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-b bg-muted/40 px-3 py-2">
        <div>
          <h2 className="text-sm font-semibold">Python workbench</h2>
          <p id={help} className="text-xs text-muted-foreground">
            {partial ? "First " : ""}
            {count.toLocaleString()} {count === 1 ? "row" : "rows"} in{" "}
            <code>rows</code>
            {" · Runs in your browser"}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm">
                Examples <ChevronDownIcon />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {Object.entries(examples).map(([label, code]) => (
                <DropdownMenuItem
                  key={label}
                  onSelect={() => {
                    const view = editor.current;
                    if (view)
                      view.dispatch({
                        changes: {
                          from: 0,
                          to: view.state.doc.length,
                          insert: code,
                        },
                      });
                  }}
                >
                  {label}
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
          {worker.current && !busy && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                disposeWorker();
                setResult({ state: "stopped" });
              }}
            >
              <SyncIcon /> Reset session
            </Button>
          )}
          {busy ? (
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                disposeWorker();
                setResult({ state: "stopped" });
              }}
            >
              <SquareFillIcon /> Stop
            </Button>
          ) : (
            <Button size="sm" onClick={run} disabled={!canRun}>
              <PlayIcon /> Run Python
            </Button>
          )}
        </div>
      </header>
      <div className="grid min-w-0 md:grid-cols-2">
        <div className="min-w-0">
          <div className="flex min-h-8 items-center justify-between gap-2 border-b px-3 text-xs text-muted-foreground">
            <span className="font-mono">analysis.py</span>
            <kbd>Ctrl/⌘ + Enter</kbd>
          </div>
          <div
            className="max-h-[55vh] overflow-auto focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring"
            ref={container}
          />
        </div>
        <section
          aria-label="Python output"
          className="min-w-0 border-t md:border-l md:border-t-0"
        >
          <h3 className="m-0 flex min-h-8 items-center border-b px-3 text-xs font-medium">
            Output
          </h3>
          <Output result={result} />
        </section>
      </div>
    </section>
  );
}

function Output({ result }: { result: RunState }) {
  if (result.state === "running" || result.state === "starting")
    return (
      <p
        role="status"
        className="flex items-center gap-2 p-3 text-sm text-muted-foreground"
      >
        <Spinner />{" "}
        {result.state === "starting" ? "Starting Python…" : "Running analysis…"}
      </p>
    );
  if (result.state === "stopped" || result.state === "idle")
    return (
      <p role="status" className="p-3 text-sm text-muted-foreground">
        {result.state === "stopped"
          ? "Python session cleared. Run the code to start again."
          : "Run the code to see its result here."}
      </p>
    );
  const output: PythonOutput = result.state === "done" ? result.output : {};
  return (
    <div className="max-h-[55vh] min-w-0 overflow-auto">
      {result.state === "error" && (
        <pre
          role="alert"
          className="whitespace-pre-wrap break-words border-b p-3 font-mono text-xs text-destructive"
        >
          {result.message}
        </pre>
      )}
      {output.table && (
        <>
          {output.table.total > output.table.rows.length && (
            <p className="px-3 py-2 text-xs text-muted-foreground">
              Showing {output.table.rows.length} of{" "}
              {output.table.total.toLocaleString()} rows
            </p>
          )}
          <table
            aria-label="Python result"
            className="w-full text-left font-mono text-xs"
          >
            <thead className="bg-muted/40">
              <tr>
                {output.table.columns.map((column) => (
                  <th
                    scope="col"
                    key={column}
                    className="border-b px-3 py-2 font-medium"
                  >
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {output.table.rows.map((row, i) => (
                <tr key={i} className="border-b last:border-b-0">
                  {row.map((value, j) => (
                    <td
                      key={j}
                      className="max-w-64 whitespace-pre-wrap px-3 py-2 align-top [overflow-wrap:anywhere]"
                    >
                      {value ?? (
                        <span className="text-muted-foreground">null</span>
                      )}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
      {output.text !== undefined && (
        <pre className="whitespace-pre-wrap break-words p-3 font-mono text-xs">
          {output.text}
        </pre>
      )}
      {result.console && (
        <pre
          aria-label="Python console"
          className="whitespace-pre-wrap break-words border-t p-3 font-mono text-xs"
        >
          {result.console}
        </pre>
      )}
      {result.state === "done" &&
        !output.table &&
        output.text === undefined &&
        !result.console && (
          <p role="status" className="p-3 text-sm text-muted-foreground">
            Run complete.
          </p>
        )}
    </div>
  );
}
