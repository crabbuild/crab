import { useState } from "react";
import { DatabaseIcon, TrashIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Disclosure } from "@/components/ui/collapsible";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogHeader,
  DialogDescription,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Result } from "@/components/request/result";
import {
  endpoint,
  request,
  RequestFailure,
  useRequest,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { formatBytes, formatCount, short } from "@/lib/format";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { CommitPanel, proposedBranch, useCommitTarget } from "../files/commit";
import { useFileCommands } from "../files/commands";
import { UNBORN_HEAD } from "../files/draft";
import type { FileResult } from "../files/journal";
import { UploadPicker } from "../files/upload-picker";
import { lfsPaths } from "../files/upload";
import { pathHex } from "./model";
import {
  addSources,
  datasetCard,
  detailsError,
  type Details,
  type SourceFile,
} from "./publishing";

const readmePath = pathHex("README.md");

async function readme(...args: Parameters<typeof request<FilePreview>>) {
  const start = performance.now();
  try {
    const { data, timing } = await request<FilePreview>(...args);
    if (
      data.commit !== new URLSearchParams(args[0].split("?")[1]).get("rev") ||
      data.mode !== "100644" ||
      data.classification !== "OrdinaryGit" ||
      data.preview.state !== "inline"
    )
      throw new Error(
        "Use the file editor to check README.md. The wizard can only extend a plain UTF-8 README at this commit.",
      );
    return { data: { text: data.preview.text, oid: data.oid }, timing };
  } catch (error) {
    if (error instanceof RequestFailure && error.status === 404)
      return {
        data: { text: "", oid: undefined },
        timing: {
          url: args[0],
          roundtrip: performance.now() - start,
          server: null,
        },
      };
    throw error;
  }
}
type Props = { repo: Repository; branch: string; rev?: string };

export function PublishDataset(props: Props) {
  const [open, setOpen] = useState(false);
  const commands = useFileCommands();
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!commands.pending) setOpen(next);
      }}
    >
      <DialogTrigger asChild>
        <Button size="sm">
          <DatabaseIcon />
          Create dataset
        </Button>
      </DialogTrigger>
      <DialogContent
        showCloseButton={!commands.pending}
        className="max-h-[92dvh] grid-rows-[auto_minmax(0,1fr)] sm:max-w-2xl"
      >
        <Wizard {...props} />
      </DialogContent>
    </Dialog>
  );
}

function Wizard({ repo, branch, rev }: Props) {
  const [step, setStep] = useState(0);
  const [info, setInfo] = useState<Details>({
    title: repo.name,
    description: "",
    config: "default",
    license: "",
    language: "",
  });
  const [files, setFiles] = useState<SourceFile[]>([]);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("Publish " + repo.name + " dataset");
  const [published, setPublished] = useState<FileResult>();
  const commands = useFileCommands();
  const target = useCommitTarget(repo, rev ? branch : null);
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const detailsProblem = detailsError(info);
  const card = useRequest<{ text: string; oid?: string }>(
    step === 2 && rev
      ? endpoint(repo, "file-preview", { rev, path_hex: readmePath })
      : null,
    repo.id,
    readme,
  );
  function next() {
    setStep(step + 1);
    setError("");
  }
  function review(existing: { text: string; oid?: string }) {
    let preview;
    try {
      preview = datasetCard(info, files, existing.text);
    } catch (reason) {
      return (
        <p role="alert">
          {reason instanceof Error
            ? reason.message
            : "Check the dataset settings."}
        </p>
      );
    }
    const large = lfsPaths(files, preview.size);
    const { content } = preview;
    return (
      <form
        className="grid min-w-0 gap-3"
        onSubmit={async (event) => {
          event.preventDefault();
          if (commands.locked || !message.trim()) return;
          const lifetime = capture();
          const result = await commands.upload(
            repo,
            {
              branch,
              expected_head: rev ?? UNBORN_HEAD,
              new_branch: proposedBranch(target),
              message: message.trim(),
            },
            files.map(({ name, file }) => ({
              file,
              name,
              path_hex: pathHex("data/" + name),
            })),
            lifetime.current,
            { path_hex: readmePath, content, expected_blob: existing.oid },
          );
          if (result && lifetime.current()) setPublished(result);
        }}
      >
        <p>
          {formatCount(files.length, "file")} ·{" "}
          {formatCount(preview.splits, "split")} ·{" "}
          {formatBytes(files.reduce((n, item) => n + item.file.size, 0))} ·{" "}
          {large.size} via Git LFS
        </p>
        <ul
          aria-label="Files to publish"
          className="max-h-36 overflow-auto rounded-md border p-2 text-xs"
        >
          {files.map((f) => (
            <li key={f.name} className="break-all">
              {f.split} · data/{f.name} ·{" "}
              {large.has(f.name) ? "Git LFS" : "Git"}
            </li>
          ))}
        </ul>
        <Disclosure
          summary={
            existing.oid
              ? "Update README.md · keep existing text"
              : "Create README.md"
          }
        >
          <pre className="max-h-60 overflow-auto rounded-md bg-muted p-2 text-xs">
            {content}
          </pre>
        </Disclosure>
        <p className="text-xs text-muted-foreground">
          Data and the card will be committed together. Repository visibility
          stays unchanged. The server checks file contents during split
          preparation.
        </p>
        <CommitPanel
          message={message}
          setMessage={setMessage}
          placeholder="Publish dataset"
          saving={commands.pending}
          locked={commands.locked}
          error={commands.error}
          branch={branch}
          target={target}
          initial={!rev}
          cancel={() => setStep(1)}
        />
        {commands.progress && <p role="status">{commands.progress}</p>}
        {commands.locked && !commands.pending && (
          <p role="status">
            Close this dialog and check Saved file command before submitting
            again.
          </p>
        )}
      </form>
    );
  }
  return (
    <>
      <DialogHeader className="min-w-0 pr-6 text-left">
        <DialogTitle>
          {published ? "Dataset committed" : "Create dataset"}
        </DialogTitle>
        <DialogDescription className="break-all">
          {repo.owner}/{repo.name} · {branch.slice(11)}
          {rev ? " · " + short(rev) : " · First commit"}
        </DialogDescription>
      </DialogHeader>
      <div className="grid min-w-0 gap-4 overflow-y-auto p-1">
        {published ? (
          <>
            <p role="status" className="break-all">
              Committed to {published.branch.slice(11)} at{" "}
              {short(published.commit)}. Open the dataset to check preparation
              and inspect the rows.
            </p>
            <div className="flex flex-wrap gap-2">
              <Button asChild>
                <a
                  href={repoHref(repo, {
                    view: "datasets",
                    rev: published.commit,
                    repository_id: repo.id,
                    config: info.config,
                    split: files[0].split,
                  })}
                >
                  Open dataset
                </a>
              </Button>
              {published.branch !== branch && (
                <Button asChild variant="outline">
                  <a
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: "new",
                      base: branch,
                      head: published.branch,
                      title: message,
                    })}
                  >
                    Review changes
                  </a>
                </Button>
              )}
            </div>
          </>
        ) : (
          <>
            <ol
              className="flex gap-1 text-xs font-medium"
              aria-label="Publication steps"
            >
              {["Details", "Files", "Review"].map((label, i) => (
                <li
                  key={label}
                  aria-current={step === i ? "step" : undefined}
                  className="flex-1 rounded-md bg-muted px-2 py-2 text-center aria-[current=step]:bg-primary aria-[current=step]:text-primary-foreground"
                >
                  {i + 1}. {label}
                </li>
              ))}
            </ol>
            {step === 0 && (
              <>
                <Label className="grid gap-2">
                  Dataset title
                  <Input
                    maxLength={140}
                    value={info.title}
                    onChange={(e) =>
                      setInfo({ ...info, title: e.target.value })
                    }
                  />
                </Label>
                <Label className="grid gap-2">
                  Description
                  <Textarea
                    rows={3}
                    maxLength={4096}
                    placeholder="What does each row represent?"
                    value={info.description}
                    onChange={(e) =>
                      setInfo({ ...info, description: e.target.value })
                    }
                  />
                </Label>
                <div className="grid gap-3 sm:grid-cols-2">
                  <Label className="grid gap-2">
                    Language codes
                    <Input
                      maxLength={100}
                      placeholder="en, fr"
                      value={info.language}
                      onChange={(e) =>
                        setInfo({ ...info, language: e.target.value })
                      }
                    />
                  </Label>
                  <Label className="grid gap-2">
                    License identifier
                    <Input
                      maxLength={100}
                      placeholder="mit"
                      value={info.license}
                      onChange={(e) =>
                        setInfo({ ...info, license: e.target.value })
                      }
                    />
                  </Label>
                </div>
                <Label className="grid gap-2">
                  Configuration
                  <Input
                    maxLength={100}
                    value={info.config}
                    onChange={(e) =>
                      setInfo({ ...info, config: e.target.value })
                    }
                  />
                </Label>
                {detailsProblem && (
                  <p role="alert" className="text-destructive">
                    {detailsProblem}
                  </p>
                )}
                <Button
                  className="justify-self-end"
                  disabled={!info.title.trim() || Boolean(detailsProblem)}
                  onClick={next}
                >
                  Choose data
                </Button>
              </>
            )}
            {step === 1 && (
              <>
                <p className="text-muted-foreground">
                  Choose up to 128 CSV, JSONL, Parquet, Arrow or TXT files in
                  one format. Paths are preserved under data/. Check the
                  suggested split for each file.
                </p>
                <div className="rounded-md border border-dashed p-4">
                  <UploadPicker
                    disabled={commands.pending}
                    select={(added) => {
                      try {
                        setFiles(addSources(files, added));
                        setError("");
                      } catch (reason) {
                        setError(
                          reason instanceof Error
                            ? reason.message
                            : "Cannot add files.",
                        );
                      }
                    }}
                  />
                </div>
                {error && (
                  <p role="alert" className="break-all text-destructive">
                    {error}
                  </p>
                )}
                {files.map((item, i) => (
                  <div
                    key={item.name}
                    className="flex min-w-0 items-center gap-2"
                  >
                    <div className="min-w-0 flex-1 break-all">
                      {item.name}
                      <p className="text-xs text-muted-foreground">
                        {formatBytes(item.file.size)}
                      </p>
                    </div>
                    <Input
                      className="w-28"
                      aria-label={"Split for " + item.name}
                      value={item.split}
                      maxLength={100}
                      onChange={(e) =>
                        setFiles(
                          files.map((f, j) =>
                            i === j ? { ...f, split: e.target.value } : f,
                          ),
                        )
                      }
                    />
                    <Button
                      size="icon"
                      variant="ghost"
                      aria-label={"Remove " + item.name}
                      onClick={() => {
                        setFiles(files.filter((_, j) => i !== j));
                        setError("");
                      }}
                    >
                      <TrashIcon />
                    </Button>
                  </div>
                ))}
                <div className="flex justify-between gap-2">
                  <Button variant="outline" onClick={() => setStep(0)}>
                    Back
                  </Button>
                  <Button
                    disabled={!files.length}
                    onClick={() => {
                      try {
                        datasetCard(info, files, "");
                        next();
                      } catch (reason) {
                        setError(
                          reason instanceof Error
                            ? reason.message
                            : "Check the configuration and splits.",
                        );
                      }
                    }}
                  >
                    Review dataset
                  </Button>
                </div>
              </>
            )}
            {step === 2 && (
              <>
                <Button
                  className="justify-self-start"
                  disabled={commands.pending}
                  size="sm"
                  variant="outline"
                  onClick={() => setStep(1)}
                >
                  Back to files
                </Button>
                {rev ? (
                  <Result state={card} timingLabel="Dataset card">
                    {review}
                  </Result>
                ) : (
                  review({ text: "" })
                )}
              </>
            )}
          </>
        )}
      </div>
    </>
  );
}
