import { createContext, lazy, Suspense, useContext, useState } from "react";
import { CirclePlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { Repository } from "@/lib/api";
import type { CodeThemes } from "@/lib/code-theme";
import { repoHref } from "@/lib/repository-route";

const CreateIssueModal = lazy(async () => ({
  default: (await import("./create-modal")).CreateIssueModal,
}));

export const IssueSource = createContext<{
  repo: Repository;
  csrf: string;
  codeTheme: { theme: "light" | "dark"; codeThemes: CodeThemes };
} | null>(null);

type Source =
  | { commit: string; config?: string; split?: string; file?: string }
  | {
      run: string;
      attempt: number;
      artifact?: { name: string; sha256: string };
    };

export function ReportIssue(source: Source) {
  const context = useContext(IssueSource);
  const [body, setBody] = useState("");
  if (!context) return null;
  const artifact = "run" in source ? source.artifact : undefined;
  const label = artifact
    ? "artifact"
    : "run" in source
      ? "workflow run"
      : "dataset";
  function start() {
    if (!context) return;
    const { repo } = context;
    // Pin only the source. Never carry query text, filters, logs or signed
    // download URLs from the current page into a shared issue.
    const href =
      "run" in source
        ? repoHref(repo, {
            view: "actions",
            run: source.run,
            attempt: String(source.attempt),
            repository_id: repo.id,
          })
        : repoHref(repo, {
            view: "datasets",
            rev: source.commit,
            config: source.config,
            split: source.split,
            mode: source.file ? "files" : undefined,
            file: source.file,
            repository_id: repo.id,
          });
    const digest = artifact ? "\n\nSHA-256 `" + artifact.sha256 + "`" : "";
    setBody(
      `[View ${label === "artifact" ? "artifact run" : label}](<${href}>)${digest}\n\n`,
    );
  }
  return (
    <>
      <Button
        variant="outline"
        size={artifact ? "icon-sm" : "sm"}
        onClick={start}
        aria-label={`New issue for ${artifact?.name ?? label}`}
        title={`New issue for ${artifact?.name ?? label}`}
      >
        <CirclePlus />
        {!artifact && "New issue"}
      </Button>
      {body && (
        <Suspense fallback={<span role="status">Opening editor…</span>}>
          <CreateIssueModal
            {...context}
            initialBody={body}
            onClose={() => setBody("")}
          />
        </Suspense>
      )}
    </>
  );
}
