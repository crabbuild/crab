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
  ExternalLinkIcon,
  FolderGit2Icon,
  LifeBuoyIcon,
  PackageIcon,
  TerminalIcon,
} from "lucide-react";
import { useRef, useState, type ReactNode } from "react";
import { browserExamples } from "./python-browser-examples";
import { examples, loadExample, type OpenExample } from "./python-examples";
import { PythonCode } from "./python-syntax";

const menuWidth = "w-80 max-w-[calc(100vw-1rem)]";

export function PythonExamples({ onSelect }: { onSelect: OpenExample }) {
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
            {items.map((example) => (
              <DropdownMenuItem
                key={example[0]}
                className="pointer-coarse:min-h-11"
                onSelect={() => loadExample(example, onSelect)}
              >
                {example[1]}
              </DropdownMenuItem>
            ))}
          </DropdownMenuGroup>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

type Guide = {
  id: string;
  title: string;
  icon: typeof CodeIcon;
  description: string;
  example?: string;
  content: ReactNode;
};

const documents: Guide[] = [
  {
    id: "start",
    title: "Workbench basics",
    icon: TerminalIcon,
    description: "From a dataset split to your first result.",
    example: "preview",
    content: (
      <>
        <ol>
          <li>
            Choose a dataset configuration and split. Open{" "}
            <strong>Python workbench</strong>.
          </li>
          <li>
            Open a recipe from <strong>Examples</strong>. It gets its own file
            under <code>examples/</code>, and selecting it again reopens your
            existing draft.
          </li>
          <li>
            Select <strong>Run Python</strong> or press{" "}
            <kbd>Ctrl/⌘ + Enter</kbd>. The active file runs and the result
            appears in <strong>Output</strong>.
          </li>
        </ol>
        <h3>Work with the selected sample</h3>
        <p>
          The workbench provides the first 100 rows or fewer from the selected
          split and commit. If the sample needs preparation, open the
          preparation controls. You can keep editing files while Crab builds the
          sample.
        </p>
        <h3>Control the workspace</h3>
        <p>
          Drag a divider to resize a pane, dock the output to the right on a
          wide screen, or select <strong>Full screen</strong>. On a phone, open{" "}
          <strong>Workbench tools</strong> for Files, Examples, and Documents.
        </p>
        <p>
          Open <strong>Dataset controls</strong> to change the configuration,
          split, or Git revision. Select <strong>Rows</strong> to return to the
          active split in Data Studio.
        </p>
      </>
    ),
  },
  {
    id: "output",
    title: "Data and output APIs",
    icon: DatabaseIcon,
    description: "Read the pinned rows and display results from Python.",
    example: "vega_categories",
    content: (
      <>
        <h3>Read rows</h3>
        <p>
          <code>rows</code> is a list of dictionaries. Each dictionary
          represents a dataset row. Use <code>row.get(column)</code> for a field
          that could be missing. A missing or null field can be counted with{" "}
          <code>is None</code>.
        </p>
        <PythonCode
          code={`print(f"{len(rows)} rows in the sample")
display(rows[:5])
display({"text/markdown": "## Analysis complete"}, raw=True)`}
        />
        <h3>Choose how to show a result</h3>
        <dl>
          <div>
            <dt>
              <code>print(value)</code>
            </dt>
            <dd>Writes text to the console in Output.</dd>
          </div>
          <div>
            <dt>
              <code>display(value)</code>
            </dt>
            <dd>
              Shows tables from lists of dictionaries or pandas DataFrames and
              renders Matplotlib figures.
            </dd>
          </div>
          <div>
            <dt>
              <code>display(bundle, raw=True)</code>
            </dt>
            <dd>
              Accepts a MIME bundle, such as Markdown or a Vega-Lite chart. Use
              inline chart data from the sample.
            </dd>
          </div>
          <div>
            <dt>Final expression</dt>
            <dd>
              Displays the returned value automatically. Use separate calls to
              show several results.
            </dd>
          </div>
        </dl>
        <p>
          The table preview shows up to 25 rows and 20 columns. Slice large
          results or summarize them before displaying.
        </p>
      </>
    ),
  },
  {
    id: "packages",
    title: "Packages and Pyodide",
    icon: PackageIcon,
    description: "Install, pin, and update project dependencies.",
    example: "hugging_face",
    content: (
      <>
        <h3>Choose a package</h3>
        <ol>
          <li>
            Open <strong>Files → Dependencies</strong> in the project pane.
            Browse the Pyodide catalog or search by distribution or import name.
          </li>
          <li>
            Enter a requirement such as <code>pandas&gt;=3</code>. Type{" "}
            <code>pandas==</code> to complete a bundled version. For an exact
            name outside the catalog, use <strong>Check on PyPI</strong>.
          </li>
          <li>
            Select <strong>Install package</strong>. A successful install saves
            the requirement under <code>[project].dependencies</code> in{" "}
            <code>pyproject.toml</code>.
          </li>
        </ol>
        <h3>Use packages from your project</h3>
        <p>
          Imports in the active file can load bundled packages such as NumPy and
          pandas on demand. Declare packages used by helper modules in{" "}
          <code>pyproject.toml</code> so they are ready before import. Edit the
          TOML directly to preserve its comments and formatting.
        </p>
        <p>
          A PyPI package needs a compatible wheel and compatible dependencies.
          Install <code>datasets</code> through Dependencies to resolve the
          release that works with the bundled PyArrow, then build a Hugging Face
          dataset from the sample.
        </p>
        <PythonCode code={browserExamples.datasets.source} />
        <h3>Change the environment</h3>
        <p>
          Use <strong>Update packages</strong> to resolve saved requirements
          again. A failed update keeps the current session. An update that
          changes the installed environment starts a fresh session. Use{" "}
          <strong>Edit pyproject.toml</strong> to open the manifest beside the
          package list.
        </p>
      </>
    ),
  },
  {
    id: "projects",
    title: "Projects and Git commits",
    icon: FolderGit2Icon,
    description: "Share reusable Python files with your dataset repository.",
    example: "project_report",
    content: (
      <>
        <h3>Organize modules</h3>
        <p>
          Crab reads Python files and <code>pyproject.toml</code> under{" "}
          <code>workbench/python/</code> at the selected Git revision. Both the
          project root and its <code>src/</code> directory are on the Python
          import path.
        </p>
        <pre className="overflow-auto rounded-md border bg-muted/40 p-3 text-xs">
          <code>{`workbench/python/
  pyproject.toml
  examples/project_report.py
  src/workbench_recipes/
    __init__.py
    profile.py`}</code>
        </pre>
        <p>
          Open the example below to create the entry file and its supporting
          modules. Run <code>examples/project_report.py</code> and inspect{" "}
          <code>src/workbench_recipes/profile.py</code> in Files. The Explorer
          marks added and modified files. Use <strong>File actions</strong> to
          reveal the active file after collapsing its folder or to copy its
          repository path.
        </p>
        <h3>Commit a project</h3>
        <ol>
          <li>
            Open a branch where you have write access and select{" "}
            <strong>Commit project…</strong>.
          </li>
          <li>
            Review added, changed, and deleted paths. Enter a message and choose
            the branch that should receive the commit.
          </li>
          <li>
            Commit directly where permitted, or create a branch and continue to
            the pull request editor.
          </li>
        </ol>
        <p>
          Drafts stay in the current browser tab and are scoped to the selected
          revision and split. A committed project is available across splits at
          that revision.
        </p>
      </>
    ),
  },
  {
    id: "editor",
    title: "Editor and shortcuts",
    icon: CommandIcon,
    description: "Navigate code and edit across files.",
    content: (
      <>
        <h3>Common shortcuts</h3>
        <dl>
          <div>
            <dt>Run the active Python file</dt>
            <dd>
              <kbd>Ctrl/⌘ + Enter</kbd>
            </dd>
          </div>
          <div>
            <dt>Find and replace</dt>
            <dd>
              <kbd>Ctrl/⌘ + F</kbd>
            </dd>
          </div>
          <div>
            <dt>Toggle comments</dt>
            <dd>
              <kbd>Ctrl/⌘ + /</kbd>
            </dd>
          </div>
          <div>
            <dt>Move between focused file tabs</dt>
            <dd>
              <kbd>Left / Right arrow</kbd>
            </dd>
          </div>
        </dl>
        <h3>Inspect and refactor</h3>
        <p>
          Open <strong>Python code actions</strong> for line navigation,
          completion, definitions, references, renaming, signature help, and
          diagnostics. Hover over a symbol for details or over an underline to
          read a diagnostic.
        </p>
        <p>
          Closing a tab keeps its file. Use <strong>File actions</strong> in the
          project tree to rename or delete the file itself.
        </p>
      </>
    ),
  },
  {
    id: "full",
    title: "Load the full split",
    icon: ExternalLinkIcon,
    description: "Move from browser exploration to a notebook or terminal.",
    content: (
      <>
        <h3>Copy a loader for your library</h3>
        <ol>
          <li>
            Choose your configuration and split, then open{" "}
            <strong>Use with…</strong> in Data Studio.
          </li>
          <li>
            Select a library and choose <strong>Copy Python</strong>. Paste the
            full block into a local virtual environment or an external notebook.
          </li>
          <li>
            For a signed-in server, create a repository read token in{" "}
            <strong>Git access</strong> when the snippet requires one. Enter it
            at the prompt and keep it out of project files.
          </li>
        </ol>
        <h3>Read large splits in batches</h3>
        <p>
          Crab’s <code>/datasets/source</code> endpoint lists Parquet files for
          a configuration, split, and commit. The generated loader can collect
          shard URLs from the endpoint. To start processing without
          materializing the entire split, keep its file discovery and
          authentication and pass <code>streaming=True</code> to{" "}
          <code>load_dataset()</code>, then iterate with{" "}
          <code>data.iter(batch_size=…)</code>.
        </p>
      </>
    ),
  },
  {
    id: "troubleshoot",
    title: "Troubleshooting",
    icon: LifeBuoyIcon,
    description:
      "Recover from missing packages, stalled runs, and commit conflicts.",
    content: (
      <>
        <h3>Import fails</h3>
        <p>
          Check the distribution name in Dependencies and the import name in
          your code. For source files under <code>src/</code>, import the
          package by name, such as{" "}
          <code>from workbench_recipes.profile import describe_rows</code>. If
          micropip cannot find a compatible wheel, check the Pyodide catalog or
          run the workload in external Python.
        </p>
        <h3>Run gets stuck or shows old variables</h3>
        <p>
          Select <strong>Stop</strong> to interrupt a run.{" "}
          <strong>Reset session</strong> clears Python variables and preserves
          project files. Run your entry file again to initialize the new
          session.
        </p>
        <h3>Branch moved before your commit</h3>
        <p>
          Open the latest branch revision and compare the changes before trying
          again. The workbench keeps the old draft at its original revision in
          the current browser tab.
        </p>
      </>
    ),
  },
];

export function PythonDocuments({ onSelect }: { onSelect: OpenExample }) {
  const [document, setDocument] = useState<Guide | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const article = useRef<HTMLElement>(null);
  const example = examples
    .flatMap(({ items }) => items)
    .find(([name]) => name === document?.example);

  function select(guide: Guide) {
    setDocument(guide);
    article.current?.scrollTo({ top: 0 });
  }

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
              key={item.id}
              className="pointer-coarse:min-h-11"
              onSelect={() => select(item)}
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
          className="flex h-[min(42rem,calc(100dvh-2rem))] flex-col gap-0 overflow-hidden p-0 sm:max-w-3xl"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            title.current?.focus({ preventScroll: true });
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            trigger.current?.focus();
          }}
        >
          <DialogHeader className="shrink-0 gap-1 border-b px-5 py-4 pr-12 sm:px-6 sm:pr-12">
            <DialogTitle ref={title} tabIndex={-1} className="outline-none">
              {document?.title}
            </DialogTitle>
            <DialogDescription>{document?.description}</DialogDescription>
          </DialogHeader>
          <label className="flex shrink-0 items-center gap-2 border-b px-4 py-2 text-sm sm:hidden">
            Topic
            <select
              value={document?.id ?? ""}
              className="min-h-11 min-w-0 flex-1 rounded-md border bg-background px-2"
              onChange={(event) => {
                const guide = documents.find(
                  ({ id }) => id === event.target.value,
                );
                if (guide) select(guide);
              }}
            >
              {documents.map(({ id, title }) => (
                <option key={id} value={id}>
                  {title}
                </option>
              ))}
            </select>
          </label>
          <div className="flex min-h-0 flex-1">
            <nav
              aria-label="Python guide topics"
              className="hidden w-52 shrink-0 overflow-auto border-r bg-muted/30 p-2 sm:block"
            >
              {documents.map((item) => (
                <Button
                  key={item.id}
                  type="button"
                  variant={item === document ? "secondary" : "ghost"}
                  size="sm"
                  aria-current={item === document ? "page" : undefined}
                  className="w-full justify-start"
                  onClick={() => select(item)}
                >
                  <item.icon aria-hidden /> {item.title}
                </Button>
              ))}
            </nav>
            <article
              ref={article}
              aria-label="Guide content"
              tabIndex={0}
              className="min-h-0 min-w-0 flex-1 space-y-3 overflow-auto overscroll-contain px-5 py-4 text-sm leading-relaxed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring sm:px-6 [&_code]:font-mono [&_code]:text-xs [&_dd]:text-muted-foreground [&_dl>div]:border-b [&_dl>div]:py-2 [&_dt]:font-medium [&_h3]:mt-5 [&_h3]:text-sm [&_h3]:font-semibold [&_h3:first-child]:mt-0 [&_ol]:list-decimal [&_ol]:space-y-2 [&_ol]:pl-5"
            >
              {document?.content}
            </article>
          </div>
          {example && (
            <div className="flex shrink-0 items-center justify-between gap-2 border-t px-5 py-3 sm:px-6">
              <span className="min-w-0 text-sm text-muted-foreground">
                {example[1]}
              </span>
              <Button
                size="sm"
                className="shrink-0 pointer-coarse:min-h-11"
                onClick={() => {
                  loadExample(example, onSelect);
                  setDocument(null);
                }}
              >
                <CodeIcon /> Open example
              </Button>
            </div>
          )}
        </DialogContent>
      </Dialog>
    </>
  );
}
