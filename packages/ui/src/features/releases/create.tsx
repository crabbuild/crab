import { useContext, useEffect, useMemo, useState } from "react";
import { TagIcon } from "@primer/octicons-react";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { navigate, type Refs, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { short } from "@/lib/format";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { Failure } from "@/components/discussion/failure";
import { ReleaseNotesFields, appendNotes } from "./form";
import { ReleaseNotesGenerator } from "./generate-notes";
import { refName } from "./api";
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
    const branch = refs.head?.name ?? branches[0]?.name ?? "";
    return {
      tag: "",
      branch,
      target_oid: branches.find((ref) => ref.name === branch)?.oid ?? null,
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
  const { tag, branch, title, body, prerelease } = state.data;
  const target = state.data.target_oid;
  const pending = commands.locked;
  const [pendingAction, setPendingAction] = useState<"draft" | "publish">();
  const existingTag = tags.find((ref) => refName(ref) === tag.trim());
  const selectedBranch = branches.find((ref) => ref.name === branch);
  const currentTarget =
    existingTag?.peeled ?? existingTag?.oid ?? selectedBranch?.oid;
  const moved = target !== (currentTarget ?? null);
  const capture = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => {
      setPendingAction(undefined);
    },
  });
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
    if (!account || !target || pending) return;
    const lifetime = capture();
    const data = {
      ...state.data,
      action: draft ? ("draft" as const) : ("publish" as const),
    };
    const checkpoint = save(data);
    if (!checkpoint) return;
    const input = {
      request_id: crypto.randomUUID(),
      tag_name: tag.trim(),
      target_oid: target,
      title,
      body,
      prerelease,
      draft,
    };
    setPendingAction(draft ? "draft" : "publish");
    const result = await commands.submit({
      account,
      repo: { id: repo.id, owner: repo.owner, name: repo.name },
      body: input,
      prepared: JSON.stringify(input),
      draft: checkpoint,
    });
    if (!lifetime.current()) return;
    setPendingAction(undefined);
    if (!result) return;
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
      <div className="new-release-heading">
        <div>
          <h2>New release</h2>
          <p>
            Publish a Git tag with release notes, source archives, and binaries.
          </p>
        </div>
        <TagIcon size={24} />
      </div>
      <p className="muted">
        Draft fields and the captured target are saved in this tab. Closing this
        tab ends local recovery.
      </p>
      {state.error && (
        <div role="alert">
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
      <Button asChild variant="ghost">
        <a
          download="crab-release-draft.json"
          href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify({ format: 1, account, repo: { id: repo.id, owner: repo.owner, name: repo.name }, data: state.data }))}`}
        >
          Export current release draft
        </a>
      </Button>
      <p className="muted">
        Captured target: <code>{target ?? "No commit selected"}</code>
      </p>
      {moved && (
        <div role="alert">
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
      <fieldset className="release-target-picker">
        <legend>Choose a tag</legend>
        <label htmlFor="release-tag">Tag name</label>
        <Input
          id="release-tag"
          value={tag}
          onChange={(event) => update({ tag: event.target.value })}
          placeholder="v1.0.0"
          maxLength={255}
          required
          disabled={pending}
          autoFocus
        />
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
        {existingTag && (
          <p className="muted release-existing-tag">
            Existing tag <strong>{refName(existingTag)}</strong> targets{" "}
            <code>{short(target ?? "")}</code>.
          </p>
        )}
      </fieldset>
      <ReleaseNotesFields
        title={title}
        body={body}
        prerelease={prerelease}
        pending={pending}
        setTitle={(title) => update({ title })}
        setBody={(body) => update({ body })}
        setPrerelease={(prerelease) => update({ prerelease })}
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
      <Failure message={commands.error} />
      {commands.locked && (
        <p role="status">
          An original release submission needs recovery in Saved release work
          before another request can be sent.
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
          <Button type="submit" variant="default" disabled={pending || !target}>
            {pendingAction === "publish" ? "Publishing…" : "Publish release"}
          </Button>
        </div>
      </div>
    </form>
  );
}
