import { Link } from "@/components/navigation/link";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { Ready } from "./profile";

type Repo = Pick<Repository, "owner" | "name" | "id">;
type Answer<T> = {
  commit: string;
  base: string | null;
  config: string;
  split: string;
  keys: string[];
  rows: number;
  result: T;
};
export const serverRows = 250_000;
export function useServerReview<T>(
  repo: Repo,
  data: Pick<Ready, "config" | "split" | "commit" | "rows">,
  keys: string[],
  enabled: boolean,
  base?: string,
  detailed = false,
) {
  const { config, split, commit: rev } = data;
  const fields = JSON.stringify(keys);
  const state = useRequest<Answer<T>>(
    enabled
      ? endpoint(repo, "datasets/review", {
          rev,
          base,
          config,
          split,
          keys: fields,
          detailed: detailed ? "true" : undefined,
        })
      : null,
    repo.id,
  );
  const response = state.data;
  if (!enabled) return {};
  if (state.error) return { error: state.error };
  if (!response) return {};
  if (
    response.commit !== rev ||
    response.base !== (base ?? null) ||
    response.config !== config ||
    response.split !== split ||
    response.rows !== data.rows ||
    JSON.stringify(response.keys) !== fields ||
    !response.result
  )
    return {
      error: "The review does not match the pinned split. Reload and retry.",
    };
  return { result: response.result };
}

type Summary = {
  base_rows: number;
  counts: {
    added: number;
    removed: number;
    modified: number;
    unchanged: number;
  };
  examples: { kind: string; base?: number; head?: number }[];
};
export function ServerComparison({
  repo,
  left,
  right,
  keys,
}: {
  repo: Repo;
  left: Ready;
  right: Ready;
  keys: string[];
}) {
  const { result, error } = useServerReview<Summary>(
    repo,
    right,
    keys,
    true,
    left.commit,
  );
  if (error) return <p role="alert">{error}</p>;
  if (!result)
    return <p role="status">Comparing both revisions on the server…</p>;
  const { counts: c, examples } = result;
  if (
    result.base_rows !== left.rows ||
    !c ||
    !Object.values(c).every((n) => Number.isSafeInteger(n) && n >= 0) ||
    c.modified + c.unchanged + c.added !== right.rows ||
    c.modified + c.unchanged + c.removed !== left.rows ||
    !Array.isArray(examples)
  )
    return (
      <p role="alert">Incomplete comparison. Check both pinned profiles.</p>
    );
  const link = (profile: Ready, n: number, label: string) => (
    <Link
      className="underline"
      href={repoHref(repo, {
        view: "datasets",
        repository_id: repo.id,
        rev: profile.commit,
        config: profile.config,
        split: profile.split,
        row: String(n),
      })}
    >
      {label} row {n}
    </Link>
  );
  return (
    <>
      <p role="status">
        {c.added} added · {c.removed} removed · {c.modified} modified ·{" "}
        {c.unchanged} unchanged
      </p>
      {!!examples.length && (
        <div>
          <p className="text-xs text-muted-foreground">
            Complete counts · {examples.length} examples shown
          </p>
          <ul className="max-h-72 overflow-auto divide-y">
            {examples.map((e, i) => (
              <li key={i} className="flex flex-wrap gap-2 py-2">
                <strong>{e.kind}</strong>
                {e.base && link(left, e.base, "Base")}
                {e.head && link(right, e.head, "Head")}
              </li>
            ))}
          </ul>
        </div>
      )}
    </>
  );
}
