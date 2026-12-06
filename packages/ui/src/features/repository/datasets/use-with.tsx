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
import { endpoint, type Repository } from "@/lib/api";
import { ChevronDownIcon, CodeIcon, CopyIcon } from "@primer/octicons-react";
import { useRef, useState } from "react";
import pythonExample from "./python-example.py?raw";

const libraries = [
  { name: "Hugging Face Datasets", package: "", example: "" },
  {
    name: "pandas",
    package: "pandas",
    example: 'frame = data.with_format("pandas")[:1000]',
  },
  {
    name: "Polars",
    package: "polars",
    example: 'frame = data.with_format("polars")[:1000]',
  },
  {
    name: "PyArrow",
    package: "pyarrow",
    example: 'table = data.with_format("arrow")[:1000]',
  },
  {
    name: "NumPy",
    package: "numpy",
    example: 'arrays = data.with_format("numpy")[:1000]',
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
    package: '"pyspark>=4"',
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
  repo: Pick<Repository, "owner" | "name" | "visibility">;
  rev: string;
  config: string;
  split: string;
  needsConversion: boolean;
};

function snippet({ repo, rev, config, split }: Selection, library: Library) {
  const source = new URL(endpoint(repo, "datasets"), window.location.origin);
  source.search = "";
  const selection = [
    `endpoint = ${JSON.stringify(source.href)}`,
    `params = ${JSON.stringify({ rev, config, split }, null, 4)}`,
  ];
  if (repo.visibility === "private") {
    selection.unshift(
      "from base64 import b64encode",
      "from getpass import getpass",
      "",
    );
    selection.push(
      "",
      "origin = urlsplit(endpoint)",
      'if origin.scheme != "https" and origin.hostname not in {"localhost", "127.0.0.1", "::1"}:',
      '    raise ValueError("Use HTTPS for a private Crab dataset.")',
      'token = getpass("Crab Git read token: ")',
      'auth = ("crab", token)',
      'secret = b64encode(f"crab:{token}".encode()).decode("ascii")',
      'headers = {"Authorization": f"Basic {secret}"}',
    );
  } else {
    selection.push("auth = None", "headers = {}");
  }
  const code = pythonExample
    .replace("# Dataset selection", () => selection.join("\n"))
    .trimEnd();
  return library.example ? `${code}\n\n${library.example}` : code;
}

export function UseDatasetWith(selection: Selection) {
  const [library, setLibrary] = useState<Library | null>(null);
  const [copyStatus, setCopyStatus] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const code = library ? snippet(selection, library) : "";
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
          {libraries.map((item) => (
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
          className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-xl"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            trigger.current?.focus();
          }}
        >
          <DialogHeader>
            <DialogTitle>Use with {library?.name}</DialogTitle>
            <DialogDescription>
              Install the dependencies, then run the Python example.
              {selection.repo.visibility === "private" &&
                " Create a read token under Git access for this private dataset."}
              {selection.needsConversion &&
                " This split needs a prepared Parquet conversion. Check its status in Rows."}
            </DialogDescription>
          </DialogHeader>
          <pre className="overflow-x-auto rounded-md border bg-muted/40 p-3 text-xs">
            <code>
              {[
                'python -m pip install "datasets>=4.8,<6" "fsspec[http]" "requests>=2.32"',
                library?.package,
              ]
                .filter(Boolean)
                .join(" ")}
            </code>
          </pre>
          <div className="flex flex-wrap items-center justify-end gap-2">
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
          <pre
            aria-label="Python example"
            className="overflow-x-auto rounded-md border bg-muted/40 p-3 text-xs leading-relaxed"
          >
            <code>{code}</code>
          </pre>
        </DialogContent>
      </Dialog>
    </>
  );
}
