import { ContextActions } from "../components/AgentComposer";
import { diffSnapshot } from "../lib/agent-diff";
import { rememberSelection } from "../lib/terminal-context";
import type { SelectedLineRange } from "@pierre/diffs";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { FileMinus, GitCompareArrows, Loader2 } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  CommentGutter,
  type CommentsByLine,
  type DiffComment,
} from "../components/CommentGutter";
import { DatasetDiff } from "../components/DatasetDiff";
import { LargeFileDiffView } from "../components/LargeFileDiffView";
import { NotebookDiffView } from "../components/NotebookDiffView";
import { extractPatchLines, PatchMinimap } from "../components/PatchMinimap";
import { SafePatchDiff } from "../components/SafePatchDiff";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import {
  fileDiffCancellable,
  isCancelledError,
  type DiffVersion,
  type FileComparison,
} from "../ipc";
import { diffOptions } from "../lib/diffTheme";
import { useSetting } from "../settings";
import { OpenRepo } from "../state";

export type { CommentsByLine, DiffComment };

type Comparison = "working" | "unstaged" | "staged";

interface Props {
  hidePath?: boolean;
  contextRepoId?: string;
  diffStyle?: "unified" | "split";
  agentTarget?: string;
  onCompose?: () => void;
  annotations?: Map<number, React.ReactNode>;
  repo: OpenRepo;
  path: string;
  /** Optional A/B ref pair; `null` means working tree vs HEAD. */
  base?: string | null;
  head?: string | null;
  /** Optional map of line numbers to comment threads (forge-aware overlay). */
  commentsByLine?: CommentsByLine;
  /** Called when the user submits a new inline comment on a line. */
  onAddComment?: (line: number, body: string) => void;
}

function revisionLabel(ref: string) {
  return /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/i.test(ref)
    ? <code title={ref} aria-label={ref}>{ref.slice(0, 8)}</code>
    : ref;
}

function DiffHeader({
  action,
  path,
  badge,
  base,
  head,
  comparison,
  onComparisonChange,
  hidePath,
}: {
  hidePath?: boolean;
  path: string;
  badge: React.ReactNode;
  action?: React.ReactNode;
  comparison?: Comparison;
  onComparisonChange?: (value: Comparison) => void;
  base?: string | null;
  head?: string | null;
}) {
  return (
    <div className={`flex shrink-0 items-center border-b border-border bg-card text-[11px] text-muted-foreground ${hidePath ? "flex-wrap gap-1 px-2 py-1" : "gap-3 px-3 py-1.5"}`}>
      {!hidePath && <>
        <GitCompareArrows size={13} className="text-primary" />
        <span className="min-w-0 truncate font-mono text-foreground" title={path}>{path}</span>
      </>}
      {typeof badge === "string" ? <span className="chip text-[9px]">{badge}</span> : badge}
      {action}
      <span className="ml-auto">
        {onComparisonChange && comparison ? (
          <Select
            value={":" + String(comparison)}
            onValueChange={(selectedValue) => {
              const value = selectedValue.slice(1);
              return onComparisonChange(value as Comparison);
            }}
          >
            <SelectTrigger
              aria-label="Compare file versions"
              className="rounded border border-border bg-card px-2 py-1 text-foreground"
            >
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                <SelectItem value={":" + String("working")}>
                  HEAD → Working tree
                </SelectItem>
                <SelectItem value={":" + String("unstaged")}>
                  Index → Working tree
                </SelectItem>
                <SelectItem value={":" + String("staged")}>
                  HEAD → Index
                </SelectItem>
              </SelectGroup>
            </SelectContent>
          </Select>
        ) : base || head ? (
          <>
            {revisionLabel(base ?? (head ? "Empty tree" : "HEAD"))} …{" "}
            {revisionLabel(head ?? "(working tree)")}
          </>
        ) : (
          "Working tree vs HEAD"
        )}
      </span>
    </div>
  );
}

/** Compare selected versions through one cancellable capture operation. */
export function DiffView({ repo, hidePath, diffStyle, agentTarget, onCompose, contextRepoId, annotations, path, base, head, commentsByLine, onAddComment }: Props) {
  const [result, setResult] = useState<FileComparison | null>(null);
  const patch = result?.kind === "git" ? result.patch : null;
  const stats = useMemo(() => {
    if (!diffStyle || !patch) return;
    const lines = extractPatchLines(patch);
    let added = 0, deleted = 0;
    for (const line of lines) {
      if (line.kind === "add") added++;
      if (line.kind === "del") deleted++;
    }
    return { added, deleted, length: lines.length };
  }, [patch, diffStyle]);
  const largeFileDiff = result?.kind === "large_file" ? result : null;
  const notebook = result?.kind === "notebook" ? result : null;
  const [err, setErr] = useState<string | null>(null);
  const [refreshKey, setRefreshKey] = useState(0);
  const [stopped, setStopped] = useState(false);
  const cancelRef = useRef<(() => void) | null>(null);
  const range = useRef<SelectedLineRange | null>(null);
  const [comparison, setComparison] = useState<Comparison>("working");
  const minimap = useSetting("editorMinimap");
  const effective = useEffectiveTheme();
  const scrollRef = useRef<HTMLDivElement>(null);

  const handleRefresh = useCallback(() => {
    setRefreshKey((k) => k + 1);
  }, []);

  const before: DiffVersion = base ? { kind: "revision", rev: base }
        : head ? { kind: "empty" } : comparison === "unstaged" ? { kind: "index" } : { kind: "revision", rev: "HEAD" };
  const after: DiffVersion = head ? { kind: "revision", rev: head } : comparison === "staged" ? { kind: "index" } : { kind: "working" };

  useEffect(() => {
    range.current = null;
    let cancelFn: (() => void) | null = null;
    let cancelled = false;
    setResult(null);
    setErr(null);
    setStopped(false);
    if (!repo.native_session_id) return;
    const native_session_id = repo.native_session_id;
    cancelRef.current = () => { cancelled = true; cancelFn?.(); setStopped(true); };

    const attempt = async () => {
      const { promise, cancel } = fileDiffCancellable(repo.repo_id, path, { native_session_id, before, after });
      cancelFn = cancel;
      try {
        const r = await promise;
        if (!cancelled) {
          setResult(r);
        }
      } catch (e) {
        if (!cancelled && !isCancelledError(e)) {
          setErr(e instanceof Error ? e.message : String(e));
        }
      }
    };
    void attempt();
    return () => {
      cancelled = true;
      cancelFn?.();
      cancelRef.current = null;
    };
  }, [repo.repo_id, repo.native_session_id, path, base, head, comparison, refreshKey]);

  const hasComments =
    commentsByLine != null && Object.keys(commentsByLine).length > 0;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      <DiffHeader hidePath={hidePath}
        action={result && <>
          <ContextActions onCompose={onCompose} target={agentTarget} label={agentTarget ? "Follow up" : "Ask Agent"}
            source={() => patch ? { ...diffSnapshot(path, patch, base || head ? (base ?? "Empty") + "…" + (head ?? "Working") : comparison,
              range.current), repository: repo.label } : { label: path, path, text: JSON.stringify({ base, head, kind: result.kind, largeFileDiff }) }}
            task={largeFileDiff ? "largeFile" : "diff"} prepare={() => {
          const lines = range.current;
          rememberSelection(contextRepoId ?? repo.repo_id, { diff: { path, base, head, worktree: repo.path,
            comparison: largeFileDiff ? "large-file" : head ? "revisions" : comparison,
            start: lines?.start, end: lines?.end, side: lines?.side, endSide: lines?.endSide } });
        }} /></>}
        path={path}
        badge={
          stats && stats.length ? <span className="shrink-0 font-mono text-xs">
            <span className="text-success">+{stats.added}</span>{" "}<span className="text-destructive">−{stats.deleted}</span>
          </span> : result?.kind === "large_file"
            ? "large file"
            : (result?.kind ?? "diff")
        }
        base={base}
        head={head}
        comparison={comparison}
        onComparisonChange={!base && !head ? setComparison : undefined}
      />
      <div className="flex min-h-0 flex-1">
        <div ref={scrollRef} className="min-h-0 flex-1 overflow-auto">
          <DatasetDiff key={refreshKey} repo={repo} path={path} before={before} after={after} />
          {err && (
            <div role="alert" className="m-4 rounded border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
              {err}
              <Button variant="outline" className="ml-2" onClick={handleRefresh}>
                Retry comparison
              </Button>
            </div>
          )}
          {!repo.native_session_id && (
            <p role="status" className="p-4 text-sm text-muted-foreground">
              Waiting for repository recovery…
            </p>
          )}
          {repo.native_session_id && !err && result == null && (
            <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
              {stopped ? (
                <>
                  Comparison cancelled.{" "}
                  <Button variant="outline" onClick={handleRefresh}>
                    Retry comparison
                  </Button>
                </>
              ) : (
                <>
                  <Loader2 size={14} className="animate-spin" /> Running diff…{" "}
                  <Button variant="outline" onClick={() => cancelRef.current?.()}>
                    Cancel comparison
                  </Button>
                </>
              )}
            </div>
          )}
          {!err && largeFileDiff && (
            <LargeFileDiffView data={largeFileDiff} repoId={head ? undefined : repo.repo_id} onRefresh={handleRefresh} />
          )}
          {!err && notebook && (
            <NotebookDiffView data={notebook} onRefresh={handleRefresh} />
          )}
          {!err && !largeFileDiff && patch != null && patch.trim().length === 0 && (
              <div className="flex h-full items-center justify-center gap-2 text-sm text-muted-foreground">
                <FileMinus size={14} /> No changes for this file.
              </div>
            )}
          {!err && !largeFileDiff && patch != null && patch.trim().length > 0 && (
            <SafePatchDiff
              patch={patch}
              className="gx-patch-diff"
              lineAnnotations={comparison === "working" && annotations ? Array.from(annotations.keys(), lineNumber => ({
                side: "additions" as const, lineNumber, metadata: null,
              })) : undefined}
              renderAnnotation={annotations ? item => annotations.get(item.lineNumber) : undefined}
              options={{ ...diffOptions(effective),
                ...(diffStyle && { diffStyle, disableFileHeader: true, overflow: "wrap" as const }),
                enableLineSelection: true, onLineSelected: lines => { range.current = lines; } }}
            />
          )}
          {result?.kind === "git" && (hasComments || onAddComment) && (
            <CommentGutter
              commentsByLine={commentsByLine ?? {}}
              onAddComment={onAddComment}
            />
          )}
        </div>
        {minimap && (!stats || stats.length > 40) && !largeFileDiff && patch != null && patch.trim().length > 0 && (
          <PatchMinimap patch={patch} scrollContainer={scrollRef.current} />
        )}
      </div>
    </div>
  );
}
