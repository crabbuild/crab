import { useEffect, useState } from "react";
import {
  ArrowRight,
  Check,
  Circle,
  Database,
  Image,
  Box,
  Settings2,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { useRequest, type Repository } from "@/lib/api";
import { formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { LearningPaths } from "./learning-paths";
import lagoon from "./lagoon.svg";
import { readProgress, storeProgress } from "./playground-progress";

export type PlaygroundInfo = {
  owner: string;
  project?: string;
  sample_bytes?: number;
  field_guide?: boolean;
  version: string;
  started_at: number;
  free_kib: number;
  used_kib: number;
};

type Work = {
  counts: { open: number; closed: number; merged: number };
  items: { number: number }[];
};

function Settings({ info }: { info: PlaygroundInfo }) {
  // Older snapshots lack project identity. Never guess which stack to stop.
  const project = info.project;
  const known =
    typeof project === "string" && /^[a-z0-9][a-z0-9_-]*$/.test(project);
  return (
    <details className="min-w-0 border-t pt-3 text-sm">
      <summary className="cursor-pointer font-medium">
        <Settings2 className="mx-1 inline size-4" aria-hidden="true" />
        Playground settings
      </summary>
      <div className="mt-3 space-y-3">
        <p>{info.version} · Server and catalog available</p>
        <p>
          Docker filesystem at{" "}
          {new Date(info.started_at * 1000).toLocaleString()} ·{" "}
          {formatBytes(info.used_kib * 1024)} used ·{" "}
          {formatBytes(info.free_kib * 1024)} free. Includes other Docker data.
        </p>
        <p>
          Replay creates four new repositories and starts a fresh guide. Your
          previous repositories and changes stay intact.{" "}
          {info.sample_bytes
            ? `The sample files total ${formatBytes(info.sample_bytes)}, plus history and metadata. `
            : null}
          Refresh after replay.
        </p>
        {known ? (
          <>
            <p>
              Run in a terminal for Compose project <strong>{project}</strong>.
            </p>
            {[
              ["Check server and storage health", "ps --all"],
              [
                "Follow startup and service logs",
                "logs --tail 30 server rustfs",
              ],
              [
                "Check GitHub for newer alphas",
                "exec server bash /etc/crab/demo.sh check",
              ],
              [
                "Replay with four new repositories and keep all existing work",
                "exec server bash /etc/crab/demo.sh replay",
              ],
              ["Stop the stack and keep the data", "down"],
            ].map(([label, cmd]) => (
              <div key={cmd}>
                <p>{label}</p>
                <code className="mt-1 block rounded-md bg-muted p-2 text-xs break-all select-all">
                  docker compose -p {project} {cmd}
                </code>
              </div>
            ))}
          </>
        ) : (
          <p>
            Project unavailable. Run <code>docker compose ls</code> and match
            the local port before managing this stack.
          </p>
        )}
        <p>
          To upgrade, repeat your rolling launch command with the same project
          and port. A versioned tag keeps your current release.
        </p>
      </div>
    </details>
  );
}

export function Playground({
  info,
  hello,
  datasets,
  samples,
  personal,
}: {
  info: PlaygroundInfo;
  hello: Repository;
  datasets: Repository;
  samples: Repository[];
  personal?: Repository;
}) {
  const root = repoHref(hello);
  const key = "crab.playground." + hello.id;
  const [dismissed, setDismissed] = useState(
    () => readProgress(key) === "hidden",
  );
  const issues = useRequest<Work>(
    dismissed ? null : `/api/repos${root}/issues?limit=1`,
    hello.id,
  );
  const pulls = useRequest<Work>(
    dismissed ? null : `/api/repos${root}/pulls?limit=1`,
    hello.id,
  );
  const studioKey = "crab.playground.studio." + datasets.id;
  useEffect(() => {
    if (!readProgress(studioKey)) storeProgress(studioKey, "ready");
  }, [studioKey]);
  const survey = repoHref(datasets, {
    view: "datasets",
    rev: "main",
    panel: "sql",
    sql: "SELECT site, SUM(sightings) AS total FROM data GROUP BY site ORDER BY site",
  });
  const openPull = pulls.data?.items[0];
  const merged = Boolean(pulls.data?.counts.merged);
  const showPulls = merged || !pulls.data;
  const steps = [
    {
      title: "Start the local server",
      done: true,
      href: root,
      label: hello.owner + "/hello",
    },
    {
      title: "Explore six survey rows in Data Studio",
      done: readProgress(studioKey) === "opened",
      href: survey,
      label: "Open survey",
    },
    {
      title: "Record an observation as an issue",
      done: Boolean(
        issues.data && issues.data.counts.open + issues.data.counts.closed > 0,
      ),
      href: root + "/issues/new",
      label: "New issue",
    },
    {
      title: "Merge a pull request",
      done: merged,
      href: showPulls
        ? root + "/pulls"
        : openPull
          ? root + "/pull/" + openPull.number
          : root + "/compare/main...sample",
      label: showPulls
        ? "View pulls"
        : openPull
          ? "Review changes"
          : "Compare sample",
    },
    {
      title: "Create a repository of your own",
      done: !!personal,
      href: personal ? repoHref(personal) : "/-/repositories/new?readme=1",
      label: personal ? personal.name : "Start with README",
    },
  ];
  const completed = steps.filter((step) => step.done).length;
  const next = steps.find((step) => !step.done);
  function toggle() {
    storeProgress(key, dismissed ? "shown" : "hidden");
    setDismissed(!dismissed);
  }
  return (
    <section
      aria-label="Crab Playground"
      className="min-w-0 space-y-4 rounded-xl border bg-card p-4 text-sm sm:p-5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-3">
          {!dismissed && (
            <img
              src={lagoon}
              width="78"
              height="44"
              className="hidden rounded-lg sm:block"
              alt=""
            />
          )}
          <div>
            <h2 className="text-lg font-semibold tracking-tight">
              Crab Playground
            </h2>
            {!dismissed && (
              <p className="hidden text-muted-foreground sm:block">
                {info.field_guide
                  ? "Blue Planet · Follow a shore survey from field notes to model review."
                  : "Explore a shore survey, review a change and start your own project."}
              </p>
            )}
          </div>
        </div>
        <Button size="sm" variant="ghost" onClick={toggle}>
          {dismissed ? "Show walkthrough" : "Skip walkthrough"}
        </Button>
      </div>
      <p className="text-muted-foreground">
        This server trusts local requests. Keep it on loopback and use test
        data.
      </p>
      {!dismissed && (
        <LearningPaths
          enabled={info.field_guide}
          hello={hello}
          datasets={datasets}
          samples={samples}
          complete={!next && !issues.error && !pulls.error}
        >
          <div className="flex items-center gap-3" role="status">
            <span className="font-medium">
              {completed} of {steps.length} complete
            </span>
            <div aria-hidden="true" className="flex flex-1 gap-1">
              {steps.map((s) => (
                <div
                  key={s.title}
                  className={
                    s.done
                      ? "h-1.5 flex-1 rounded-full bg-(--success)"
                      : "h-1.5 flex-1 rounded-full bg-muted"
                  }
                />
              ))}
            </div>
          </div>
          <ol className="divide-y">
            {steps.map((step) => (
              <li
                key={step.title}
                className="flex flex-col items-start gap-2 py-3 sm:flex-row sm:items-center sm:justify-between"
              >
                <div className="flex min-w-0 items-center gap-2">
                  {step.done ? (
                    <Check
                      className="size-4 shrink-0 text-(--success)"
                      aria-label="Complete"
                    />
                  ) : (
                    <Circle
                      className="size-4 shrink-0 text-muted-foreground"
                      aria-label="Remaining"
                    />
                  )}
                  {step.title}
                </div>
                <Button
                  asChild
                  size="sm"
                  variant={step === next ? "default" : "outline"}
                  className="ml-6 max-w-[calc(100%-1.5rem)] sm:ml-0 sm:max-w-1/2"
                >
                  <Link href={step.href}>
                    <span className="truncate">{step.label}</span>
                    {step === next && <ArrowRight aria-hidden="true" />}
                  </Link>
                </Button>
              </li>
            ))}
          </ol>
          {issues.error || pulls.error ? (
            <p role="alert">
              Could not refresh activity.{" "}
              <button
                className="underline"
                onClick={() => {
                  issues.retry();
                  pulls.retry();
                }}
              >
                Retry
              </button>
            </p>
          ) : (
            !next && (
              <p role="status" className="font-medium">
                Walkthrough complete. Your work stays here after a restart.
              </p>
            )
          )}
          <p>
            Try your own change.{" "}
            <Link
              className="font-medium underline"
              href={root + "/edit/main/README.md"}
            >
              Edit the README
            </Link>
            , enter a commit message and select{" "}
            <strong>Create a new branch</strong> to start a pull request.
          </p>
          <div className="grid gap-2 sm:grid-cols-3">
            {[
              {
                name: "datasets",
                label: "Survey",
                caption: "CSV and Parquet",
                icon: Database,
              },
              {
                name: "models",
                label: "Model weights",
                caption: "Git LFS",
                icon: Box,
              },
              {
                name: "gallery",
                label: "Illustration",
                caption: "Visual history",
                icon: Image,
              },
            ]
              .filter(({ name }) => samples.some((repo) => repo.name === name))
              .map(({ name, label, caption, icon: Icon }) => (
                <Link
                  key={name}
                  href={`/${hello.owner}/${name}`}
                  className="rounded-lg border p-3 hover:bg-muted"
                >
                  <Icon
                    aria-hidden="true"
                    className="mb-2 size-4 text-muted-foreground"
                  />
                  <strong className="block font-medium">{label}</strong>
                  <span className="text-xs text-muted-foreground">
                    {caption}
                  </span>
                </Link>
              ))}
          </div>
        </LearningPaths>
      )}
      <Settings info={info} />
    </section>
  );
}
