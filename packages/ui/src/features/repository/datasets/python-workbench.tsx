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
import {
  ChevronDownIcon,
  PlayIcon,
  SquareFillIcon,
  SyncIcon,
} from "@primer/octicons-react";
import { useContext, useEffect, useId, useMemo, useRef, useState } from "react";
import { RequestIdentity } from "@/lib/request-lifetime";
import type { DatasetRow } from "./chart-data";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";
import { PythonEditor } from "./python-editor";
import { PythonOutputs } from "./python-outputs";
import type { startPythonLanguage } from "./python-language";
import { PythonProjectPanel } from "./python-project-panel";
import { loadProject, starter, type Dependency } from "./python-project";
import type { PythonMessage, PythonRequest } from "./python-worker";
import { PythonWorkspace } from "./python-workspace";

const sampleSize = 100;
const examples = {
  "Preview rows": starter,
  "Show a flow diagram": [
    'display({"text/markdown": """',
    "```mermaid",
    "flowchart LR",
    "    A[Dataset sample] --> B[Python analysis] --> C[Result]",
    "```",
    '"""}, raw=True)',
  ].join("\n"),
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
  | Exclude<PythonMessage, { state: "configured" | "types" }>
  | { state: "idle" }
  | { state: "starting" }
  | { state: "stopped" }
  | { state: "ready" };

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
  const account = useContext(RequestIdentity);
  const projectKey = JSON.stringify([
    "crab-python-project",
    account,
    repo.id,
    rev,
    config,
    split,
  ]);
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
          <Worksheet key={projectKey} projectKey={projectKey} sample={data} />
        )
      }
    </Result>
  );
}

function Worksheet({
  sample,
  projectKey,
}: {
  sample: Sample;
  projectKey: string;
}) {
  const help = useId();
  const worker = useRef<Worker>(null);
  const active = useRef(false);
  const [project, setProject] = useState(() => loadProject(projectKey));
  const [result, setResult] = useState<RunState>({ state: "idle" });
  const [versions, setVersions] = useState<Record<string, string>>({});
  const [dependencyError, setDependencyError] = useState("");
  const [packageTypes, setPackageTypes] = useState<Record<string, string>>({});
  const [language, setLanguage] =
    useState<ReturnType<typeof startPythonLanguage>>();
  const [languageFailed, setLanguageFailed] = useState(false);
  const [languageAttempt, setLanguageAttempt] = useState(0);
  const filesRef = useRef(project.files);
  filesRef.current = project.files;
  const columns = useMemo(
    () =>
      [...new Set(sample.rows.flatMap(({ row }) => Object.keys(row)))].slice(
        0,
        100,
      ),
    [sample.rows],
  );
  const busy =
    result.state === "starting" ||
    result.state === "running" ||
    result.state === "installing";
  const file =
    project.files.find(({ path }) => path === project.active) ??
    project.files[0];

  useEffect(() => () => worker.current?.terminate(), []);

  useEffect(() => {
    let disposed = false;
    let server: ReturnType<typeof startPythonLanguage> | undefined;
    setLanguage(undefined);
    setLanguageFailed(false);
    const fail = () => {
      if (!disposed) {
        setLanguage(undefined);
        setLanguageFailed(true);
      }
    };
    void import("./python-language")
      .then(async ({ startPythonLanguage }) => {
        if (disposed) return;
        server = startPythonLanguage(
          filesRef.current,
          packageTypes,
          columns,
          {
            select: (path) =>
              setProject((project) => ({ ...project, active: path })),
            edit: (path, source) =>
              setProject((project) => ({
                ...project,
                files: project.files.map((file) =>
                  file.path === path ? { ...file, source } : file,
                ),
              })),
          },
          fail,
        );
        if ((await server.ready) && !disposed) {
          server.reconcile(filesRef.current);
          setLanguage(server);
        }
      })
      .catch(fail);
    return () => {
      disposed = true;
      server?.close();
    };
  }, [packageTypes, columns, languageAttempt]);

  useEffect(() => {
    language?.reconcile(project.files);
  }, [language, project.files]);

  useEffect(() => {
    try {
      sessionStorage.setItem(projectKey, JSON.stringify(project));
    } catch {
      // Editing and execution still work in browsers with storage disabled.
    }
  }, [projectKey, project]);

  function disposeWorker() {
    active.current = false;
    worker.current?.terminate();
    worker.current = null;
    setVersions({});
  }

  function stop() {
    disposeWorker();
    setResult({ state: "stopped" });
  }

  function dispatch(command: PythonRequest) {
    active.current = true;
    setDependencyError("");
    function failed(message: string) {
      disposeWorker();
      if (command.action === "configure") {
        const error = message
          .split("\n")
          .find((line) =>
            /^(?:ValueError|RuntimeError|TypeError|OSError):/.test(line),
          );
        setDependencyError(error ?? message);
        setResult({ state: "stopped" });
      } else {
        setResult({ state: "error", message, output: [], restart: true });
      }
    }
    try {
      const current =
        worker.current ??
        new Worker(new URL("./python-worker.ts", import.meta.url), {
          type: "module",
        });
      worker.current = current;
      current.onmessage = ({ data }: MessageEvent<PythonMessage>) => {
        if (worker.current !== current) return;
        if (data.state === "types") {
          setPackageTypes((previous) =>
            Object.keys(previous).length === Object.keys(data.files).length &&
            Object.entries(data.files).every(
              ([path, source]) => previous[path] === source,
            )
              ? previous
              : data.files,
          );
          return;
        }
        const inProgress =
          data.state === "running" || data.state === "installing";
        if (!inProgress) active.current = false;
        if (data.state === "configured" && command.action === "configure") {
          setProject((existing) => ({
            ...existing,
            dependencies: command.setup.dependencies,
          }));
          setVersions(data.versions);
          setResult({ state: "ready" });
        } else if (data.state === "error" && command.action === "configure") {
          failed(data.message);
        } else if (data.state !== "configured") {
          setResult(data);
          if (data.state === "done") setVersions(data.versions);
          if (data.state === "error" && data.restart) disposeWorker();
        }
      };
      current.onerror = () => {
        if (worker.current === current)
          failed(
            "The Python worker stopped. Start a new session and try again.",
          );
      };
      setResult({ state: command.setup ? "starting" : "running" });
      current.postMessage(command);
    } catch (error) {
      failed(String(error));
    }
  }

  function run() {
    if (!file.source.trim() || active.current) return;
    dispatch({
      action: "run",
      entry: file.path,
      files: project.files,
      setup: worker.current
        ? undefined
        : {
            rows: sample.rows.map(({ row }) => row),
            dependencies: project.dependencies,
          },
    });
  }

  function changeDependencies(dependencies: Dependency[]) {
    if (active.current) return;
    disposeWorker();
    dispatch({
      action: "configure",
      setup: { rows: sample.rows.map(({ row }) => row), dependencies },
    });
  }

  function edit(source: string) {
    setProject((existing) => ({
      ...existing,
      files: existing.files.map((item) =>
        item.path === file.path ? { ...item, source } : item,
      ),
    }));
  }

  const count = sample.rows.length;
  const partial = sample.next_offset != null || !!sample.next_cursor;
  return (
    <PythonWorkspace
      summary={
        <p id={help} className="text-xs text-muted-foreground">
          {partial ? "First " : ""}
          {count.toLocaleString()} {count === 1 ? "row" : "rows"} in{" "}
          <code>rows</code>
          {" · Runs in your browser"}
        </p>
      }
      actions={
        <>
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm">
                Examples <ChevronDownIcon />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {Object.entries(examples).map(([label, source]) => (
                <DropdownMenuItem key={label} onSelect={() => edit(source)}>
                  {label}
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
          {worker.current && !busy && (
            <Button variant="ghost" size="sm" onClick={stop}>
              <SyncIcon /> Reset session
            </Button>
          )}
          {busy ? (
            <Button variant="outline" size="sm" onClick={stop}>
              <SquareFillIcon /> Stop
            </Button>
          ) : (
            <Button size="sm" onClick={run} disabled={!file.source.trim()}>
              <PlayIcon /> Run Python
            </Button>
          )}
        </>
      }
      files={
        <PythonProjectPanel
          project={project}
          changeProject={setProject}
          changeDependencies={changeDependencies}
          versions={versions}
          busy={busy}
          dependencyError={dependencyError}
        />
      }
      editor={
        <PythonEditor
          key={file.path}
          path={file.path}
          source={file.source}
          help={help}
          client={language?.client}
          languageFailed={languageFailed}
          retryLanguage={() => setLanguageAttempt((attempt) => attempt + 1)}
          onChange={edit}
          onRun={run}
        />
      }
      output={<Output result={result} />}
      outputHasError={result.state === "error"}
    />
  );
}

function Output({ result }: { result: RunState }) {
  if (
    result.state === "running" ||
    result.state === "starting" ||
    result.state === "installing"
  )
    return (
      <p
        role="status"
        className="flex items-center gap-2 p-3 text-sm text-muted-foreground"
      >
        <Spinner />{" "}
        {result.state === "starting"
          ? "Starting Python…"
          : result.state === "installing"
            ? "Installing dependencies…"
            : "Running analysis…"}
      </p>
    );
  if (
    result.state === "stopped" ||
    result.state === "idle" ||
    result.state === "ready"
  )
    return (
      <p role="status" className="p-3 text-sm text-muted-foreground">
        {result.state === "stopped"
          ? "Python session cleared. Run the code to start again."
          : result.state === "ready"
            ? "Dependencies updated. Run a file to continue."
            : "Run the code to see its result here."}
      </p>
    );
  return (
    <PythonOutputs
      items={result.output}
      error={result.state === "error" ? result.message : undefined}
    />
  );
}
