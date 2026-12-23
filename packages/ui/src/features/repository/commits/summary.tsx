import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { UserAvatar } from "@/components/ui/user-avatar";
import type { Commit, Repository } from "@/lib/api";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { CheckIcon, CopyIcon, FileCodeIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

export function CommitSummary({
  value,
  repo,
}: {
  value: Commit;
  repo?: Pick<Repository, "owner" | "name">;
}) {
  const [subject, ...lines] = value.message.split("\n");
  const body = lines.join("\n").trim();
  const [copied, setCopied] = useState(false);
  const parents = value.parents.map(
    (parent): ReactNode =>
      repo ? (
        <Link
          key={parent}
          className="oid"
          href={repoHref(repo, { view: "commit", rev: parent })}
          title={parent}
        >
          {short(parent)}
        </Link>
      ) : (
        <code key={parent} className="oid" title={parent}>
          {short(parent)}
        </code>
      ),
  );
  return (
    <section className="commit-summary" aria-labelledby="commit-summary-title">
      <header className="commit-summary-header">
        <h2 id="commit-summary-title">
          Commit <code title={value.oid}>{short(value.oid)}</code>
        </h2>
        {repo && (
          <Button asChild variant="outline" size="sm">
            <Link href={repoHref(repo, { rev: value.oid })}>
              <FileCodeIcon data-icon="inline-start" aria-hidden="true" />
              Browse files
            </Link>
          </Button>
        )}
      </header>
      <p className="commit-summary-byline">
        <UserAvatar name={value.author} size={20} />
        <strong>{value.author}</strong> committed{" "}
        <RelativeTime value={value.author_seconds * 1000} />
      </p>
      <div className="commit-summary-box">
        <div className="commit-summary-message">
          <h3>{subject || "Untitled commit"}</h3>
          {body && <pre className="commit-message">{body}</pre>}
        </div>
        <div className="commit-summary-meta">
          <span>
            {parents.length === 0
              ? "No parents"
              : `${parents.length} ${parents.length === 1 ? "parent" : "parents"} `}
            {parents.flatMap((node, index) =>
              index ? [<span key={`plus-${index}`}> + </span>, node] : [node],
            )}
          </span>
          <span className="commit-summary-oid">
            commit <code title={value.oid}>{short(value.oid)}</code>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label="Copy full commit SHA"
              title={copied ? "Copied" : "Copy full SHA"}
              onClick={async () => {
                try {
                  await navigator.clipboard?.writeText(value.oid);
                  setCopied(true);
                  window.setTimeout(() => setCopied(false), 2000);
                } catch {
                  // Clipboard may be unavailable outside secure contexts.
                }
              }}
            >
              {copied ? (
                <CheckIcon aria-hidden="true" />
              ) : (
                <CopyIcon aria-hidden="true" />
              )}
            </Button>
          </span>
        </div>
      </div>
    </section>
  );
}
