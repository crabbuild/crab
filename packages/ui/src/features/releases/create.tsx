import { useContext, useEffect, useMemo, useRef, useState } from "react";
import { ChevronLeftIcon, TrashIcon, UploadIcon } from "@primer/octicons-react";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { navigate, type Refs, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { formatBytes, short } from "@/lib/format";
import { Link } from "@/components/navigation/link";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Failure } from "@/components/discussion/failure";
import {
  MAX_RELEASE_ASSETS,
  MAX_RELEASE_ASSET_BYTES,
  ReleaseGuidanceSidebar,
  ReleaseNotesFields,
  appendNotes,
  buildAssetManifest,
} from "./form";
import { ReleaseNotesGenerator } from "./generate-notes";
import { refName, useReleasePolicy } from "./api";
import { useReleaseCommands } from "./recovery";
import {
  readReleaseDraft,
  releaseDraftEvent,
  releaseDraftKey,
  saveReleaseDraft,
  type ReleaseDraft,
  type ReleaseDraftCheckpoint,
} from "./recovery-storage";

export function NewRelease(props: {
  repo: Repository;
  refs: Refs;
  onPublished: () => void;
}) {
  const account = useContext(RequestIdentity);
  return (
    <NewReleaseForm
      key={`${account}:${props.repo.id}`}
      repo={props.repo}
      refs={props.refs}
      onPublished={props.onPublished}
    />
  );
}

function NewReleaseForm({
  repo,
  refs,
  onPublished,
}: {
  repo: Repository;
  refs: Refs;
  onPublished: () => void;
}) {
  const account = useContext(RequestIdentity);
  const commands = useReleaseCommands();
  const branches = useMemo(
    () => refs.refs.filter((ref) => ref.name.startsWith("refs/heads/")),
    [refs.refs],
  );
  const tags = useMemo(
    () => refs.refs.filter((ref) => ref.name.startsWith("refs/tags/")),
    [refs.refs],
  );
  const initial = (): ReleaseDraft => {
    const requestedTag = new URLSearchParams(window.location.search)
      .get("tag")
      ?.trim();
    const matchedTag = requestedTag
      ? tags.find((ref) => refName(ref) === requestedTag)
      : undefined;
    const branch = refs.head?.name ?? branches[0]?.name ?? "";
    return {
      tag: requestedTag ?? "",
      branch,
      target_oid:
        matchedTag?.peeled ??
        matchedTag?.oid ??
        branches.find((ref) => ref.name === branch)?.oid ??
        null,
      title: "",
      body: "",
      prerelease: false,
      action: "publish",
    };
  };
  const [state, setState] = useState(() => {
    try {
      return {
        data: account
          ? (readReleaseDraft(account, repo.id)?.data ?? initial())
          : initial(),
        error: undefined as string | undefined,
      };
    } catch {
      return {
        data: initial(),
        error:
          "The saved release draft could not be read. Its record remains available in Saved release work.",
      };
    }
  });
  const [stagedFiles, setStagedFiles] = useState<File[]>([]);
  const policy = useReleasePolicy(repo);
  const lock = policy.data?.lock_future_releases;
  const canPublish = !!policy.data && !(lock && stagedFiles.length > 0);
  const [assetError, setAssetError] = useState<string>();
  const [dragging, setDragging] = useState(false);
  const { tag, branch, title, body, prerelease } = state.data;
  const target = state.data.target_oid;
  const [pendingAction, setPendingAction] = useState<"draft" | "publish">();
  const pending = commands.locked || Boolean(pendingAction);
  const existingTag = tags.find((ref) => refName(ref) === tag.trim());
  const selectedBranch = branches.find((ref) => ref.name === branch);
  const currentTarget =
    existingTag?.peeled ?? existingTag?.oid ?? selectedBranch?.oid;
  const moved = target !== (currentTarget ?? null);
  const fileInput = useRef<HTMLInputElement>(null);
  const hashing = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => {
      hashing.current?.abort();
      setPendingAction(undefined);
    },
  });
  useEffect(() => () => hashing.current?.abort(), []);

  function save(data: ReleaseDraft): ReleaseDraftCheckpoint | undefined {
    try {
      if (!account)
        throw new Error("Sign in with the account that started this release.");
      const checkpoint = saveReleaseDraft(account, repo, data);
      setState({ data, error: undefined });
      return checkpoint;
    } catch {
      setState({
        data,
        error:
          "The browser could not save this release draft. Copy your text or allow site storage, then retry. No new changes were sent.",
      });
    }
  }
  const update = (change: Partial<ReleaseDraft>) =>
    save({ ...state.data, ...change });

  function stageFiles(incoming: File[]) {
    if (!incoming.length || pending) return;
    setAssetError(undefined);
    const next = [...stagedFiles];
    const used = new Set(next.map((file) => file.name));
    for (const file of incoming) {
      if (next.length >= MAX_RELEASE_ASSETS) {
        setAssetError(
          `A release supports at most ${MAX_RELEASE_ASSETS} attached files.`,
        );
        break;
      }
      if (file.size > MAX_RELEASE_ASSET_BYTES) {
        setAssetError("Release assets must be no larger than 512 MiB.");
        continue;
      }
      if (used.has(file.name)) {
        setAssetError("Choose distinct asset names.");
        continue;
      }
      used.add(file.name);
      next.push(file);
    }
    setStagedFiles(next);
  }

  useEffect(() => {
    const cleared = (event: Event) => {
      const checkpoint = (event as CustomEvent<ReleaseDraftCheckpoint>).detail;
      if (
        !checkpoint ||
        !account ||
        checkpoint.key !== releaseDraftKey(account, repo.id)
      )
        return;
      setState((old) => {
        const captured = JSON.stringify({
          format: 1,
          account,
          repo: { id: repo.id, owner: repo.owner, name: repo.name },
          data: old.data,
        });
        return checkpoint.content === captured
          ? { data: initial(), error: undefined }
          : old;
      });
    };
    window.addEventListener(releaseDraftEvent, cleared);
    return () => window.removeEventListener(releaseDraftEvent, cleared);
  }, [account, repo.id, repo.owner, repo.name]);
  useEffect(() => {
    if (!tag && !title && !body && !state.error) return;
    const preserve = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", preserve);
    return () => window.removeEventListener("beforeunload", preserve);
  }, [tag, title, body, state.error]);

  const submit = async (draft: boolean) => {
    if (!account || !target || pending || (!draft && !canPublish)) return;
    const lifetime = capture();
    const data = {
      ...state.data,
      action: draft ? ("draft" as const) : ("publish" as const),
    };
    const checkpoint = save(data);
    if (!checkpoint) return;
    const input = {
      policy_version: draft ? undefined : policy.data?.version,
      request_id: crypto.randomUUID(),
      tag_name: tag.trim(),
      target_oid: target,
      title,
      body,
      prerelease,
      draft,
    };
    setAssetError(undefined);
    setPendingAction(draft ? "draft" : "publish");
    const result = await commands.submit({
      account,
      repo: { id: repo.id, owner: repo.owner, name: repo.name },
      body: input,
      prepared: JSON.stringify(input),
      draft: checkpoint,
    });
    if (!lifetime.current()) return;
    if (!result) {
      setPendingAction(undefined);
      return;
    }
    if (stagedFiles.length > 0) {
      const controller = new AbortController();
      hashing.current?.abort();
      hashing.current = controller;
      try {
        const manifest = await buildAssetManifest(
          account,
          repo,
          result.number,
          result.version,
          stagedFiles,
          0,
          controller.signal,
        );
        lifetime.check();
        const uploaded = await commands.submitAssets(manifest, stagedFiles);
        if (!lifetime.current()) return;
        setPendingAction(undefined);
        if (!uploaded) {
          if (!result.draft) onPublished();
          navigate(
            repoHref(repo, {
              view: "releases",
              release: result.tag_name,
              action: "edit",
            }),
          );
          return;
        }
        setStagedFiles([]);
      } catch (failure) {
        if (!lifetime.current()) return;
        setPendingAction(undefined);
        setAssetError(
          failure instanceof Error
            ? failure.message
            : "The file could not be hashed. Upload binaries from Edit release.",
        );
        if (!result.draft) onPublished();
        navigate(
          repoHref(repo, {
            view: "releases",
            release: result.tag_name,
            action: "edit",
          }),
        );
        return;
      } finally {
        if (hashing.current === controller) hashing.current = null;
      }
    } else {
      setPendingAction(undefined);
    }
    if (!result.draft) onPublished();
    navigate(repoHref(repo, { view: "releases", release: result.tag_name }));
  };

  if (repo.archived || repo.access !== "write")
    return (
      <div className="notice error" role="alert">
        Write access to an active repository is required to publish a release.
      </div>
    );

  return (
    <form
      className="new-release"
      onSubmit={async (event) => {
        event.preventDefault();
        await submit(false);
      }}
    >
      <div className="mb-3">
        <Link
          className="release-back"
          href={repoHref(repo, { view: "releases" })}
        >
          <ChevronLeftIcon aria-hidden="true" /> Releases
        </Link>
      </div>
      <div className="new-release-heading">
        <div>
          <h2>New release</h2>
        </div>
      </div>
      {state.error && (
        <div role="alert" className="mb-4">
          <p>{state.error}</p>
          <Button
            type="button"
            variant="outline"
            disabled={pending}
            onClick={() => save(state.data)}
          >
            Retry release draft storage
          </Button>
        </div>
      )}
      <div className="release-editor-layout">
        <div className="release-editor-main">
          <fieldset className="release-target-picker">
            <legend>Choose a tag</legend>
            <div className="release-target-field">
              <label htmlFor="release-tag">Tag name</label>
              <Input
                id="release-tag"
                list="release-existing-tags"
                value={tag}
                onChange={(event) => update({ tag: event.target.value })}
                placeholder="v1.0.0"
                maxLength={255}
                required
                disabled={pending}
                autoFocus
              />
              <datalist id="release-existing-tags">
                {tags.map((ref) => (
                  <option key={ref.name} value={refName(ref)} />
                ))}
              </datalist>
            </div>
            <div className="release-target-field">
              <label htmlFor="release-target">Target</label>
              <FieldSelect
                id="release-target"
                value={existingTag ? "existing-tag" : branch}
                onValueChange={(branch) =>
                  update({
                    branch,
                    target_oid:
                      branches.find((ref) => ref.name === branch)?.oid ?? null,
                  })
                }
                disabled={pending || Boolean(existingTag)}
                required
                options={[
                  ...(existingTag
                    ? [
                        {
                          value: "existing-tag",
                          label: (
                            <>
                              {refName(existingTag)}({short(target ?? "")})
                            </>
                          ),
                        },
                      ]
                    : []),
                  ...branches.map((ref) => ({
                    value: ref.name,
                    label: (
                      <>
                        {refName(ref)}({short(ref.oid)})
                      </>
                    ),
                  })),
                ]}
              />
            </div>
            <p className="release-existing-tag muted">
              {existingTag ? (
                <>
                  Existing tag <strong>{refName(existingTag)}</strong> targets{" "}
                  <code>{short(target ?? "")}</code>.
                </>
              ) : (
                "Choose an existing tag, or create a new tag when you publish this release."
              )}
            </p>
          </fieldset>
          {moved && (
            <div role="alert" className="mb-4">
              <p>
                The selected ref changed or is unavailable. This draft retains
                target {target ?? "(none)"}; it has not adopted the latest ref.
              </p>
              {currentTarget && (
                <Button
                  type="button"
                  variant="outline"
                  disabled={pending}
                  onClick={() => update({ target_oid: currentTarget })}
                >
                  Use current target {short(currentTarget)}
                </Button>
              )}
            </div>
          )}
          <ReleaseNotesFields
            title={title}
            body={body}
            prerelease={prerelease}
            pending={pending}
            setTitle={(title) => update({ title })}
            setBody={(body) => update({ body })}
            setPrerelease={(prerelease) => update({ prerelease })}
            placeholder="Describe this release"
            generator={
              target && (
                <ReleaseNotesGenerator
                  key={`${repo.id}:${target}:${existingTag?.name ?? ""}`}
                  repo={repo}
                  tag={tag.trim()}
                  tags={tags}
                  target={target}
                  pending={pending}
                  append={(notes) => update({ body: appendNotes(body, notes) })}
                />
              )
            }
          />
          <section
            className="release-assets-editor"
            aria-label="Attach binaries"
          >
            <div
              className={`release-dropzone${dragging ? " dragging" : ""}`}
              onDragOver={(event) => {
                event.preventDefault();
                if (!pending) setDragging(true);
              }}
              onDragLeave={() => setDragging(false)}
              onDrop={(event) => {
                event.preventDefault();
                setDragging(false);
                stageFiles(Array.from(event.dataTransfer.files));
              }}
            >
              <UploadIcon aria-hidden="true" />
              <label className="cursor-pointer font-medium text-foreground">
                Attach binaries by dropping them here or{" "}
                <span className="text-info underline">selecting them</span>.
                <input
                  ref={fileInput}
                  type="file"
                  multiple
                  className="sr-only"
                  disabled={pending}
                  onChange={(event) => {
                    const files = Array.from(event.target.files ?? []);
                    event.target.value = "";
                    stageFiles(files);
                  }}
                />
              </label>
            </div>
            {assetError && (
              <p role="alert" className="mt-2 text-xs text-destructive">
                {assetError}
              </p>
            )}
            {stagedFiles.length > 0 && (
              <ul className="release-asset-list">
                {stagedFiles.map((file) => (
                  <li key={file.name}>
                    <span>
                      <strong>{file.name}</strong>
                      <small>
                        {file.type || "application/octet-stream"} ·{" "}
                        {formatBytes(file.size)}
                      </small>
                    </span>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      aria-label={`Remove ${file.name}`}
                      disabled={pending}
                      onClick={() =>
                        setStagedFiles((current) =>
                          current.filter((item) => item.name !== file.name),
                        )
                      }
                    >
                      <TrashIcon data-icon="inline-start" aria-hidden="true" />
                    </Button>
                  </li>
                ))}
              </ul>
            )}
          </section>
          <Failure message={policy.error} />
          {lock && (
            <p role="status">
              {stagedFiles.length
                ? "Save a draft to upload these files, then publish it from Edit release."
                : "Publishing permanently locks this release and tag. Save a draft first to attach files."}
            </p>
          )}
          <Failure message={commands.error} />
          {commands.locked && (
            <p role="status">
              An original release submission needs recovery in Saved release
              work before another request can be sent.
            </p>
          )}
          <div className="release-form-actions">
            <Button
              variant="outline"
              type="button"
              onClick={() => navigate(repoHref(repo, { view: "releases" }))}
              disabled={pending}
            >
              Cancel
            </Button>
            <div className="release-form-submit">
              <Button
                variant="outline"
                type="button"
                disabled={pending || !target}
                onClick={() => void submit(true)}
              >
                {pendingAction === "draft" ? "Saving…" : "Save draft"}
              </Button>
              <Button
                type="submit"
                variant="default"
                className="release-publish-btn"
                disabled={pending || !target || !canPublish}
              >
                {pendingAction === "publish"
                  ? "Publishing…"
                  : lock
                    ? "Publish and lock release"
                    : "Publish release"}
              </Button>
            </div>
          </div>
        </div>
        <ReleaseGuidanceSidebar>
          <section className="release-guidance-section">
            <h3>Draft &amp; target</h3>
            <p className="muted">
              Draft fields and the captured target are saved in this tab.
              Closing this tab ends local recovery.
            </p>
            <p className="muted">
              Captured target: <code>{target ?? "No commit selected"}</code>
            </p>
            <Button asChild variant="outline" size="sm" className="mt-1">
              <a
                download="crab-release-draft.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify({ format: 1, account, repo: { id: repo.id, owner: repo.owner, name: repo.name }, data: state.data }))}`}
              >
                Export current release draft
              </a>
            </Button>
          </section>
        </ReleaseGuidanceSidebar>
      </div>
    </form>
  );
}
