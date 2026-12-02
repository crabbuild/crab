import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { repoHref } from "@/lib/repository-route";
import { useState, type ReactNode } from "react";

import {
  DownloadIcon,
  PencilIcon,
  TagIcon,
  TrashIcon,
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
  mutateRelease,
  removeReleaseAsset,
  type Release,
  type ReleaseAsset,
  uploadReleaseAsset,
} from "./api";
import { Result } from "@/components/request/result";
import { short } from "@/lib/format";
import { ReleaseNotesGenerator } from "./generate-notes";

export function ReleaseNotesFields({
  title,
  body,
  prerelease,
  pending,
  setTitle,
  setBody,
  setPrerelease,
  generator,
}: {
  title: string;
  body: string;
  prerelease: boolean;
  pending: boolean;
  setTitle: (value: string) => void;
  setBody: (value: string) => void;
  setPrerelease: (value: boolean) => void;
  generator?: ReactNode;
}) {
  return (
    <>
      <div className="release-notes-form">
        <label htmlFor="release-title">Release title</label>
        <Input
          id="release-title"
          value={title}
          onChange={(event) => setTitle(event.target.value)}
          placeholder="Release title"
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
        />
      </div>
      <label className="release-prerelease">
        <Checkbox
          checked={prerelease}
          onCheckedChange={(checked) => setPrerelease(checked === true)}
          disabled={pending}
        />
        <span>
          <strong>Set as a pre-release</strong>
          <small>
            This release may be unstable and not ready for production.
          </small>
        </span>
      </label>
    </>
  );
}

function formatBytes(size: number) {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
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
  const [uploading, setUploading] = useState(false);
  const [removing, setRemoving] = useState<string>();
  const current = { ...release, version, assets };
  const capture = useRequestLifetime({
    scope: `${repo.id}:${release.number}`,
    route: true,
    reset: () => {
      setUploading(false);
      setRemoving(undefined);
      setError(undefined);
    },
  });
  return (
    <section
      className="release-assets-editor"
      aria-labelledby="release-assets-heading"
    >
      <div className="release-assets-editor-heading">
        <div>
          <h3 id="release-assets-heading">Attach binaries</h3>
          <p>
            Upload files people can download from this release. Draft releases
            keep attachments private.
          </p>
        </div>
        <label className="button-link">
          Add files
          <Input
            type="file"
            multiple
            hidden
            disabled={pending || uploading}
            onChange={async (event) => {
              const files = Array.from(event.target.files ?? []);
              event.target.value = "";
              if (!files.length) return;
              const lifetime = capture();
              setUploading(true);
              setError(undefined);
              try {
                for (const file of files) {
                  const updated = await uploadReleaseAsset(
                    repo,
                    csrf,
                    current,
                    file,
                    lifetime,
                  );
                  lifetime.check();
                  setAssets(updated.assets ?? []);
                  setVersion(updated.version);
                  current.version = updated.version;
                  current.assets = updated.assets ?? [];
                }
              } catch (failure) {
                if (isStaleRequest(failure) || !lifetime.current()) return;
                setError(
                  failure instanceof Error
                    ? failure.message
                    : "The release asset could not be uploaded",
                );
              } finally {
                if (lifetime.current()) setUploading(false);
              }
            }}
          />
        </label>
      </div>
      {uploading && <p className="muted">Uploading files…</p>}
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
                disabled={pending || uploading || Boolean(removing)}
                onClick={async () => {
                  const lifetime = capture();
                  setRemoving(asset.id);
                  setError(undefined);
                  try {
                    const updated = await removeReleaseAsset(
                      repo,
                      csrf,
                      current,
                      asset.id,
                      lifetime,
                    );
                    lifetime.check();
                    setAssets(updated.assets ?? []);
                    setVersion(updated.version);
                    current.version = updated.version;
                    current.assets = updated.assets ?? [];
                  } catch (failure) {
                    if (isStaleRequest(failure) || !lifetime.current()) return;
                    setError(
                      failure instanceof Error
                        ? failure.message
                        : "The release asset could not be removed",
                    );
                  } finally {
                    if (lifetime.current()) setRemoving(undefined);
                  }
                }}
              >
                <TrashIcon data-icon="inline-start" />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="muted">No files attached yet.</p>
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
  const [title, setTitle] = useState(release.title);
  const [body, setBody] = useState(release.body);
  const [prerelease, setPrerelease] = useState(release.prerelease);
  const [assets, setAssets] = useState(release.assets ?? []);
  const [version, setVersion] = useState(release.version);
  const [pendingAction, setPendingAction] = useState<"draft" | "publish">();
  const [error, setError] = useState<string>();
  const pending = Boolean(pendingAction);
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
  const update = async (draft: boolean) => {
    const lifetime = capture();
    setPendingAction(draft ? "draft" : "publish");
    setError(undefined);
    try {
      await mutateRelease(
        repo,
        csrf,
        release,
        "PATCH",
        {
          version,
          title,
          body,
          prerelease,
          draft,
        },
        lifetime,
      );
      lifetime.check();
      if (release.draft && !draft) onPublished();
      navigate(detailHref);
    } catch (failure) {
      if (isStaleRequest(failure) || !lifetime.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : !release.draft
            ? "The release could not be updated"
            : draft
              ? "The draft could not be saved"
              : "The release could not be published",
      );
      setPendingAction(undefined);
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
      <div className="release-edit-target">
        <TagIcon />
        <strong>{release.tag_name}</strong>
        <code>{short(release.target_oid)}</code>
      </div>
      <ReleaseNotesFields
        title={title}
        body={body}
        prerelease={prerelease}
        pending={pending}
        setTitle={setTitle}
        setBody={setBody}
        setPrerelease={setPrerelease}
        generator={
          release.draft && (
            <ReleaseNotesGenerator
              repo={repo}
              tag={release.tag_name}
              tags={tags}
              target={release.target_oid}
              pending={pending}
              append={(notes) =>
                setBody((current) => appendNotes(current, notes))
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
      <Failure message={error} />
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
            <Button variant="outline" type="submit" disabled={pending}>
              {pendingAction === "draft" ? "Saving…" : "Save draft"}
            </Button>
          )}
          <Button
            type={release.draft ? "button" : "submit"}
            variant="default"
            disabled={pending}
            onClick={release.draft ? () => void update(false) : undefined}
          >
            {release.draft
              ? pendingAction === "publish"
                ? "Publishing…"
                : "Publish release"
              : pending
                ? "Updating…"
                : "Update release"}
          </Button>
        </div>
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
  const release = useRequest<Release>(
    endpoint(repo, `releases/tag/${encodeURIComponent(tag)}`),
  );
  return (
    <Result state={release}>
      {(current) => (
        <EditReleaseForm
          key={`${current.number}:${current.version}`}
          repo={repo}
          release={current}
          tags={refs.refs.filter((ref) => ref.name.startsWith("refs/tags/"))}
          csrf={csrf}
          onPublished={onPublished}
        />
      )}
    </Result>
  );
}

export function appendNotes(current: string, notes: string) {
  return current.trim() ? `${current.trimEnd()}\n\n${notes}` : notes;
}
