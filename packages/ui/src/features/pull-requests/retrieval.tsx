import { Link } from "@/components/navigation/link";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { short } from "@/lib/format";

type Hit = [rank: number, row: number] | null;
type Evidence = {
  repository: string;
  config: string;
  split: string;
  base: string;
  candidate: string;
  k: number;
  policy_sha256: string;
  release?: { action: "promote" | "rollback"; source: string; tree: string };
  queries: {
    id: string;
    slice: string;
    scores: [number, number];
    hits: [Hit, Hit];
  }[];
};

function bounded(value: number, limit: number) {
  return Number.isInteger(value) && value >= 0 && value <= limit;
}

function parse(log: string, repository: string, head: string) {
  try {
    const report: Evidence = JSON.parse(log);
    if (
      report.repository !== repository ||
      report.candidate !== head ||
      typeof report.base !== "string" ||
      !/^[a-f0-9]{40}$/.test(report.base) ||
      !/^[a-f0-9]{64}$/.test(report.policy_sha256) ||
      (report.release !== undefined &&
        (!["promote", "rollback"].includes(report.release.action) ||
          !/^[a-f0-9]{40}$/.test(report.release.source) ||
          !/^[a-f0-9]{40}$/.test(report.release.tree))) ||
      typeof report.config !== "string" ||
      typeof report.split !== "string" ||
      !bounded(report.k, 100) ||
      !report.k ||
      !Array.isArray(report.queries) ||
      !report.queries.length ||
      report.queries.length > 32 ||
      !report.queries.every(
        (query) =>
          typeof query.id === "string" &&
          typeof query.slice === "string" &&
          Array.isArray(query.scores) &&
          query.scores.length === 2 &&
          query.scores.every((score) => bounded(score, 1_000_000)) &&
          Array.isArray(query.hits) &&
          query.hits.length === 2 &&
          query.hits.every(
            (hit) =>
              hit === null ||
              (Array.isArray(hit) &&
                hit.length === 2 &&
                bounded(hit[0], report.k) &&
                hit[0] > 0 &&
                bounded(hit[1], 16_383)),
          ),
      )
    )
      return;
    return report;
  } catch {
    return;
  }
}

export function RetrievalComparison({
  repo,
  head,
  log,
}: {
  repo: Repository;
  head: string;
  log: string;
}) {
  const report = parse(log, repo.id, head);
  if (!report)
    return (
      <p role="alert">Retrieval evidence unavailable for this revision.</p>
    );
  const { base, candidate, config, split, queries, k } = report;
  function hitLink(hit: Hit, rev: string, label: string) {
    if (!hit)
      return <span className="text-muted-foreground">No relevant hit</span>;
    const [rank, index] = hit;
    const href = repoHref(repo, {
      view: "datasets",
      repository_id: repo.id,
      rev,
      config,
      split,
      row: String(index + 1),
    });
    return (
      <Link
        className="underline"
        href={href}
        aria-label={`${label} at rank ${rank}, row ${index + 1}`}
      >
        Rank {rank} · Row {index + 1}
      </Link>
    );
  }
  return (
    <div className="overflow-x-auto p-3">
      <div className="mb-2 flex flex-wrap gap-2 text-xs">
        {report.release && (
          <strong>
            {report.release.action === "rollback" ? "Restore" : "Promote"}{" "}
            <code title={report.release.source}>
              {short(report.release.source)}
            </code>
            {" · "}tree{" "}
            <code title={report.release.tree}>
              {short(report.release.tree)}
            </code>
          </strong>
        )}
        <span>
          Suite SHA-256{" "}
          <code title={report.policy_sha256}>
            {report.policy_sha256.slice(0, 12)}
          </code>
        </span>
      </div>
      <table className="w-full text-left text-sm [&_td]:p-2 [&_th]:p-2">
        <caption className="pb-2 text-left font-medium">
          First relevant result · {config} / {split}
        </caption>
        <thead>
          <tr>
            <th>Slice</th>
            <th>Query</th>
            <th>Base {short(base)}</th>
            <th>Candidate {short(candidate)}</th>
            <th>nDCG@{k}</th>
          </tr>
        </thead>
        <tbody>
          {queries.map(({ id, slice, hits, scores }) => (
            <tr key={id} className="border-t">
              <td>{slice}</td>
              <th scope="row">{id}</th>
              <td>{hitLink(hits[0], base, `${id} base`)}</td>
              <td>{hitLink(hits[1], candidate, `${id} candidate`)}</td>
              <td className="tabular-nums">
                {scores[0] / 1_000_000} → {scores[1] / 1_000_000}
                {scores[1] < scores[0] && (
                  <strong className="ml-2 text-destructive">Regressed</strong>
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
