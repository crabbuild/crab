import { UNBORN_HEAD } from "./draft";
import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Alert, AlertTitle, AlertDescription } from "@/components/ui/alert";
import {
  CommitDialog,
  CommitPanel,
  proposedBranch,
  useCommitTarget,
} from "./commit";
import { CodeEditor, focusFileEditor } from "./code-editor";
import { DialogTrigger } from "@/components/ui/dialog";
import { Badge } from "@/components/ui/badge";
import { Link } from "@/components/navigation/link";
import { RepositoryMarkdown } from "./markdown";
import { enableCodeKeyboardScroll, type CodeThemes } from "@/lib/code-theme";
import { File } from "@pierre/diffs/react";
import { repoHref } from "@/lib/repository-route";
import { useState, type MouseEventHandler } from "react";
import { useFileCommands } from "./commands";
import { useFileDraft } from "./use-file-draft";

import {
  FileAddedIcon,
  PencilIcon,
  SidebarExpandIcon,
  TrashIcon,
  UploadIcon,
  XIcon,
} from "@primer/octicons-react";
import {
  displayHex,
  encodePath,
  endpoint,
  navigate,
  parentHex,
  useRequest,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { Result } from "@/components/request/result";

import { formatBytes } from "@/lib/format";
import { UploadPicker } from "./upload-picker";
import {
  droppedFiles,
  selectUploads,
  lfsPaths,
  type SelectedFile,
} from "./upload";

type BaseProps = {
  repo: Repository;
  branch: string;
  expectedHead: string;
};

type TextEditorProps = BaseProps & {
  theme: "light" | "dark";
  codeThemes: CodeThemes;
};

type ResponseBody = {
  branch?: string;
  commit?: string;
  path_hex?: string;
  paths_hex?: string[];
  error?: { message?: string };
};

function commitDestination(
  repo: Repository,
  sourceBranch: string,
  result: ResponseBody,
  message: string,
  direct: Record<string, string | undefined>,
) {
  if (result.branch && result.branch !== sourceBranch) {
    return repoHref(repo, {
      view: "pulls",
      pull: "new",
      base: sourceBranch,
      head: result.branch,
      title: message.trim(),
    });
  }
  return repoHref(repo, direct);
}

function joinPath(directoryHex: string, name: string) {
  const nameHex = encodePath(name);
  return directoryHex ? `${directoryHex}2f${nameHex}` : nameHex;
}

export function CreateFile({
  repo,
  branch,
  expectedHead,
  directoryHex,
  theme,
  codeThemes,
  onOpenTree,
}: TextEditorProps & {
  directoryHex: string;
  onOpenTree?: MouseEventHandler<HTMLButtonElement>;
}) {
  const [commitOpen, setCommitOpen] = useState(false);
  const draft = useFileDraft(
    repo,
    { kind: "create", branch, head: expectedHead, path_hex: directoryHex },
    expectedHead === UNBORN_HEAD ? "# " + repo.name + "\n" : "",
  );
  const { name, content, message } = draft.data;
  const { setName, setContent, setMessage, target } = draft;
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const commands = useFileCommands();
  const capture = useRequestLifetime({
    scope: `${repo.id}:${branch}`,
    route: true,
    reset: () => {
      setSaving(false);
      setError(undefined);
    },
  });
  const directory = displayHex(directoryHex);

  async function submit(event: React.FormEvent) {
    const lifetime = capture();
    event.preventDefault();
    const pathHex = joinPath(directoryHex, name.trim());
    setSaving(true);
    setError(undefined);
    try {
      const checkpoint = draft.checkpoint();
      if (!checkpoint) {
        setSaving(false);
        return;
      }
      const result = await commands.text(
        repo,
        "POST",
        {
          branch,
          expected_head: expectedHead,
          new_branch: proposedBranch(target),
          path_hex: pathHex,
          content,
          message: message.trim(),
        },
        lifetime.current,
        checkpoint,
      );
      if (!result) {
        if (lifetime.current()) setSaving(false);
        return;
      }
      lifetime.check();
      window.location.assign(
        commitDestination(repo, branch, result, message, {
          rev: branch,
          path: result.path_hex,
          kind: "Blob",
        }),
      );
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "The file could not be committed",
      );
      setSaving(false);
    }
  }

  function openCommit(open: boolean) {
    if (open && !name.trim()) return;
    if (open && !message.trim())
      setMessage(`Create ${name.trim().split("/").at(-1)}`);
    setCommitOpen(open);
  }

  return (
    <CommitDialog
      open={commitOpen}
      onOpenChange={openCommit}
      onSubmit={submit}
      filename={name.trim()}
      message={message}
      setMessage={setMessage}
      initial={expectedHead === UNBORN_HEAD}
      placeholder="Create a new file"
      saving={saving}
      locked={commands.locked}
      error={error ?? draft.error ?? commands.error}
      branch={branch}
      target={target}
    >
      <form
        className="inline-create-file"
        onSubmit={(event) => {
          event.preventDefault();
          openCommit(true);
        }}
      >
        <h2 className="sr-only">Create new file</h2>
        <DraftStorage draft={draft} />
        <div className="inline-file-header">
          <div className="inline-file-name">
            {onOpenTree && (
              <Button
                variant="outline"
                size="icon"
                onClick={onOpenTree}
                aria-label="Open file tree"
                aria-expanded={false}
              >
                <SidebarExpandIcon data-icon="inline-start" />
              </Button>
            )}
            <Link href={repoHref(repo, { rev: branch })}>{repo.name}</Link>
            <span aria-hidden="true">/</span>
            {directory && (
              <>
                <Link
                  href={repoHref(repo, {
                    rev: branch,
                    path: directoryHex,
                    kind: "Tree",
                  })}
                >
                  {directory}
                </Link>
                <span aria-hidden="true">/</span>
              </>
            )}
            <Input
              aria-label="File name"
              placeholder="Name your file…"
              value={name}
              required
              ref={focusFileEditor}
              onChange={(event) => setName(event.target.value)}
            />
            <span className="inline-file-branch">
              in{" "}
              <Badge variant="secondary">
                {branch.slice("refs/heads/".length)}
              </Badge>
            </span>
          </div>
          <div className="inline-file-actions">
            <Button
              variant="outline"
              onClick={() =>
                navigate(
                  repoHref(repo, {
                    rev: branch,
                    path: directoryHex || undefined,
                    kind: directoryHex ? "Tree" : undefined,
                  }),
                )
              }
            >
              Cancel changes
            </Button>
            <DialogTrigger asChild>
              <Button disabled={!name.trim() || saving}>Commit changes…</Button>
            </DialogTrigger>
          </div>
        </div>
        <CodeEditor
          label="File content"
          filename={name}
          codeTheme={codeThemes[theme]}
          content={content}
          setContent={setContent}
          preview={
            <DraftPreview
              repo={repo}
              branch={branch}
              expectedHead={expectedHead}
              theme={theme}
              codeThemes={codeThemes}
              pathHex={joinPath(directoryHex, name)}
              content={content}
            />
          }
        />
      </form>
    </CommitDialog>
  );
}

export function UploadFiles({
  repo,
  branch,
  expectedHead,
  directoryHex,
}: BaseProps & { directoryHex: string }) {
  const [files, setFiles] = useState<SelectedFile[]>([]);
  const [reading, setReading] = useState(false);
  const large = lfsPaths(files);
  const [message, setMessage] = useState("");
  const [saving, setSaving] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [error, setError] = useState<string>();
  const commands = useFileCommands();
  const target = useCommitTarget(
    repo,
    expectedHead === UNBORN_HEAD ? null : branch,
  );
  const capture = useRequestLifetime({
    scope: `${repo.id}:${branch}`,
    route: true,
    reset: () => {
      setSaving(false);
      setReading(false);
      setError(undefined);
    },
  });

  const disabled = saving || commands.locked || reading;
  function selectFiles(selected: SelectedFile[]) {
    try {
      if (!selected.length)
        throw new Error(
          "No files to add. Git metadata and empty folders are skipped.",
        );
      const next = selectUploads(files, selected, directoryHex);
      setError(undefined);
      setFiles(next);
    } catch (error) {
      setError(error instanceof Error ? error.message : "Cannot add files.");
    }
  }

  async function drop(event: React.DragEvent) {
    event.preventDefault();
    setDragging(false);
    if (disabled) return;
    const lifetime = capture();
    setReading(true);
    try {
      const selected = await droppedFiles(event.dataTransfer);
      if (lifetime.current()) selectFiles(selected);
    } catch (error) {
      if (lifetime.current())
        setError(
          error instanceof Error
            ? error.message
            : "Cannot read the selected folder.",
        );
    } finally {
      if (lifetime.current()) setReading(false);
    }
  }

  async function submit(event: React.FormEvent) {
    const lifetime = capture();
    event.preventDefault();
    if (disabled) return;
    if (!files.length) {
      setError("Choose at least one file");
      return;
    }
    setSaving(true);
    setError(undefined);
    try {
      const result = await commands.upload(
        repo,
        {
          branch,
          expected_head: expectedHead,
          new_branch: proposedBranch(target),
          message: message.trim(),
        },
        files.map(({ file, name }) => ({
          file,
          name,
          path_hex: joinPath(directoryHex, name),
        })),
        lifetime.current,
      );
      if (!result) {
        if (lifetime.current()) setSaving(false);
        return;
      }
      lifetime.check();
      window.location.assign(
        commitDestination(repo, branch, result, message, {
          rev: branch,
          path: directoryHex || undefined,
          kind: directoryHex ? "Tree" : undefined,
        }),
      );
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "The files could not be committed",
      );
      setSaving(false);
    }
  }

  return (
    <form className="create-file upload-files" onSubmit={submit}>
      <EditorHeading
        icon={<UploadIcon size={24} />}
        title="Upload files"
        branch={branch}
      />
      <div
        className={`upload-dropzone${dragging ? " dragging" : ""}`}
        onDragEnter={() => !disabled && setDragging(true)}
        onDragOver={(event) => event.preventDefault()}
        onDragLeave={() => setDragging(false)}
        onDrop={drop}
      >
        <UploadIcon size={32} />
        <strong>Drag files or folders here</strong>
        <div className="wrap-anywhere max-w-full">
          Add to {repo.name}/{directoryHex && `${displayHex(directoryHex)}/`}
        </div>
        <UploadPicker disabled={disabled} select={selectFiles} />
        <small>
          Up to 1,000 files per commit. Git LFS handles files over 900 KiB and
          batches over 4 MiB.
          <br />
          Review hidden files before committing. Git metadata and empty folders
          are skipped.
        </small>
      </div>
      {saving && commands.progress && (
        <p role="status" className="mt-3 text-sm wrap-anywhere">
          {commands.progress}
        </p>
      )}
      {reading && <p role="status">Reading folder…</p>}
      {files.length > 0 && (
        <>
          <p className="mt-3 text-sm">
            {files.length} {files.length === 1 ? "file" : "files"} selected
          </p>
          {large.size > 0 && (
            <p className="mt-3 text-sm text-muted-foreground" role="status">
              Git LFS will store {large.size}{" "}
              {large.size === 1 ? "file" : "files"} and add tracking rules to
              .gitattributes in each affected folder.
            </p>
          )}
          <ul className="upload-file-list" aria-label="Files to upload">
            {files.map(({ name, file }) => (
              <li key={name}>
                <FileAddedIcon />
                <span dir="auto">{name}</span>
                <small>
                  {large.has(name) && (
                    <Badge variant="secondary">Git LFS</Badge>
                  )}{" "}
                  {formatBytes(file.size)}
                </small>
                <Button
                  aria-label={`Remove ${name}`}
                  size="icon-sm"
                  variant="ghost"
                  disabled={disabled}
                  onClick={() => {
                    setError(undefined);
                    setFiles((current) =>
                      current.filter((candidate) => candidate.name !== name),
                    );
                  }}
                >
                  <XIcon data-icon="inline-start" />
                </Button>
              </li>
            ))}
          </ul>
        </>
      )}
      <CommitPanel
        message={message}
        setMessage={setMessage}
        initial={expectedHead === UNBORN_HEAD}
        placeholder="Upload files"
        saving={saving || reading}
        locked={commands.locked}
        error={error ?? commands.error}
        branch={branch}
        target={target}
        cancel={() =>
          navigate(
            repoHref(repo, {
              rev: branch,
              path: directoryHex || undefined,
              kind: directoryHex ? "Tree" : undefined,
            }),
          )
        }
      />
    </form>
  );
}

export function EditFile({
  repo,
  branch,
  expectedHead,
  pathHex,
  theme,
  codeThemes,
}: TextEditorProps & { pathHex: string }) {
  const state = useRequest<FilePreview>(
    endpoint(repo, "file-preview", { rev: expectedHead, path_hex: pathHex }),
  );
  return (
    <Result state={state}>
      {(content) =>
        content.preview.state !== "inline" ||
        content.classification !== "OrdinaryGit" ? (
          <div className="notice error" role="alert">
            This file cannot be edited in the browser. Download it and use Git
            to make this change.
          </div>
        ) : (
          <EditFileForm
            key={content.oid}
            repo={repo}
            branch={branch}
            expectedHead={expectedHead}
            pathHex={pathHex}
            theme={theme}
            codeThemes={codeThemes}
            expectedBlob={content.oid}
            initialContent={content.preview.text}
          />
        )
      }
    </Result>
  );
}

function EditFileForm({
  repo,
  branch,
  expectedHead,
  pathHex,
  expectedBlob,
  initialContent,
  theme,
  codeThemes,
}: TextEditorProps & {
  pathHex: string;
  expectedBlob: string;
  initialContent: string;
}) {
  const draft = useFileDraft(
    repo,
    {
      kind: "edit",
      branch,
      head: expectedHead,
      path_hex: pathHex,
      blob: expectedBlob,
    },
    initialContent,
  );
  const { content, message } = draft.data;
  const { setContent, setMessage, target } = draft;
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const commands = useFileCommands();
  const capture = useRequestLifetime({
    scope: `${repo.id}:${branch}`,
    route: true,
    reset: () => {
      setSaving(false);
      setError(undefined);
    },
  });
  const path = displayHex(pathHex);

  async function submit(event: React.FormEvent) {
    const lifetime = capture();
    event.preventDefault();
    setSaving(true);
    setError(undefined);
    try {
      const checkpoint = draft.checkpoint();
      if (!checkpoint) {
        setSaving(false);
        return;
      }
      const result = await commands.text(
        repo,
        "PATCH",
        {
          branch,
          expected_head: expectedHead,
          new_branch: proposedBranch(target),
          expected_blob: expectedBlob,
          path_hex: pathHex,
          content,
          message: message.trim(),
        },
        lifetime.current,
        checkpoint,
      );
      if (!result) {
        if (lifetime.current()) setSaving(false);
        return;
      }
      lifetime.check();
      window.location.assign(
        commitDestination(repo, branch, result, message, {
          rev: branch,
          path: result.path_hex,
          kind: "Blob",
        }),
      );
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "The file could not be committed",
      );
      setSaving(false);
    }
  }

  return (
    <form className="create-file" onSubmit={submit}>
      <EditorHeading
        icon={<PencilIcon size={24} />}
        title={`Editing ${path}`}
        branch={branch}
      />
      <DraftStorage draft={draft} />
      <div className="create-file-path readonly-path">
        <span className="muted">{repo.name}/</span>
        <strong>{path}</strong>
      </div>
      <CodeEditor
        label="File content"
        filename={path}
        codeTheme={codeThemes[theme]}
        content={content}
        setContent={setContent}
        preview={
          <DraftPreview
            repo={repo}
            branch={branch}
            expectedHead={expectedHead}
            theme={theme}
            codeThemes={codeThemes}
            pathHex={pathHex}
            content={content}
          />
        }
        autoFocus
      />
      <CommitPanel
        message={message}
        setMessage={setMessage}
        placeholder={`Update ${path.split("/").at(-1) ?? "file"}`}
        saving={saving}
        locked={commands.locked}
        error={error ?? draft.error ?? commands.error}
        branch={branch}
        target={target}
        cancel={() =>
          navigate(repoHref(repo, { rev: branch, path: pathHex, kind: "Blob" }))
        }
      />
    </form>
  );
}

export function DeleteFile({
  repo,
  branch,
  expectedHead,
  pathHex,
}: BaseProps & { pathHex: string }) {
  const state = useRequest<FilePreview>(
    endpoint(repo, "file-preview", { rev: expectedHead, path_hex: pathHex }),
  );
  return (
    <Result state={state}>
      {(content) => (
        <DeleteFileForm
          repo={repo}
          branch={branch}
          expectedHead={expectedHead}
          pathHex={pathHex}
          expectedBlob={content.oid}
        />
      )}
    </Result>
  );
}

function DeleteFileForm({
  repo,
  branch,
  expectedHead,
  pathHex,
  expectedBlob,
}: BaseProps & { pathHex: string; expectedBlob: string }) {
  const [message, setMessage] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const commands = useFileCommands();
  const target = useCommitTarget(repo, branch);
  const capture = useRequestLifetime({
    scope: `${repo.id}:${branch}`,
    route: true,
    reset: () => {
      setSaving(false);
      setError(undefined);
    },
  });
  const path = displayHex(pathHex);

  async function submit(event: React.FormEvent) {
    const lifetime = capture();
    event.preventDefault();
    setSaving(true);
    setError(undefined);
    try {
      const result = await commands.text(
        repo,
        "DELETE",
        {
          branch,
          expected_head: expectedHead,
          new_branch: proposedBranch(target),
          expected_blob: expectedBlob,
          path_hex: pathHex,
          message: message.trim(),
        },
        lifetime.current,
      );
      if (!result) {
        if (lifetime.current()) setSaving(false);
        return;
      }
      const parent = parentHex(pathHex);
      lifetime.check();
      window.location.assign(
        commitDestination(repo, branch, result, message, {
          rev: branch,
          path: parent || undefined,
          kind: parent ? "Tree" : undefined,
        }),
      );
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "The file could not be committed",
      );
      setSaving(false);
    }
  }

  return (
    <form className="create-file" onSubmit={submit}>
      <EditorHeading
        icon={<TrashIcon size={24} />}
        title={`Delete ${path}`}
        branch={branch}
      />
      <Alert
        variant="destructive"
        className="delete-file-summary"
        role="status"
      >
        <TrashIcon aria-hidden="true" />
        <AlertTitle>This commit will delete {path}.</AlertTitle>
        <AlertDescription>
          The file will remain available in the repository history.
        </AlertDescription>
      </Alert>
      <CommitPanel
        message={message}
        setMessage={setMessage}
        placeholder={`Delete ${path.split("/").at(-1) ?? "file"}`}
        saving={saving}
        locked={commands.locked}
        error={error ?? commands.error}
        branch={branch}
        target={target}
        danger
        cancel={() =>
          navigate(repoHref(repo, { rev: branch, path: pathHex, kind: "Blob" }))
        }
      />
    </form>
  );
}

function EditorHeading({
  icon,
  title,
  branch,
}: {
  icon: React.ReactNode;
  title: string;
  branch: string;
}) {
  return (
    <header className="create-file-heading">
      {icon}
      <div>
        <h2>{title}</h2>
        <p>
          Make this change from{" "}
          <strong>{branch.slice("refs/heads/".length)}</strong>
        </p>
      </div>
    </header>
  );
}

function DraftPreview({
  repo,
  branch,
  expectedHead,
  pathHex,
  content,
  theme,
  codeThemes,
}: TextEditorProps & { pathHex: string; content: string }) {
  if (!content) return <p className="muted">Nothing to preview yet.</p>;
  if (/\.(?:md|markdown|mdx)$/i.test(displayHex(pathHex)))
    return (
      <RepositoryMarkdown
        repo={repo}
        rev={expectedHead}
        revision={branch}
        directory={parentHex(pathHex)}
        theme={theme}
        codeThemes={codeThemes}
      >
        {content}
      </RepositoryMarkdown>
    );
  return (
    <File
      file={{ name: displayHex(pathHex), contents: content }}
      options={{
        theme: codeThemes,
        themeType: theme,
        preferredHighlighter: "highlights",
        disableFileHeader: true,
        onPostRender: enableCodeKeyboardScroll,
      }}
    />
  );
}

function DraftStorage({ draft }: { draft: ReturnType<typeof useFileDraft> }) {
  if (!draft.error) return null;
  return (
    <div role="alert" className="notice error">
      <p>{draft.error}</p>
      <Button variant="outline" onClick={() => draft.retry()}>
        Retry saving file draft
      </Button>
      {draft.volatile && (
        <a
          download="crab-file-draft.json"
          href={`data:application/json;charset=utf-8,${encodeURIComponent(draft.volatile)}`}
        >
          Export unsaved file draft
        </a>
      )}
    </div>
  );
}
