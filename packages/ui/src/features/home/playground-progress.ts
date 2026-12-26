import { useContext, useSyncExternalStore } from "react";
import { RequestIdentity } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";

// Completion belongs to this browser and this seed, never the entire catalog.
const temporary = new Map<string, string>();
export function readProgress(key: string) {
  if (temporary.has(key)) return temporary.get(key)!;
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function storeProgress(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
    temporary.delete(key);
  } catch {
    temporary.set(key, value);
  }
}

function subscribe(refresh: () => void) {
  window.addEventListener("storage", refresh);
  window.addEventListener("crab-playground-progress", refresh);
  return () => {
    window.removeEventListener("storage", refresh);
    window.removeEventListener("crab-playground-progress", refresh);
  };
}
export function useGuideVisibility(id?: string) {
  const key = "crab.playground." + id;
  const visible = useSyncExternalStore(
    subscribe,
    () => !!id && readProgress(key) !== "hidden",
  );
  function toggle() {
    storeProgress(key, visible ? "hidden" : "shown");
    window.dispatchEvent(new Event("crab-playground-progress"));
  }
  return { visible, toggle };
}

export type Walkthrough = { id: string; owner: string; datasets: string };
const activeKey = "crab.playground.active";
let current: Walkthrough | null = null;

// A replay in another tab must not redirect actions in an open editor.
export function activateGuide(run: Walkthrough | null) {
  current = run;
  try {
    if (run) sessionStorage.setItem(activeKey, JSON.stringify(run));
    else sessionStorage.removeItem(activeKey);
  } catch {
    /* In-memory navigation still works without tab storage. */
  }
}

export function useWalkthrough() {
  const identity = useContext(RequestIdentity);
  if (identity !== "local") return null;
  if (!current) {
    try {
      const run = JSON.parse(
        sessionStorage.getItem(activeKey) ?? "null",
      ) as Walkthrough | null;
      if (
        run &&
        typeof run.id === "string" &&
        typeof run.owner === "string" &&
        typeof run.datasets === "string"
      )
        current = run;
    } catch {
      return null;
    }
  }
  return current && readProgress("crab.playground." + current.id) !== "hidden"
    ? current
    : null;
}

type Step = "survey" | "issue" | "pull" | "merge" | "repository";
export function progress(id: string, step: Step) {
  return readProgress(`crab.playground.${id}.${step}`);
}
export function recordStep(
  run: Walkthrough,
  step: Step,
  value: string | number,
) {
  storeProgress(`crab.playground.${run.id}.${step}`, String(value));
  window.dispatchEvent(new Event("crab-playground-progress"));
}

export function isSamplePull(pull: {
  head_ref: string;
  base_ref: string;
  head_repository?: unknown;
}) {
  return (
    pull.head_ref === "refs/heads/sample" &&
    pull.base_ref === "refs/heads/main" &&
    !pull.head_repository
  );
}
export const surveySql =
  "SELECT site, SUM(sightings) AS total FROM data GROUP BY site ORDER BY site";
export const qualitySql =
  "SELECT COUNT(*) AS records, COUNT(*) - COUNT(temperature_c) AS missing FROM data";
export const modelSql =
  "SELECT COUNT(*) AS correct FROM data WHERE (shell_mm >= 2 * claw_mm) = (species = 'shore')";
export const createProject = "/-/repositories/new?readme=1&playground=1";
export function sampleCompare(root: string) {
  return (
    root +
    "/compare/main...sample?" +
    new URLSearchParams({
      title: "Include the Lagoon count",
      body: "Add four morning sightings at Lagoon to observations.csv.",
    })
  );
}
export function sampleSurvey(owner: string, fieldGuide?: boolean) {
  return repoHref(
    { owner, name: "datasets" },
    {
      view: "datasets",
      rev: "main",
      panel: "sql",
      config: fieldGuide ? "survey" : "default",
      split: "train",
      sql: surveySql,
    },
  );
}

// The repository view may still hold the pre-merge main ref. Show the exact
// commit that was published, even if the branch has since moved.
export function mergedSample(root: string, oid: string) {
  return root + "/blob/" + encodeURIComponent(oid) + "/observations.csv#L4";
}
