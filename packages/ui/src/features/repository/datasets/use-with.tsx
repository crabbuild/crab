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
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { ChevronDownIcon, CodeIcon, CopyIcon } from "@primer/octicons-react";
import { useRef, useState } from "react";
import { browserExamples } from "./python-browser-examples";
import pythonExample from "./python-example.py?raw";
import lanceExample from "./python-lancedb.py?raw";
import pythonSource from "./python-source.py?raw";
import type { ProjectFile } from "./python-project";
import { PythonCode } from "./python-syntax";

const libraries = [
  {
    name: "Hugging Face Datasets",
    package: "",
    example: "",
    browser: "datasets",
  },
  {
    name: "Dataset Viewer API",
    package: "",
    example: "",
  },
  {
    name: "pandas",
    package: "pandas",
    example: 'frame = data.with_format("pandas")[:1000]',
    browser: "pandas",
  },
  {
    name: "Polars",
    package: "polars",
    example: 'frame = data.with_format("polars")[:1000]',
    browser: "polars",
  },
  {
    name: "PyArrow",
    package: "pyarrow",
    example: 'table = data.with_format("arrow")[:1000]',
    browser: "pyarrow",
  },
  { name: "LanceDB", package: "lancedb==0.38.0", example: "" },
  {
    name: "NumPy",
    package: "numpy",
    example: 'arrays = data.with_format("numpy")[:1000]',
    browser: "numpy",
  },
  {
    name: "PyTorch",
    package: "torch",
    example: 'torch_data = data.with_format("torch")',
  },
  {
    name: "TensorFlow",
    package: "tensorflow",
    example: "batches = data.to_tf_dataset(batch_size=32)",
  },
  {
    name: "JAX",
    package: "jax",
    example: 'arrays = data.with_format("jax")[:1000]',
  },
  {
    name: "Spark",
    package: "pyspark>=4",
    example: [
      "from pyspark.sql import SparkSession",
      "",
      "spark = SparkSession.builder.getOrCreate()",
      'frame = spark.createDataFrame(data.with_format("arrow")[:1000])',
    ].join("\n"),
  },
] as const;

type Library = (typeof libraries)[number];
type Selection = {
  repo: Pick<Repository, "id" | "owner" | "name" | "visibility">;
  rev: string;
  hub?: string;
  config: string;
  split: string;
};

type SourcePage = {
  commit: string;
  files: string[];
  next: { page: number; offset: number } | null;
};

const MAX_INLINE_URL_CHARS = 4096;

function snippet(
  { repo, rev, config, split }: Selection,
  library: Library,
  source: URL,
  page: SourcePage,
) {
  const lance = library.name === "LanceDB";
  const packages = [
    lance ? "pyarrow>=16" : "datasets>=4.8,<6",
    "fsspec[http]",
    "requests>=2.32",
  ];
  if (library.package) packages.push(library.package);
  const setup = [
    "import subprocess",
    "import sys",
    "",
    "subprocess.run([",
    '    sys.executable, "-m", "pip", "install",',
    ...packages.map((name) => `    ${JSON.stringify(name)},`),
    "], check=True)",
  ];
  const privateRepo = repo.visibility === "private";
  const credentials = privateRepo
    ? [
        "from base64 import b64encode",
        "from getpass import getpass",
        "",
        'token = getpass("Crab Git read token: ")',
        'secret = b64encode(f"crab:{token}".encode()).decode("ascii")',
        'headers = {"Authorization": f"Basic {secret}"}',
      ]
    : ["headers = {}"];

  // LanceDB records the pinned selection even for a single file. Other clients
  // can inline short inventories without another source request.
  const urls = page.files.map((file) => `${source.href}/content/${file}`);
  const inline =
    !lance &&
    page.next === null &&
    urls.reduce((size, url) => size + url.length, 0) <= MAX_INLINE_URL_CHARS;
  const streaming = library.name === "Hugging Face Datasets";
  const selection = [
    `endpoint = ${JSON.stringify(source.href)}`,
    `params = ${JSON.stringify({ rev, config, split }, null, 4)}`,
    privateRepo ? 'auth = ("crab", token)' : "auth = None",
  ];
  const reader = lance
    ? [
        `repository = ${JSON.stringify({ id: repo.id, owner: repo.owner, name: repo.name })}`,
        lanceExample.trimEnd(),
      ]
    : [
        pythonExample
          .replace(
            "streaming=False",
            streaming ? "streaming=True" : "streaming=False",
          )
          .trimEnd(),
      ];
  return [
    ...setup,
    "",
    ...credentials,
    "",
    inline
      ? `files = ${JSON.stringify(urls, null, 4)}`
      : pythonSource
          .replace("# Dataset selection", () => selection.join("\n"))
          .trimEnd(),
    "",
    ...reader,
    ...(streaming ? ["", "for row in data.take(5):", "    print(row)"] : []),
    ...(library.example ? ["", library.example] : []),
  ].join("\n");
}

function viewerExample({ repo, rev, config, split }: Selection, hub: string) {
  const url = new URL(hub.replace(/\/$/, "") + "/first-rows");
  url.search = new URLSearchParams({
    dataset: repo.owner + "/" + repo.name,
    config,
    split,
    revision: rev,
  }).toString();
  return [
    "import json",
    ...(repo.visibility === "private" ? ["import os"] : []),
    "from urllib.request import Request, urlopen",
    "",
    "request = Request(" + JSON.stringify(url.href) + ")",
    ...(repo.visibility === "private"
      ? [
          'request.add_header("Authorization", "Bearer " + os.environ["HF_TOKEN"])',
        ]
      : []),
    "with urlopen(request, timeout=30) as response:",
    '    print("Commit", response.headers["X-Crab-Commit"])',
    "    preview = json.load(response)",
    'for item in preview["rows"]:',
    '    print(item["row"])',
  ].join("\n");
}

export function UseDatasetWith({
  readme,
  sharded,
  onOpenExample,
  ...selection
}: Selection & {
  readme: boolean;
  sharded?: boolean;
  onOpenExample: (file: ProjectFile) => void;
}) {
  const [library, setLibrary] = useState<Library | null>(null);
  const [copyStatus, setCopyStatus] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const browserExample =
    library && "browser" in library ? browserExamples[library.browser] : null;
  const openingExample = useRef(false);
  const { repo, rev, config, split, hub } = selection;
  const viewer = library?.name === "Dataset Viewer API";
  const hubClient =
    (viewer || (readme && library?.name === "Hugging Face Datasets")) && hub;
  const source = new URL(endpoint(repo, "datasets"), window.location.origin);
  source.search = "";
  const privateRepo = repo.visibility === "private";
  const destination = hubClient ? new URL(hubClient) : source;
  const insecure =
    privateRepo &&
    destination.protocol !== "https:" &&
    !["localhost", "127.0.0.1", "[::1]"].includes(destination.hostname);
  const files = useRequest<SourcePage>(
    library && !insecure && !hubClient
      ? endpoint(repo, "datasets/source", { rev, config, split })
      : null,
    repo.id,
  );
  const page = files.data;
  const invalid = page && (page.commit !== rev || !page.files.length);
  let code = "";
  if (!insecure && hubClient && viewer) {
    code = viewerExample(selection, hubClient);
  } else if (!insecure && hubClient) {
    code = [
      "import os",
      `os.environ["HF_ENDPOINT"] = ${JSON.stringify(hub)}`,
      "from datasets import load_dataset",
      "",
      "data = load_dataset(",
      `    ${JSON.stringify(repo.owner + "/" + repo.name)}, name=${JSON.stringify(config)},`,
      `    revision=${JSON.stringify(rev)}, split=${JSON.stringify(split)},`,
      privateRepo
        ? '    token=os.environ["HF_TOKEN"], streaming=True,'
        : "    token=False, streaming=True,",
      ")",
      "for row in data.take(5):",
      "    print(row)",
    ].join("\n");
  } else if (!insecure && library && page && !invalid) {
    code = snippet(selection, library, source, page);
  }
  return (
    <>
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button ref={trigger} variant="outline" size="sm">
            <CodeIcon /> Use with… <ChevronDownIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          className="w-48"
          onCloseAutoFocus={(event) => {
            if (library) event.preventDefault();
          }}
        >
          {libraries
            .filter((item) => hub || item.name !== "Dataset Viewer API")
            .map((item) => (
              <DropdownMenuItem
                key={item.name}
                onSelect={() => {
                  setCopyStatus("");
                  setLibrary(item);
                }}
              >
                {item.name}
              </DropdownMenuItem>
            ))}
        </DropdownMenuContent>
      </DropdownMenu>
      <Dialog
        open={library !== null}
        onOpenChange={(open) => !open && setLibrary(null)}
      >
        <DialogContent
          className="flex max-h-[calc(100dvh-2rem)] flex-col overflow-hidden sm:max-w-2xl"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (!openingExample.current) trigger.current?.focus();
            openingExample.current = false;
          }}
        >
          <DialogHeader>
            <DialogTitle>Use with {library?.name}</DialogTitle>
            <DialogDescription>
              {hubClient ? (
                <>
                  {viewer ? (
                    <>
                      Preview {config} / {split} at commit {rev.slice(0, 10)}{" "}
                      using Python’s standard library. The preview may truncate
                      large values. If preparation is pending, retry after the
                      split is ready.{" "}
                      {sharded &&
                        "Rows use logical field names. Use /rows for paging. Use /is-valid to check search and filter support. Queries must fit the interactive scan limits. "}
                    </>
                  ) : (
                    <>
                      Install <code>datasets</code> and run in a fresh Python
                      process. Streams the selected split at commit{" "}
                      {rev.slice(0, 10)}.{" "}
                    </>
                  )}
                  {privateRepo &&
                    "Set HF_TOKEN to a Crab personal access token with repo scope."}
                </>
              ) : (
                <>
                  Paste and run this block in a local Python virtual environment
                  or an external notebook. It installs dependencies and loads
                  this split.
                  {library?.name === "LanceDB" &&
                    " Allow disk space for a full local copy in a new crab-lancedb directory. All shards must have the same schema."}
                  {privateRepo &&
                    " Enter a read token from Git access when prompted."}
                </>
              )}
            </DialogDescription>
          </DialogHeader>
          {browserExample && (
            <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border p-3">
              <p className="text-xs text-muted-foreground">
                Analyze the split’s sample using browser Python.
                {library?.name === "Hugging Face Datasets" &&
                  " Install datasets in Dependencies before running."}
              </p>
              <Button
                variant="outline"
                size="sm"
                onClick={() => {
                  openingExample.current = true;
                  setLibrary(null);
                  onOpenExample(browserExample);
                }}
              >
                Open in Python workbench
              </Button>
            </div>
          )}
          {insecure && (
            <p role="alert">
              Open this private dataset over HTTPS to copy Python.
            </p>
          )}
          {files.loading && (
            <p role="status">Getting the files for this split…</p>
          )}
          {(files.error || invalid) && (
            <div className="flex flex-wrap items-center gap-2">
              <p role="alert">
                {files.error ?? "Crab returned an invalid file list."}
              </p>
              <Button variant="outline" size="sm" onClick={files.retry}>
                Retry
              </Button>
            </div>
          )}
          {code && (
            <div className="flex min-h-0 flex-col overflow-hidden rounded-md border">
              <div className="flex flex-wrap items-center gap-2 border-b bg-muted/40 px-3 py-2">
                <span className="mr-auto inline-flex items-center gap-1.5 text-xs font-medium">
                  <CodeIcon /> Python
                </span>
                <span role="status" className="text-xs text-muted-foreground">
                  {copyStatus}
                </span>
                <Button
                  size="sm"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(code);
                      setCopyStatus("Copied");
                    } catch {
                      setCopyStatus(
                        "Clipboard unavailable. Select the example to copy it.",
                      );
                    }
                  }}
                >
                  <CopyIcon /> Copy Python
                </Button>
              </div>
              <PythonCode code={code} />
            </div>
          )}
        </DialogContent>
      </Dialog>
    </>
  );
}
