import type { ReactNode } from "react";
import { useEffect } from "react";
import { Result } from "@/components/request/result";
import { endpoint, useRequest, type Changes, type Repository } from "@/lib/api";
import { type CodeThemes } from "@/lib/code-theme";
import type { DiffReviewState } from "./model";
import { ChangeWorkspace } from "./workspace";

export function usePullComparison(
  repo: Pick<Repository, "id" | "owner" | "name">,
  base: string,
  head: string,
  upstream?: string,
  savedComparison?: string,
) {
  return useRequest<Changes & { base: string; base_tip: string }>(
    savedComparison
      ? endpoint(repo, savedComparison)
      : base && head
        ? endpoint(repo, "changes", {
            rev: head,
            base,
            merge_base: "true",
            upstream,
          })
        : null,
    repo.id,
  );
}

export function ChangeComparison({
  state,
  repo,
  rev,
  base,
  theme,
  codeThemes,
  sticky = false,
  fullScreen = false,
  reviewControls,
  idPrefix,
  review,
  fileAction,
  sidePanel,
  onCount,
}: {
  state: ReturnType<typeof useRequest<Changes>>;
  repo: Pick<Repository, "owner" | "name">;
  rev: string;
  base?: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  sticky?: boolean;
  fullScreen?: boolean;
  reviewControls?: ReactNode;
  idPrefix?: string;
  review?: DiffReviewState;
  fileAction?: string;
  sidePanel?: ReactNode;
  onCount?: (count: number) => void;
}) {
  const count = state.data?.changes.length;
  useEffect(() => {
    if (count !== undefined) onCount?.(count);
  }, [count, onCount]);
  return (
    <Result state={state}>
      {(value) => (
        <ChangeWorkspace
          key={`${review?.preferenceScope ?? "comparison"}:${value.base ?? "root"}:${value.commit}`}
          changes={value.changes}
          repo={repo}
          rev={rev}
          base={base}
          theme={theme}
          codeThemes={codeThemes}
          sticky={sticky}
          fullScreen={fullScreen}
          reviewControls={reviewControls}
          idPrefix={idPrefix}
          review={review}
          fileAction={fileAction}
          sidePanel={sidePanel}
        />
      )}
    </Result>
  );
}
