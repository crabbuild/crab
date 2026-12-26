import { useEffect, useReducer } from "react";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import {
  createProject,
  mergedSample,
  progress,
  sampleCompare,
  useWalkthrough,
} from "./playground-progress";

export function PlaygroundTrail({ url }: { url: URL }) {
  const run = useWalkthrough();
  const [, refresh] = useReducer((value: number) => value + 1, 0);
  useEffect(() => {
    window.addEventListener("crab-playground-progress", refresh);
    return () =>
      window.removeEventListener("crab-playground-progress", refresh);
  }, []);
  if (!run) return null;
  const [, owner, name] = url.pathname.split("/");
  const root = repoHref({ owner: run.owner, name: "hello" });
  const personal = progress(run.id, "repository");
  const issue = progress(run.id, "issue");
  const pull = progress(run.id, "pull");
  const merged = progress(run.id, "merge");
  const survey = progress(run.id, "survey");
  let message;
  let next;
  if (
    url.pathname === "/-/repositories/new" &&
    url.searchParams.has("playground")
  ) {
    message = "Choose a name and keep Add README on to start with a file.";
  } else if (
    personal &&
    url.pathname === repoHref({ owner: "local", name: personal })
  ) {
    message =
      "Repository created. Return to Playground for Git commands and next steps.";
  } else if (owner === run.owner && name === "hello") {
    if (url.pathname === root + "/issues/new") {
      message =
        "An issue records a question or finding. Edit the example, then create the issue.";
    } else if (url.pathname === root + "/issues/" + issue && !merged) {
      message =
        "Observation saved. Compare the sample branch with main to propose a change.";
      if (!pull) next = <Link href={sampleCompare(root)}>Compare sample</Link>;
    } else if (url.pathname === root + "/compare/main...sample") {
      message =
        "A pull request proposes a change. Review the new Lagoon,4 row and create the request.";
    } else if (merged && pull && url.pathname === root + "/pull/" + pull) {
      message = "Merged into main. Look for Lagoon,4 in the morning counts.";
      next = <Link href={mergedSample(root, merged)}>See merged CSV</Link>;
    } else if (
      merged &&
      url.pathname === mergedSample(root, merged).split("#")[0]
    ) {
      message =
        "Lagoon now has four morning sightings. Ready to start your own project?";
      if (!personal) next = <Link href={createProject}>Start with README</Link>;
    } else if (pull && url.pathname === root + "/pull/" + pull) {
      message =
        "Review the diff. Merge and confirm to add the sample change to main. If closed, reopen it first.";
    } else message = "Explore the field notes and the changes behind them.";
  } else if (owner === run.owner && name === "datasets") {
    if (url.searchParams.get("config") === "expedition")
      message =
        url.searchParams.get("split") === "test"
          ? "How many test labels match the revised rule?"
          : "How many training rows lack a temperature?";
    else if (survey && !issue) {
      message = "Record the site with the most sightings.";
      next = <Link href={root + "/issues/new?playground=1"}>New issue</Link>;
    } else message = "Run the survey query to compare sightings across sites.";
  } else if (owner === run.owner && name === "gallery") {
    message =
      "How many more sightings did Harbour record than Reef? Full-day counts · Harbour 20, Reef 18, Lagoon 10.";
  } else if (owner === run.owner && name === "models") {
    message =
      "How many more cases did the revised model get right? Preview the weights stored with Git LFS, Git’s large file storage.";
  } else return null;
  return (
    <nav
      aria-label="Playground guide"
      className="flex flex-wrap items-center gap-x-4 gap-y-1 border-b bg-muted/50 px-4 py-2 text-sm [&_a]:font-medium [&_a]:underline [&_a]:underline-offset-4"
    >
      <Link href="/?tab=home">Back to Playground</Link>
      <span role="status" className="min-w-48 flex-1">
        {message}
      </span>
      {next}
    </nav>
  );
}
