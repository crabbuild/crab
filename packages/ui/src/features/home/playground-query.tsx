import { useState } from "react";
import { Link } from "@/components/navigation/link";
import type { TableData } from "@/features/repository/files/previews/model";
import {
  modelSql,
  qualitySql,
  surveySql,
  recordStep,
  useWalkthrough,
} from "./playground-progress";

function scrollToQuery(node: HTMLDivElement | null) {
  if (node && window.matchMedia("(max-width: 640px)").matches)
    node.scrollIntoView({ block: "start" });
}

export function usePlaygroundQuery(
  repository: string,
  view: { config: string; split: string } | undefined,
  initialSql?: string,
) {
  const run = useWalkthrough();
  const survey =
    (view?.config === "survey" || view?.config === "default") &&
    view.split === "train" &&
    initialSql === surveySql;
  const expedition =
    view?.config === "expedition" &&
    ((view.split === "train" && initialSql === qualitySql) ||
      (view.split === "test" && initialSql === modelSql));
  const guided = run?.datasets === repository && (survey || expedition);
  const [answer, setAnswer] = useState<TableData | null>();
  if (!guided) return;
  function onResult(sql: string, data: TableData) {
    const matched =
      sql.trim() === initialSql &&
      (survey
        ? data.rows.length === 3 &&
          Object.entries({ Harbour: 20, Reef: 18, Lagoon: 10 }).every(
            ([name, total]) =>
              data.rows.some(
                ([site, count]) => site === name && Number(count) === total,
              ),
          )
        : data.rows.length === 1);
    setAnswer(matched ? data : null);
    if (run && matched && survey) recordStep(run, "survey", "done");
  }
  return {
    onResult,
    prompt: (
      <div
        ref={scrollToQuery}
        className="scroll-mt-20 space-y-2 bg-muted/50 p-3 text-sm"
      >
        <p className="font-medium">
          {survey
            ? "Which site recorded the most sightings?"
            : initialSql === qualitySql
              ? "How many training rows lack a temperature?"
              : "How many test labels match the revised rule?"}
        </p>
        <p>
          Review the SQL below and select <strong>Run query</strong>. DuckDB
          runs it in your browser.{" "}
          {survey
            ? "SUM adds morning and evening sightings for each site."
            : initialSql === qualitySql
              ? "Subtract recorded temperatures from all visits. Read the missing column."
              : "Compare shell and claw measurements with the known labels. Read the correct count."}
        </p>
        <div role="status">
          {answer === null ? (
            <p>
              To finish this task, reopen the original query from Playground and
              run it unchanged.
            </p>
          ) : (
            answer &&
            (survey ? (
              <figure>
                <figcaption className="mb-1 font-medium">
                  Full-day sightings · Harbour leads
                </figcaption>
                {answer.rows.map(([site, total]) => (
                  <div
                    key={String(site)}
                    className="flex items-center gap-3 tabular-nums"
                  >
                    <span className="w-16">{String(site)}</span>
                    <progress
                      aria-hidden="true"
                      className="min-w-0 flex-1 accent-primary"
                      max={20}
                      value={Number(total)}
                    />
                    {String(total)}
                  </div>
                ))}
              </figure>
            ) : (
              <p>
                Result · {String(answer.rows[0].at(-1))}{" "}
                {initialSql === qualitySql
                  ? "missing temperatures"
                  : "correct predictions"}
                . Return to Playground to check your count.
              </p>
            ))
          )}
        </div>
        {answer && (
          <Link className="font-medium underline" href="/?tab=home">
            {survey ? "Continue your walkthrough" : "Check your answer"}
          </Link>
        )}
      </div>
    ),
  };
}
