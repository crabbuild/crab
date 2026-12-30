import {
  RequestIdentity,
  useRequestLifetime,
  isStaleRequest,
} from "@/lib/request-lifetime";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { repoHref } from "@/lib/repository-route";
import { useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { hashFile } from "@/lib/file-identity";
import { useReleaseCommands } from "./recovery";
import {
  validAssetFile,
  readReleaseEditDraft,
  saveReleaseEditDraft,
  releaseDraftEvent,
  releaseEditDraftKey,
  releaseEditDraftCheckpoint,
  type ReleaseEditDraftChange,
  type ReleaseEditDraftRecord,
  type ReleaseEditBody,
  type ReleaseAssetIntent,
} from "./recovery-storage";

import {
  DownloadIcon,
  PencilIcon,
  TagIcon,
  TrashIcon,
  UploadIcon,
} from "@primer/octicons-react";
import {
  endpoint,
  navigate,
  useRequest,
  type Ref,
  type Refs,
  type Repository,
} from "@/lib/api";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import {
  removeReleaseAsset,
  useReleasePolicy,
  type Release,
  type ReleaseAsset,
} from "./api";
import { Result } from "@/components/request/result";
import { formatBytes, short } from "@/lib/format";
import { ReleaseNotesGenerator } from "./generate-notes";

export const MAX_RELEASE_ASSETS = 96;
export const MAX_RELEASE_ASSET_BYTES = 512 * 1024 * 1024;

export async function buildAssetManifest(
  account: string,
  repo: Pick<Repository, "id" | "owner" | "name">,
  releaseNumber: number,
  startingVersion: number,
  files: File[],
  existingCount: number,
  signal: AbortSignal,
  existingNames: Iterable<string> = [],
): Promise<ReleaseAssetIntent> {
  if (files.length + existingCount > MAX_RELEASE_ASSETS)
    throw new Error(
      "A release supports at most 96 attached or unfinished files. Cancel unfinished requests before adding more.",
    );
  const usedNames = new Set(existingNames);
  const manifest: ReleaseAssetIntent = {
    kind: "assets",
    account,
    repo: { id: repo.id, owner: repo.owner, name: repo.name },
    release: releaseNumber,
    files: [],
  };
  for (let index = 0; index < files.length; index++) {
    const file = files[index];
    if (file.size > MAX_RELEASE_ASSET_BYTES)
      throw new Error("Release assets must be no larger than 512 MiB.");
    const entry = {
      request_id: crypto.randomUUID(),
      version: startingVersion + index,
      name: file.name,
      content_type: file.type || "application/octet-stream",
      size: file.size,
      sha256: await hashFile(file, signal),
    };
    if (signal.aborted) throw new DOMException("Aborted", "AbortError");
    if (!validAssetFile(entry))
      throw new Error(
        "Choose a valid asset filename and type before uploading.",
      );
    if (usedNames.has(entry.name))
      throw new Error("Choose distinct asset names.");
    usedNames.add(entry.name);
    manifest.files.push(entry);
  }
  return manifest;
}

export function ReleaseGuidanceSidebar({ children }: { children?: ReactNode }) {
  return (
    <aside className="release-form-sidebar" aria-label="Release guidance">
      <section className="release-guidance-section">
        <h3>Tagging suggestions</h3>
        <p>
          Prefix version names with <code>v</code>, such as <code>v1.0.0</code>{" "}
          or <code>v2.3.4</code>.
        </p>
        <p>
          For non-production releases, add a pre-release suffix such as{" "}
          <code>v0.2.0-alpha</code> or <code>v5.9-beta.3</code>.
        </p>
      </section>
      <section className="release-guidance-section">
        <h3>Semantic versioning</h3>
        <p>
          Use <code>MAJOR.MINOR.PATCH</code> to communicate breaking changes,
          new features, and bug fixes clearly.
        </p>
        <p>
          Published non-prerelease releases automatically become eligible as the
          repository&rsquo;s <strong>Latest</strong> release.
        </p>
      </section>
      {children}
    </aside>
  );
}

export function ReleaseNotesFields({
  title,
  body,
  prerelease,
  pending,
  setTitle,
  setBody,
  setPrerelease,
  generator,
  placeholder = "Add release notes…",
}: {
  title: string;
  body: string;
  prerelease: boolean;
  pending: boolean;
  setTitle: (value: string) => void;
  setBody: (value: string) => void;
  setPrerelease: (value: boolean) => void;
  generator?: ReactNode;
  placeholder?: string;
}) {
  return (
    <>
      <div className="release-notes-form">
        <label htmlFor="release-title">Release title</label>
        <Input
          id="release-title"
          value={title}
          onChange={(event) => setTitle(event.target.value)}
          placeholder="Title"
          maxLength={256}
          required
          disabled={pending}
        />
        {generator}
        <Editor
          attachments={false}
          id="release-notes"
          label="Release notes"
          value={body}
          onChange={setBody}
          disabled={pending}
          placeholder={placeholder}
        />
      </div>
      <div className="release-label-group">
        <h3>Release label</h3>
        <label className="release-prerelease">
          <Checkbox
            checked={prerelease}
            onCheckedChange={(checked) => setPrerelease(checked === true)}
            disabled={pending}
          />
          <span>
            <strong>Set as a pre-release</strong>
            <small>
              Label release as non-production ready. Otherwise, published
              releases are eligible for Latest.
            </small>
          </span>
        </label>
      </div>
    </>
  );
}

function ReleaseAssetsEditor({
  repo,
  release,
  csrf,
  assets,
  version,
  pending,
  setAssets,
  setVersion,
  setError,
}: {
  repo: Repository;
  release: Release;
  csrf: string;
  assets: ReleaseAsset[];
  version: number;
  pending: boolean;
  setAssets: (assets: ReleaseAsset[]) => void;
  setVersion: (version: number) => void;
  setError: (message: string | undefined) => void;
}) {
  const account = useContext(RequestIdentity);
  const commands = useReleaseCommands();
  const [uploading, setUploading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [removing, setRemoving] = useState<string>();
  const [unfinished, setUnfinished] = useState(release.pending_assets);
  const hashing = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({
    scope: `${repo.id}:${release.number}`,
    route: true,
    reset: () => {
      hashing.current?.abort();
      setUploading(false);
      setRemoving(undefined);
      setError(undefined);
    },
  });
  useEffect(() => () => hashing.current?.abort(), []);
  const current = { ...release, version, assets };
  const busy = pending || uploading || Boolean(removing) || commands.pending;
  const uploadDisabled = busy || commands.locked || !Array.isArray(unfinished);

  async function uploadFiles(files: File[]) {
    if (!files.length || !account || uploadDisabled) return;
    const lifetime = capture();
    const controller = new AbortController();
    hashing.current?.abort();
    hashing.current = controller;
    setUploading(true);
    setError(undefined);
    try {
      const manifest = await buildAssetManifest(
        account,
        repo,
        release.number,
        version,
        files,
        assets.length + (unfinished?.length ?? 0),
        controller.signal,
      );
      lifetime.check();
      const updated = await commands.submitAssets(manifest, files);
      lifetime.check();
      if (updated) {
        setAssets(updated.assets);
        setVersion(updated.version);
      }
    } catch (failure) {
      if (lifetime.current())
        setError(
          failure instanceof Error
            ? failure.message
            : "The file could not be hashed. No upload was sent.",
        );
    } finally {
      if (hashing.current === controller) hashing.current = null;
      if (lifetime.current()) setUploading(false);
    }
  }

  async function remove(id: string, name: string, negative: boolean) {
    const lifetime = capture();
    setRemoving(id);
    setError(undefined);
    try {
      let reviewed = current;
      if (negative) {
        const response = await lifetime.fetch(
          endpoint(repo, `releases/${release.number}`),
          { headers: { "X-Crab-Repository-Id": repo.id } },
        );
        reviewed = await lifetime.read(() => response.json());
        lifetime.check();
        if (!response.ok || reviewed.number !== release.number)
          throw new Error(
            "Current release access is required to cancel this exact request.",
          );
        if (
          !window.confirm(
            `Cancel or remove ${name} at release version ${reviewed.version}? The upload may have completed.`,
          )
        )
          return;
      }
      const updated = await removeReleaseAsset(
        repo,
        csrf,
        reviewed,
        id,
        lifetime,
      );
      lifetime.check();
      setAssets(updated.assets);
      setVersion(updated.version);
      setUnfinished((items) => items?.filter((item) => item.id !== id));
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "Cancellation or removal may have completed. Inspect the exact request before starting another.",
      );
    } finally {
      if (lifetime.current()) setRemoving(undefined);
    }
  }
  return (
    <section
      className="release-assets-editor"
      aria-labelledby="release-assets-heading"
    >
      <div className="release-assets-editor-heading">
        <div>
          <h3 id="release-assets-heading">Attach binaries</h3>
          <p>
            Upload downloadable files. The original byte manifest is saved in
            this tab; reload recovery requires the same files.
          </p>
        </div>
        <label className="button-link">
          Add files
          <Input
            type="file"
            multiple
            hidden
            disabled={uploadDisabled}
            onChange={(event) => {
              const files = Array.from(event.target.files ?? []);
              event.target.value = "";
              void uploadFiles(files);
            }}
          />
        </label>
      </div>
      <div
        className={`release-dropzone mt-3${dragging ? " dragging" : ""}`}
        onDragOver={(event) => {
          event.preventDefault();
          if (!uploadDisabled) setDragging(true);
        }}
        onDragLeave={() => setDragging(false)}
        onDrop={(event) => {
          event.preventDefault();
          setDragging(false);
          if (uploadDisabled) return;
          void uploadFiles(Array.from(event.dataTransfer.files));
        }}
      >
        <UploadIcon aria-hidden="true" />
        <span>
          Attach binaries by dropping them here or selecting them via Add files.
        </span>
      </div>
      {uploading && (
        <p role="status">Verifying and uploading original files…</p>
      )}
      {!Array.isArray(unfinished) && (
        <p role="alert">
          Release asset recovery requires operator preparation. Existing
          downloads remain available.
        </p>
      )}
      {unfinished && unfinished.length > 0 && (
        <div>
          <h4>Unfinished upload requests</h4>
          <p>
            These requests may not have attached. Cancel or remove an exact
            request before choosing a replacement; cancelling also stops a
            delayed upload.
          </p>
          <ul>
            {unfinished.map((item) => (
              <li key={item.id}>
                <span>
                  {item.name} · requested at version {item.expected_version}
                </span>
                <Button
                  type="button"
                  variant="outline"
                  disabled={busy}
                  onClick={() => void remove(item.id, item.name, true)}
                >
                  Cancel or remove {item.name}
                </Button>
              </li>
            ))}
          </ul>
        </div>
      )}
      {assets.length ? (
        <ul className="release-asset-list">
          {assets.map((asset) => (
            <li key={asset.id}>
              <DownloadIcon />
              <span>
                <strong>{asset.name}</strong>
                <small>
                  {asset.content_type} · {formatBytes(asset.size)}
                </small>
              </span>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                aria-label={`Remove ${asset.name}`}
                disabled={busy}
                onClick={() => void remove(asset.id, asset.name, false)}
              >
                <TrashIcon data-icon="inline-start" />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="muted mt-3 mb-0">No files attached yet.</p>
      )}
    </section>
  );
}

function EditReleaseForm({
  repo,
  release,
  tags,
  csrf,
  onPublished,
}: {
  repo: Repository;
  release: Release;
  tags: Ref[];
  csrf: string;
  onPublished: () => void;
}) {
  const account = useContext(RequestIdentity);
  const commands = useReleaseCommands();
  const policy = useReleasePolicy(repo, release.draft);
  const [initial] = useState(() => {
    let raw: string | null = null;
    try {
      raw = account
        ? sessionStorage.getItem(
            releaseEditDraftKey(account, repo.id, release.number),
          )
        : null;
      const saved = account
        ? readReleaseEditDraft(account, repo.id, release.number)
        : null;
      return { saved, raw, error: undefined as string | undefined };
    } catch (cause) {
      return {
        saved: null,
        raw,
        error:
          cause instanceof Error
            ? cause.message
            : "Release edit storage is unavailable.",
      };
    }
  });
  const restored =
    initial.saved?.data.version === release.version &&
    initial.saved.tag === release.tag_name
      ? initial.saved.data
      : null;
  const [proposal, setProposal] = useState<ReleaseEditBody>(
    () =>
      restored ?? {
        version: release.version,
        title: release.title,
        body: release.body,
        prerelease: release.prerelease,
        draft: release.draft,
      },
  );
  const expected = useRef(initial.raw);
  const owner = useRef({});
  const [assets, setAssets] = useState(release.assets ?? []);
  const [version, setVersion] = useState(release.version);
  const [pendingAction, setPendingAction] = useState<"draft" | "publish">();
  const [error, setError] = useState(initial.error);
  const [, refresh] = useState(0);
  useEffect(() => {
    const changed = (event: Event) => {
      const detail = (event as CustomEvent<ReleaseEditDraftChange>).detail;
      if (
        detail?.removed &&
        account &&
        detail.key === releaseEditDraftKey(account, repo.id, release.number) &&
        detail.content === expected.current
      )
        expected.current = null;
      refresh((value) => value + 1);
    };
    window.addEventListener(releaseDraftEvent, changed);
    return () => window.removeEventListener(releaseDraftEvent, changed);
  }, []);
  let stale = version !== proposal.version;
  let storageError: string | undefined;
  try {
    const saved = account
      ? readReleaseEditDraft(account, repo.id, release.number)
      : null;
    stale ||=
      !!saved &&
      (saved.data.version !== release.version ||
        saved.tag !== release.tag_name);
  } catch (cause) {
    storageError =
      cause instanceof Error
        ? cause.message
        : "Release edit storage is unavailable.";
  }
  const pending = commands.locked || Boolean(pendingAction);
  const capture = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => {
      setPendingAction(undefined);
      setError(undefined);
    },
  });
  const detailHref = repoHref(repo, {
    view: "releases",
    release: release.tag_name,
  });
  function save(data: ReleaseEditBody) {
    if (!account) return;
    const record: ReleaseEditDraftRecord = {
      format: 1,
      kind: "edit",
      account,
      repo: { id: repo.id, owner: repo.owner, name: repo.name },
      release: release.number,
      tag: release.tag_name,
      data,
    };
    try {
      const checkpoint = saveReleaseEditDraft(record, expected.current);
      expected.current = checkpoint.content;
      window.dispatchEvent(
        new CustomEvent<ReleaseEditDraftChange>(releaseDraftEvent, {
          detail: { ...checkpoint, owner: owner.current },
        }),
      );
      return checkpoint;
    } catch (cause) {
      window.dispatchEvent(
        new CustomEvent<ReleaseEditDraftChange>(releaseDraftEvent, {
          detail: {
            ...releaseEditDraftCheckpoint(record),
            record,
            owner: owner.current,
            volatile: true,
          },
        }),
      );
      throw cause;
    }
  }
  function change(update: Partial<ReleaseEditBody>) {
    const next = { ...proposal, ...update };
    setProposal(next);
    setError(undefined);
    try {
      save(next);
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "Release edit storage is unavailable. Keep your text before leaving.",
      );
    }
  }
  const update = async (draft: boolean) => {
    if (
      !account ||
      pending ||
      stale ||
      storageError ||
      (release.draft && !draft && !policy.data)
    )
      return;
    const lifetime = capture();
    setPendingAction(draft ? "draft" : "publish");
    setError(undefined);
    const body = {
      ...proposal,
      draft,
      policy_version: draft ? undefined : policy.data?.version,
    };
    try {
      const checkpoint = save(body);
      if (!checkpoint) return;
      lifetime.check();
      const result = await commands.submitEdit({
        kind: "edit",
        account,
        repo: { id: repo.id, owner: repo.owner, name: repo.name },
        release: release.number,
        tag: release.tag_name,
        body,
        prepared: JSON.stringify(body),
        draft: checkpoint,
      });
      if (!lifetime.current() || !result) return;
      if (release.draft && !draft) onPublished();
      navigate(detailHref);
    } catch (failure) {
      if (!lifetime.current() || isStaleRequest(failure)) return;
      setError(
        failure instanceof Error
          ? failure.message
          : "The release edit could not be saved. Keep the original proposal.",
      );
    } finally {
      if (lifetime.current()) setPendingAction(undefined);
    }
  };
  return (
    <form
      className="new-release edit-release"
      onSubmit={async (event) => {
        event.preventDefault();
        await update(release.draft);
      }}
    >
      <div className="new-release-heading">
        <div>
          <h2>Edit release</h2>
          <p>
            {release.draft
              ? "Review this private draft, then publish it when it is ready."
              : "Update the release title, notes, and pre-release status."}
          </p>
        </div>
        <PencilIcon size={24} />
      </div>
      <div className="release-editor-layout">
        <div className="release-editor-main">
          <div className="release-edit-target">
            <TagIcon />
            <strong>{release.tag_name}</strong>
            <code>{short(release.target_oid)}</code>
          </div>
          <ReleaseNotesFields
            title={proposal.title}
            body={proposal.body}
            prerelease={proposal.prerelease}
            pending={pending || stale || !!storageError}
            setTitle={(title) => change({ title })}
            setBody={(body) => change({ body })}
            setPrerelease={(prerelease) => change({ prerelease })}
            generator={
              release.draft && (
                <ReleaseNotesGenerator
                  repo={repo}
                  tag={release.tag_name}
                  tags={tags}
                  target={release.target_oid}
                  pending={pending || stale || !!storageError}
                  append={(notes) =>
                    change({ body: appendNotes(proposal.body, notes) })
                  }
                />
              )
            }
          />
          <ReleaseAssetsEditor
            repo={repo}
            release={release}
            csrf={csrf}
            assets={assets}
            version={version}
            pending={pending}
            setAssets={setAssets}
            setVersion={setVersion}
            setError={setError}
          />
          {stale && (
            <p role="alert">
              The saved edit targets an older release version. Its original text
              remains available in Saved release work for export. Compare
              current state and explicitly discard local work before reloading
              to review a new edit; the proposal is never rebased automatically.
            </p>
          )}
          <Failure message={policy.error} />
          {policy.data?.lock_future_releases && (
            <p role="status">
              Publishing permanently locks the tag, release notes and attached
              files. Finish all uploads before publishing.
            </p>
          )}
          <Failure message={storageError || error} />
          <Failure message={commands.error} />
          {commands.locked && !commands.pending && (
            <p role="status">
              An original release submission needs recovery in Saved release
              work before another request can be sent.
            </p>
          )}
          <div className="release-form-actions">
            <Button
              variant="outline"
              type="button"
              onClick={() => navigate(detailHref)}
              disabled={pending}
            >
              Cancel
            </Button>
            <div className="release-form-submit">
              {release.draft && (
                <Button
                  variant="outline"
                  type="submit"
                  disabled={pending || stale || !!storageError}
                >
                  {pendingAction === "draft" ? "Saving…" : "Save draft"}
                </Button>
              )}
              <Button
                type={release.draft ? "button" : "submit"}
                variant="default"
                className="release-publish-btn"
                disabled={
                  pending ||
                  stale ||
                  !!storageError ||
                  (release.draft && !policy.data)
                }
                onClick={release.draft ? () => void update(false) : undefined}
              >
                {release.draft
                  ? pendingAction === "publish"
                    ? "Publishing…"
                    : policy.data?.lock_future_releases
                      ? "Publish and lock release"
                      : "Publish release"
                  : pending
                    ? "Updating…"
                    : "Update release"}
              </Button>
            </div>
          </div>
        </div>
        <ReleaseGuidanceSidebar />
      </div>
    </form>
  );
}

export function EditRelease({
  repo,
  tag,
  refs,
  csrf,
  onPublished,
}: {
  repo: Repository;
  tag: string;
  refs: Refs;
  csrf: string;
  onPublished: () => void;
}) {
  const account = useContext(RequestIdentity);
  const release = useRequest<Release>(
    endpoint(repo, `releases/tag/${encodeURIComponent(tag)}`),
  );
  return (
    <Result state={release}>
      {(current) =>
        current.immutable ? (
          <p role="status">
            This release is immutable. Publish a new tag to make changes.
          </p>
        ) : (
          <EditReleaseForm
            key={`${account}:${repo.id}:${current.number}:${current.version}`}
            repo={repo}
            release={current}
            tags={refs.refs.filter((ref) => ref.name.startsWith("refs/tags/"))}
            csrf={csrf}
            onPublished={onPublished}
          />
        )
      }
    </Result>
  );
}

export function appendNotes(current: string, notes: string) {
  return current.trim() ? `${current.trimEnd()}\n\n${notes}` : notes;
}
