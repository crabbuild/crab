import { useContext, useState } from "react";
import { Button } from "@/components/ui/button";
import { navigate, type Refs, type Repository } from "@/lib/api";
import { RequestIdentity } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import {
  readReleaseDraft,
  saveReleaseDraft,
} from "../../releases/recovery-storage";
import { ProfileComparison } from "./comparison";
import type { DatasetManifest, DatasetSplit } from "./model";

export function Lineage({
  repo,
  refs,
  manifest,
  split,
  branch,
}: {
  repo: Repository;
  refs: Refs;
  manifest: DatasetManifest;
  split: DatasetSplit;
  branch?: string;
}) {
  const [open, setOpen] = useState(false);
  const [comparison, setComparison] = useState("");
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const account = useContext(RequestIdentity);
  const rev = manifest.commit;
  const reference = JSON.stringify(
    {
      repository_id: repo.id,
      repository: repo.owner + "/" + repo.name,
      commit: rev,
      config: split.config,
      split: split.split,
      definition: manifest.definition,
      files: split.files,
      upstream_record: manifest.imported
        ? "huggingface-source.json"
        : undefined,
      url: new URL(
        repoHref(repo, {
          view: "datasets",
          rev,
          repository_id: repo.id,
          config: split.config,
          split: split.split,
        }),
        window.location.origin,
      ).href,
    },
    null,
    2,
  );
  const releases = repoHref(repo, { view: "releases", action: "new" });
  function draft() {
    if (!account || !branch) return;
    try {
      if (readReleaseDraft(account, repo.id)) {
        setError("Finish your saved release draft before starting another.");
        return;
      }
      saveReleaseDraft(
        account,
        { id: repo.id, owner: repo.owner, name: repo.name },
        {
          branch,
          target_oid: rev,
          tag: "",
          title: "Dataset " + split.config + " / " + split.split,
          body: "Training reference\n\n```json\n" + reference + "\n```",
          prerelease: false,
          action: "publish",
        },
      );
      navigate(releases);
    } catch {
      setError("Could not save a release draft in this browser.");
    }
  }
  return (
    <details
      className="min-w-0 rounded-md border px-3 py-2 text-sm"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="cursor-pointer font-medium">
        Lineage, quality and releases
      </summary>
      {open && (
        <div className="mt-3 grid min-w-0 gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant="outline"
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(reference);
                  setCopied(true);
                } catch {
                  setError("Copy the training reference from the text below.");
                }
              }}
            >
              {copied ? "Copied" : "Copy training reference"}
            </Button>
            {account && branch && repo.access === "write" && !repo.archived && (
              <Button
                size="sm"
                variant="outline"
                disabled={reference.length > 30000}
                onClick={draft}
              >
                Draft dataset release tag
              </Button>
            )}
            <select
              className="max-w-full rounded-md border p-1.5"
              aria-label="Compare with revision"
              value={comparison}
              onChange={(e) => setComparison(e.target.value)}
            >
              <option value="">Quality checks · current split</option>
              {refs.refs
                .filter((ref) => (ref.peeled ?? ref.oid) !== rev)
                .map((ref) => (
                  <option key={ref.name} value={ref.peeled ?? ref.oid}>
                    Compare with {ref.name.replace(/^refs\/(heads|tags)\//, "")}
                  </option>
                ))}
            </select>
          </div>
          {error && <p role="alert">{error}</p>}
          <details>
            <summary className="cursor-pointer text-xs">
              Training reference · {rev.slice(0, 12)}
            </summary>
            <pre className="max-h-48 overflow-auto bg-muted p-2 text-xs">
              {reference}
            </pre>
          </details>
          <ProfileComparison
            before={comparison ? { repo, rev: comparison } : undefined}
            after={{ repo, rev }}
            split={split}
          />
        </div>
      )}
    </details>
  );
}
