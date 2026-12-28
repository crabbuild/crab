import { Disclosure } from "@/components/ui/collapsible";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  endpoint,
  requestExactIntegers,
  useRequest,
  type Repository,
} from "@/lib/api";
import { PlayIcon, SquareFillIcon, SyncIcon } from "@primer/octicons-react";
import {
  useContext,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { RequestIdentity } from "@/lib/request-lifetime";
import type { DatasetRow } from "./chart-data";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";
import { PythonEditorTabs } from "./python-editor-tabs";
import type { DependencyUpdate } from "./python-dependencies";
import { PythonDocuments, PythonExamples } from "./python-guides";
import { PythonOutputs } from "./python-outputs";
import type { startPythonLanguage } from "./python-language";
import { PythonProjectPanel } from "./python-project-panel";
import { PythonProjectCommit } from "./python-project-commit";
import {
  loadTrackedPython,
  pythonProjectEdits,
  type TrackedPythonFile,
} from "./python-repository";
import {
  closeProjectTab,
  isPythonPath,
  loadProject,
  openProjectFile,
  projectEnvironment,
  projectFolder,
  pyprojectPath,
  withProjectDependencies,
  type Dependency,
  type ProjectFile,
  type PythonProject,
} from "./python-project";
import { pathHex } from "./model";
import type { PythonMessage, PythonRequest } from "./python-worker";
import { PythonWorkspace } from "./python-workspace";

const sampleSize = 100;

type Props = {
  repo: Repository;
  rev: string;
  config: string;
  split: string;
  csrf: string;
  branch?: string;
  example?: { file: ProjectFile; consume: () => void };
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
  | Exclude<PythonMessage, { state: "configured" | "environment" }>
  | { state: "idle" }
  | { state: "starting" }
  | { state: "stopped" }
  | { state: "ready" };

function createWorker() {
  return new Worker(new URL("./python-worker.ts", import.meta.url), {
    type: "module",
  });
}

function samePackages(
  left: Record<string, string>,
  right: Record<string, string>,
) {
  return (
    Object.keys(left).length === Object.keys(right).length &&
    Object.entries(left).every(([name, value]) => right[name] === value)
  );
}

function openExample(
  project: PythonProject,
  file: ProjectFile,
  modules: ProjectFile[] = [],
) {
  const existing = new Set(project.files.map(({ path }) => path));
  const added = [file, ...modules].filter(({ path }) => !existing.has(path));
  const draft = added.length
    ? { ...project, files: [...project.files, ...added] }
    : project;
  return openProjectFile(draft, file.path);
}

async function loadSample(
  ...args: Parameters<typeof requestExactIntegers<Sample | PendingPreparation>>
) {
  const result = await requestExactIntegers<Sample | PendingPreparation>(
    ...args,
  );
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
  branch,
  example,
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
  const tracked = useRequest(
    endpoint(repo, "tree", {
      rev,
      path_hex: pathHex(projectFolder),
      limit: "200",
    }),
    repo.id,
    loadTrackedPython,
  );
  const pending =
    sample.data && "state" in sample.data ? sample.data : undefined;
  const rows = sample.data && "rows" in sample.data ? sample.data : undefined;
  const sampleNotice = pending ? (
    <Disclosure
      className="shrink-0 border-b px-3 py-2 text-xs"
      summary="Prepare the dataset sample to run Python"
    >
      <div className="pt-2">
        <IndexPreparing
          repo={repo}
          rev={rev}
          config={config}
          split={split}
          csrf={csrf}
          job={pending.job}
          onRetry={sample.retry}
        />
      </div>
    </Disclosure>
  ) : rows ? null : (
    <div className="shrink-0 border-b px-3 py-2 text-xs">
      <Result state={sample} timingLabel="Python sample">
        {() => null}
      </Result>
    </div>
  );
  return (
    <Result state={tracked} timingLabel="Python project">
      {(files) => (
        <Worksheet
          key={projectKey}
          projectKey={projectKey}
          sample={rows}
          sampleNotice={sampleNotice}
          rev={rev}
          selection={{ config, split }}
          example={example}
          repo={repo}
          branch={branch}
          tracked={files}
        />
      )}
    </Result>
  );
}

function Worksheet({
  sample,
  sampleNotice,
  rev,
  selection,
  projectKey,
  example,
  repo,
  branch,
  tracked,
}: {
  sample?: Sample;
  sampleNotice: ReactNode;
  rev: string;
  selection: { config: string; split: string };
  projectKey: string;
  example?: Props["example"];
  repo: Repository;
  branch?: string;
  tracked: TrackedPythonFile[];
}) {
  const help = useId();
  const worker = useRef<Worker>(null);
  const pendingWorker = useRef<Worker>(null);
  const workerEnvironment = useRef<string | undefined>(undefined);
  const runButton = useRef<HTMLButtonElement>(null);
  const active = useRef(false);
  const [project, setProject] = useState(() =>
    loadProject(projectKey, tracked),
  );
  const [result, setResult] = useState<RunState>({ state: "idle" });
  const [versions, setVersions] = useState<Record<string, string>>({});
  const [dependencyUpdate, setDependencyUpdate] = useState<DependencyUpdate>();
  const [packageTypes, setPackageTypes] = useState<Record<string, string>>({});
  const [language, setLanguage] =
    useState<ReturnType<typeof startPythonLanguage>>();
  const [languageFailed, setLanguageFailed] = useState(false);
  const [languageAttempt, setLanguageAttempt] = useState(0);
  const filesRef = useRef(project.files);
  filesRef.current = project.files;
  const columns = useMemo(
    () =>
      [...new Set(sample?.rows.flatMap(({ row }) => Object.keys(row)))].slice(
        0,
        100,
      ),
    [sample],
  );
  const updatingDependencies = dependencyUpdate?.state === "installing";
  const busy =
    updatingDependencies ||
    result.state === "starting" ||
    result.state === "running" ||
    result.state === "installing";
  const file = project.files.find(({ path }) => path === project.active);
  const manifest =
    project.files.find(({ path }) => path === pyprojectPath)?.source ?? "";
  const environment = useMemo(() => projectEnvironment(manifest), [manifest]);
  const requirements = JSON.stringify(environment.dependencies);
  const edits = useMemo(
    () => pythonProjectEdits(project.files, tracked),
    [project.files, tracked],
  );

  useEffect(() => {
    if (!example) return;
    setProject((project) => openExample(project, example.file));
    runButton.current?.focus({ preventScroll: true });
    example.consume();
  }, [example]);

  useEffect(
    () => () => {
      worker.current?.terminate();
      pendingWorker.current?.terminate();
    },
    [],
  );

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
          filesRef.current.filter(({ path }) => isPythonPath(path)),
          packageTypes,
          columns,
          {
            select: openFile,
            edit,
          },
          fail,
        );
        if ((await server.ready) && !disposed) {
          server.reconcile(
            filesRef.current.filter(({ path }) => isPythonPath(path)),
          );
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
    language?.reconcile(project.files.filter(({ path }) => isPythonPath(path)));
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
    workerEnvironment.current = undefined;
    setVersions({});
  }

  function stop() {
    if (pendingWorker.current) {
      pendingWorker.current.terminate();
      pendingWorker.current = null;
      setDependencyUpdate(undefined);
      return;
    }
    disposeWorker();
    setResult({ state: "stopped" });
  }

  function applyEnvironment(
    data: Extract<PythonMessage, { state: "configured" | "environment" }>,
    dependencies?: Dependency[],
  ) {
    const environment = workerEnvironment.current;
    setVersions(data.versions);
    setPackageTypes((previous) =>
      samePackages(previous, data.types) ? previous : data.types,
    );
    setProject((project) => {
      return {
        ...(dependencies
          ? withProjectDependencies(project, dependencies)
          : project),
        resolved: data.versions,
        environment,
      };
    });
  }

  function dispatch(command: Extract<PythonRequest, { action: "run" }>) {
    active.current = true;
    function failed(message: string) {
      disposeWorker();
      setResult({ state: "error", message, output: [], restart: true });
    }
    try {
      const current = worker.current ?? createWorker();
      worker.current = current;
      current.onmessage = ({ data }: MessageEvent<PythonMessage>) => {
        if (worker.current !== current) return;
        if (data.state === "environment") {
          applyEnvironment(data);
          return;
        }
        if (data.state === "configured") return;
        if (data.state === "done" || data.state === "error")
          active.current = false;
        setResult(data);
        if (data.state === "error" && data.restart) disposeWorker();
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
    if (
      !sample ||
      !file?.source.trim() ||
      !isPythonPath(file.path) ||
      environment.error ||
      active.current ||
      pendingWorker.current
    )
      return;
    if (worker.current && workerEnvironment.current !== requirements)
      disposeWorker();
    workerEnvironment.current = requirements;
    dispatch({
      action: "run",
      entry: file.path,
      files: project.files,
      rows: sample.rows.map(({ row }) => row),
      setup: worker.current
        ? undefined
        : {
            dependencies: environment.dependencies,
            resolved:
              project.environment === requirements
                ? project.resolved
                : undefined,
          },
    });
  }

  function changeDependencies(dependencies: Dependency[]) {
    if (environment.error || active.current || pendingWorker.current) return;
    setDependencyUpdate({ state: "installing" });
    function failed(message: string) {
      pendingWorker.current?.terminate();
      pendingWorker.current = null;
      const detail = message
        .split("\n")
        .find((line) =>
          /^(?:ValueError|RuntimeError|TypeError|OSError):/.test(line),
        );
      setDependencyUpdate({
        state: "failed",
        dependencies,
        message: detail ?? message,
      });
    }
    try {
      // Resolve in isolation so a partial install can never replace the running environment.
      const candidate = createWorker();
      pendingWorker.current = candidate;
      candidate.onmessage = ({ data }: MessageEvent<PythonMessage>) => {
        if (pendingWorker.current !== candidate) return;
        if (data.state === "error") return failed(data.message);
        if (data.state !== "configured") return;
        if (
          filesRef.current.find(({ path }) => path === pyprojectPath)
            ?.source !== manifest
        )
          return failed(
            "pyproject.toml changed during installation. Review it and try again.",
          );
        pendingWorker.current = null;
        const selection = JSON.stringify(dependencies);
        if (
          worker.current &&
          selection === workerEnvironment.current &&
          selection === requirements &&
          samePackages(versions, data.versions)
        ) {
          candidate.terminate();
          setDependencyUpdate({ state: "current" });
          return;
        }
        worker.current?.terminate();
        worker.current = candidate;
        workerEnvironment.current = selection;
        applyEnvironment(data, dependencies);
        setResult({ state: "ready" });
        setDependencyUpdate({ state: "updated" });
      };
      candidate.onerror = () => {
        if (pendingWorker.current === candidate)
          failed("The dependency worker stopped. Try again.");
      };
      const request: PythonRequest = {
        action: "configure",
        setup: { dependencies },
      };
      candidate.postMessage(request);
    } catch (error) {
      failed(String(error));
    }
  }

  function openFile(path: string) {
    setProject((project) => openProjectFile(project, path));
  }

  function selectExample(file: ProjectFile, modules?: ProjectFile[]) {
    setProject((project) => openExample(project, file, modules));
  }

  function edit(path: string, source: string) {
    setProject((existing) => ({
      ...existing,
      files: existing.files.map((item) =>
        item.path === path ? { ...item, source } : item,
      ),
    }));
  }

  const count = sample?.rows.length ?? 0;
  const partial = sample?.next_offset != null || !!sample?.next_cursor;
  return (
    <PythonWorkspace
      summary={
        <p id={help} className="text-xs text-muted-foreground">
          {sample && (
            <>
              {partial ? "First " : ""}
              {count.toLocaleString()} {count === 1 ? "row" : "rows"} in{" "}
              <code>rows</code>
              {" · "}
            </>
          )}
          Runs in your browser
        </p>
      }
      tools={
        <>
          <PythonExamples onSelect={selectExample} />
          <PythonDocuments onSelect={selectExample} />
          {branch && repo.access === "write" && !repo.archived && (
            <PythonProjectCommit
              key={branch}
              repo={repo}
              branch={branch}
              rev={rev}
              selection={selection}
              edits={edits}
              disabled={busy || !!environment.error}
            />
          )}
          {worker.current && !busy && (
            <Button variant="ghost" size="sm" onClick={stop}>
              <SyncIcon /> Reset session
            </Button>
          )}
        </>
      }
      action={
        busy ? (
          <Button
            variant="outline"
            size="sm"
            className="max-sm:min-h-11"
            onClick={stop}
          >
            <SquareFillIcon /> {updatingDependencies ? "Cancel update" : "Stop"}
          </Button>
        ) : (
          <Button
            ref={runButton}
            size="sm"
            className="max-sm:min-h-11"
            onClick={run}
            disabled={
              !sample ||
              !file?.source.trim() ||
              !isPythonPath(file.path) ||
              !!environment.error
            }
          >
            <PlayIcon /> Run Python
          </Button>
        )
      }
      files={
        <PythonProjectPanel
          project={project}
          edits={edits}
          changeProject={setProject}
          changeDependencies={changeDependencies}
          versions={workerEnvironment.current === requirements ? versions : {}}
          resolved={
            project.environment === requirements ? project.resolved : {}
          }
          dependencies={environment.dependencies}
          dependencyError={environment.error}
          busy={busy}
          dependencyUpdate={dependencyUpdate}
        />
      }
      editor={
        <div className="flex h-full min-h-0 flex-col">
          {sampleNotice}
          {environment.error && (
            <p
              role="alert"
              className="shrink-0 border-b px-3 py-2 text-xs text-destructive"
            >
              Fix pyproject.toml to run the project. {environment.error}
            </p>
          )}
          <div className="min-h-0 flex-1">
            <PythonEditorTabs
              project={project}
              select={openFile}
              close={(path) =>
                setProject((project) => closeProjectTab(project, path))
              }
              edit={edit}
              help={help}
              client={language?.client}
              languageFailed={languageFailed}
              retryLanguage={() => setLanguageAttempt((attempt) => attempt + 1)}
              onRun={run}
            />
          </div>
        </div>
      }
      output={<Output result={result} />}
      hasOutput={result.state === "done" || result.state === "error"}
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
