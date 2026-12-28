import { Label } from "@/components/ui/label";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { OverlayContainer } from "@/components/ui/overlay-container";
import {
  Popover,
  PopoverAnchor,
  PopoverContent,
} from "@/components/ui/popover";
import { Spinner } from "@/components/ui/spinner";
import { cn } from "@/lib/utils";
import {
  FileCodeIcon,
  ListUnorderedIcon,
  PackageIcon,
  PencilIcon,
  SearchIcon,
  SyncIcon,
  XIcon,
} from "@primer/octicons-react";
import pyodide from "pyodide/package.json";
import {
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import {
  isPackageSearch,
  loadPackageCatalog,
  lookupPyPIPackage,
  packageSuggestions,
  pypiLookupName,
  pypiPackage,
} from "./python-package-search";
import { dependencyFrom, type Dependency } from "./python-project";
import type { PyPILookupResult } from "./python-worker";

export type DependencyUpdate =
  | { state: "installing" | "updated" | "current" }
  | { state: "failed"; dependencies: Dependency[]; message: string };

function environmentMarker(requirement: string) {
  return requirement.split(";", 2)[1]?.trim();
}

export function PythonDependencies({
  entries,
  versions,
  resolved,
  busy,
  update,
  change,
  error,
  openManifest,
}: {
  entries: Dependency[];
  versions: Record<string, string>;
  resolved: Record<string, string>;
  busy: boolean;
  update?: DependencyUpdate;
  change: (entries: Dependency[]) => void;
  error?: string;
  openManifest: () => void;
}) {
  const [value, setValue] = useState("");
  const [editing, setEditing] = useState<Dependency>();
  const [filter, setFilter] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const submitted = useRef(false);
  const id = useId();
  const candidate = dependencyFrom(value);
  const existing =
    editing && entries.includes(editing)
      ? editing
      : entries.find(
          ({ name, requirement }) =>
            name === candidate?.name &&
            environmentMarker(requirement) === environmentMarker(value),
        );
  const canApply =
    candidate && candidate.requirement !== existing?.requirement && !busy;
  const shown =
    entries.length >= 5 && filter.trim()
      ? entries.filter(({ requirement }) =>
          requirement.toLowerCase().includes(filter.trim().toLowerCase()),
        )
      : entries;

  useEffect(() => {
    if (update?.state === "updated" || update?.state === "current") {
      if (submitted.current) {
        setValue("");
        setEditing(undefined);
      }
      submitted.current = false;
    }
  }, [update]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex min-h-9 shrink-0 items-center justify-between gap-2 border-b px-3">
        <h3 className="text-xs font-semibold">Packages</h3>
        <Button
          variant="ghost"
          size="icon-sm"
          className="pointer-coarse:size-11"
          aria-label="Edit pyproject.toml"
          title="Edit pyproject.toml"
          onClick={openManifest}
        >
          <FileCodeIcon />
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
        {error && (
          <p
            role="alert"
            className="border-b px-3 py-2 text-xs text-destructive"
          >
            {error}
          </p>
        )}
        <form
          className="space-y-1.5 border-b px-3 py-2.5"
          onSubmit={(event) => {
            event.preventDefault();
            if (!candidate || !canApply) return;
            submitted.current = true;
            change(
              existing
                ? entries.map((entry) =>
                    entry === existing ? candidate : entry,
                  )
                : [...entries, candidate],
            );
          }}
        >
          <Label htmlFor={id} className="text-xs font-medium">
            Package requirement
          </Label>
          <PythonPackageInput
            input={input}
            id={id}
            value={value}
            setValue={setValue}
            disabled={busy}
            entries={entries}
            resolved={resolved}
          >
            {candidate?.name === "datasets" && (
              <p className="text-xs text-muted-foreground">
                Enter <code>datasets</code> to install the version compatible
                with Pyodide’s PyArrow.
              </p>
            )}
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                type="submit"
                className="pointer-coarse:min-h-11"
                disabled={!canApply}
              >
                {existing ? "Update package" : "Install package"}
              </Button>
              {editing && (
                <Button
                  size="sm"
                  type="button"
                  variant="ghost"
                  className="pointer-coarse:min-h-11"
                  disabled={busy}
                  onClick={() => {
                    setEditing(undefined);
                    setValue("");
                    input.current?.focus();
                  }}
                >
                  Cancel edit
                </Button>
              )}
            </div>
          </PythonPackageInput>
        </form>
        {update?.state === "installing" && (
          <p
            role="status"
            className="flex items-center gap-1.5 border-b px-3 py-2 text-xs text-muted-foreground"
          >
            <Spinner /> Resolving and installing…
          </p>
        )}
        {update?.state === "failed" && (
          <div className="space-y-1.5 border-b px-3 py-2">
            <p
              role="alert"
              className="max-h-40 overflow-auto text-xs text-destructive [overflow-wrap:anywhere]"
            >
              {update.message}
            </p>
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => change(update.dependencies)}
            >
              Retry update
            </Button>
          </div>
        )}
        {(update?.state === "updated" || update?.state === "current") && (
          <p
            role="status"
            className="border-b px-3 py-2 text-xs text-muted-foreground"
          >
            {update.state === "current"
              ? "Packages are up to date."
              : "Dependencies updated. A fresh Python session is ready."}
          </p>
        )}
        <section aria-label="Project requirements">
          <div className="flex min-h-9 items-center justify-between px-3">
            <h4 className="flex items-center gap-1.5 text-xs font-semibold">
              Project packages{" "}
              <span className="font-normal tabular-nums text-muted-foreground">
                {entries.length}
              </span>
            </h4>
            <Button
              size="icon-sm"
              variant="ghost"
              className="pointer-coarse:size-11"
              aria-label="Update packages"
              title="Update packages"
              disabled={busy || !entries.length}
              onClick={() => {
                submitted.current = false;
                change(entries);
              }}
            >
              <SyncIcon />
            </Button>
          </div>
          {entries.length >= 5 && (
            <div className="px-3 pb-2">
              <Input
                aria-label="Filter project packages"
                placeholder="Filter project packages…"
                value={filter}
                onChange={(event) => setFilter(event.target.value)}
              />
            </div>
          )}
          {!entries.length && (
            <p className="px-3 pb-3 text-xs text-muted-foreground">
              Install a package to add it to pyproject.toml.
            </p>
          )}
          {entries.length > 0 && !shown.length && (
            <p
              role="status"
              className="px-3 pb-3 text-xs text-muted-foreground"
            >
              No matching project packages.
            </p>
          )}
          {shown.length > 0 && (
            <ul aria-label="Project dependencies" className="divide-y">
              {shown.map((entry, index) => (
                <li
                  key={`${entry.requirement}:${index}`}
                  className="flex min-w-0 items-start gap-2 px-3 py-1.5 hover:bg-muted/50"
                >
                  <PackageIcon
                    aria-hidden
                    className="mt-0.5 size-3.5 shrink-0 text-muted-foreground"
                  />
                  <div className="mr-auto min-w-0 self-center text-xs [overflow-wrap:anywhere]">
                    <code title={entry.requirement} className="font-semibold">
                      {entry.requirement}
                    </code>
                    <p className="text-muted-foreground">
                      {versions[entry.name]
                        ? "Installed " + versions[entry.name]
                        : resolved[entry.name]
                          ? "Saved " + resolved[entry.name]
                          : "Saved requirement"}
                    </p>
                  </div>
                  <div className="flex shrink-0">
                    <Button
                      variant="ghost"
                      size="icon-xs"
                      className="pointer-coarse:size-11"
                      disabled={busy}
                      aria-label={`Edit ${entry.requirement}`}
                      title={`Edit ${entry.requirement}`}
                      onClick={() => {
                        setEditing(entry);
                        setValue(entry.requirement);
                        input.current?.focus();
                      }}
                    >
                      <PencilIcon />
                    </Button>
                    <Button
                      variant="ghost"
                      size="icon-xs"
                      className="pointer-coarse:size-11"
                      disabled={busy}
                      aria-label={`Remove ${entry.requirement}`}
                      title={`Remove ${entry.requirement}`}
                      onClick={() => {
                        submitted.current = false;
                        change(entries.filter((item) => item !== entry));
                      }}
                    >
                      <XIcon />
                    </Button>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>
      <p className="min-h-7 shrink-0 border-t px-3 py-1 text-xs text-muted-foreground max-sm:hidden">
        Pyodide {pyodide.version}
      </p>
    </div>
  );
}

function PythonPackageInput({
  input,
  id,
  value,
  setValue,
  disabled,
  entries,
  resolved,
  children,
}: {
  input: RefObject<HTMLInputElement | null>;
  id: string;
  value: string;
  setValue: (value: string) => void;
  disabled: boolean;
  entries: Dependency[];
  resolved: Record<string, string>;
  children: ReactNode;
}) {
  const container = useContext(OverlayContainer);
  const anchor = useRef<HTMLDivElement>(null);
  const [catalog, setCatalog] =
    useState<Awaited<ReturnType<typeof loadPackageCatalog>>>();
  const [catalogFailed, setCatalogFailed] = useState(false);
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(-1);
  const [browse, setBrowse] = useState(false);
  const [lookup, setLookup] = useState<
    ({ state: "checking" } | PyPILookupResult) & { name: string }
  >();
  const packageName = pypiLookupName(value);
  const pypi = lookup?.name === packageName ? lookup : undefined;
  const available =
    pypi?.state === "found"
      ? [...(catalog ?? []), pypiPackage(pypi.name, pypi)]
      : (catalog ?? []);
  const options = packageSuggestions(
    value,
    available,
    entries,
    resolved,
    browse,
  );
  const expanded = !disabled && open && options.length > 0;
  const selected = expanded && active < options.length ? active : -1;
  const listId = `${id}-packages`;
  const optionId = (index: number) => `${listId}-${index}`;
  const showStatus =
    !disabled && open && !expanded && (isPackageSearch(value) || !!pypi);
  const showSuggestions = expanded || showStatus;

  useEffect(() => {
    if (selected >= 0)
      document
        .getElementById(`${listId}-${selected}`)
        ?.scrollIntoView({ block: "nearest" });
  }, [listId, selected]);

  function close() {
    setOpen(false);
    setActive(-1);
    setBrowse(false);
  }

  function openCatalog() {
    setOpen(true);
    if (catalog) return;
    setCatalogFailed(false);
    void loadPackageCatalog().then(setCatalog, () => setCatalogFailed(true));
  }

  function searchPyPI(name: string) {
    input.current?.focus();
    setOpen(true);
    setLookup({ name, state: "checking" });
    void lookupPyPIPackage(name).then((result) => {
      setLookup((current) =>
        current?.name === name ? { name, ...result } : current,
      );
    });
  }

  function select(index: number) {
    setValue(options[index].value);
    close();
  }

  return (
    <Popover open={showSuggestions} onOpenChange={(next) => !next && close()}>
      <PopoverAnchor asChild>
        <div ref={anchor} className="space-y-1.5">
          <div className="relative">
            <SearchIcon
              aria-hidden="true"
              className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground"
            />
            <Input
              ref={input}
              id={id}
              role="combobox"
              aria-autocomplete="list"
              aria-expanded={expanded}
              aria-controls={expanded ? listId : undefined}
              aria-activedescendant={
                selected >= 0 ? optionId(selected) : undefined
              }
              autoComplete="off"
              className="pr-8 pl-7"
              value={value}
              maxLength={160}
              placeholder="Find a package…"
              onFocus={openCatalog}
              onBlur={close}
              onChange={(event) => {
                setValue(event.target.value);
                setActive(-1);
                setOpen(true);
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (event.key === "Escape" && showSuggestions) {
                  event.preventDefault();
                  close();
                } else if (
                  options.length &&
                  (event.key === "ArrowDown" || event.key === "ArrowUp")
                ) {
                  event.preventDefault();
                  setOpen(true);
                  const step = event.key === "ArrowDown" ? 1 : -1;
                  setActive(
                    selected < 0
                      ? step > 0
                        ? 0
                        : options.length - 1
                      : (selected + step + options.length) % options.length,
                  );
                } else if (event.key === "Enter" && selected >= 0) {
                  event.preventDefault();
                  select(selected);
                }
              }}
              disabled={disabled}
              spellCheck={false}
            />
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="absolute inset-y-0 right-1 my-auto"
              aria-label="Browse Pyodide packages"
              aria-pressed={browse}
              title="Browse Pyodide packages"
              disabled={disabled}
              onPointerDown={(event) => event.preventDefault()}
              onClick={() => {
                input.current?.focus();
                setActive(-1);
                setBrowse(!browse);
                openCatalog();
              }}
            >
              <ListUnorderedIcon />
            </Button>
          </div>
          {children}
          {packageName && !options.length && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={disabled || pypi?.state === "checking"}
              onClick={() => searchPyPI(packageName)}
            >
              Check on PyPI
            </Button>
          )}
        </div>
      </PopoverAnchor>
      {showSuggestions && (
        <PopoverContent
          container={container}
          align="start"
          role="presentation"
          collisionPadding={8}
          className="max-h-[min(12rem,var(--radix-popover-content-available-height))] w-(--radix-popover-trigger-width) overflow-auto p-1"
          onOpenAutoFocus={(event) => event.preventDefault()}
          onCloseAutoFocus={(event) => event.preventDefault()}
          onInteractOutside={(event) => {
            if (
              event.target instanceof Node &&
              anchor.current?.contains(event.target)
            )
              event.preventDefault();
          }}
        >
          {expanded ? (
            <ul id={listId} role="listbox" aria-label="Package suggestions">
              {options.map((option, index) => (
                <li
                  key={option.value}
                  id={optionId(index)}
                  role="option"
                  aria-selected={selected === index}
                  className={cn(
                    "cursor-pointer rounded-sm px-2 py-1 text-xs hover:bg-accent hover:text-accent-foreground",
                    selected === index && "bg-accent text-accent-foreground",
                  )}
                  onPointerDown={(event) => event.preventDefault()}
                  onClick={() => select(index)}
                >
                  <span className="block font-medium [overflow-wrap:anywhere]">
                    {option.name}
                  </span>
                  <span className="block text-xs opacity-75">
                    {option.detail}
                  </span>
                </li>
              ))}
            </ul>
          ) : (
            <p role="status" className="p-1 text-xs">
              {pypi?.state === "checking"
                ? "Checking the exact package name on PyPI…"
                : pypi?.state === "missing"
                  ? "PyPI did not return a project with this name."
                  : pypi?.state === "unavailable"
                    ? "PyPI lookup is unavailable. Try again or install by exact name."
                    : catalog
                      ? "No catalog matches. Enter the exact package name to install it."
                      : catalogFailed
                        ? "Catalog unavailable. You can still install by exact name."
                        : "Loading the Pyodide catalog…"}
            </p>
          )}
        </PopoverContent>
      )}
    </Popover>
  );
}
