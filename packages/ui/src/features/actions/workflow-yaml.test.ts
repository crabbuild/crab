import { describe, expect, it } from "vitest";
import { parseWorkflowYaml, workflowDefinitionToJobs } from "./workflow-yaml";

describe("workflow YAML parser", () => {
  it("parses single-job workflow with multi-line scripts and inline comments", () => {
    const yaml = `
name: Release graph asset

on:
  release:
    types: [published]
  workflow_dispatch:

jobs:
  build-graph:
    runs-on: ubuntu-latest
    permissions:
      contents: write  # needed to upload release assets

    steps:
      - uses: actions/checkout@v6

      - name: Install uv
        uses: astral-sh/setup-uv@v8.1.0
        with:
          python-version: "3.12"

      - name: Install graphify
        run: uv sync --frozen

      - name: Build graph of graphify source (AST-only, no API cost)
        # comment between name and run
        run: |
          echo "*.md" >> .graphifyignore
          echo "*.txt" >> .graphifyignore
          uv run --frozen graphify extract graphify/ --out .
          git checkout .graphifyignore 2>/dev/null || rm -f .graphifyignore
`;
    const def = parseWorkflowYaml(yaml, ".github/workflows/release-graph.yml");
    expect(def).not.toBeNull();
    expect(def!.name).toBe("Release graph asset");
    expect(def!.triggers).toEqual(["release (published)", "workflow_dispatch"]);
    expect(def!.jobs).toHaveLength(1);

    const job = def!.jobs[0];
    expect(job.id).toBe("build-graph");
    expect(job.runner).toBe("ubuntu-latest");
    expect(job.permissions).toBe("contents: write");
    expect(job.steps).toHaveLength(4);
    expect(job.steps[0]).toMatchObject({
      index: 1,
      kind: "action",
      uses: "actions/checkout@v6",
    });
    expect(job.steps[1].withEntries).toEqual([["python-version", "3.12"]]);
    expect(job.steps[2]).toMatchObject({
      index: 3,
      kind: "run",
      summary: "uv sync --frozen",
    });
    expect(job.steps[3].run).toContain("uv run --frozen graphify extract");
    expect(job.steps[3].summary).toBe('echo "*.md" >> .graphifyignore');
  });

  it("parses flow environment, conditions, and github-script blocks", () => {
    const yaml = `
name: Publish to PyPI
on:
  release:
    types: [published]
  workflow_dispatch:
permissions:
  contents: read
jobs:
  publish:
    name: Build and publish graphifyy
    runs-on: ubuntu-latest
    environment:
      name: pypi
      url: https://pypi.org/project/graphifyy/
    permissions:
      id-token: write
    steps:
      - uses: actions/checkout@v4
      - name: Guard version
        if: github.event_name == 'release'
        run: echo "checking"
      - uses: actions/github-script@v7
        with:
          script: |
            const pr = context.payload.pull_request;
            if (!pr) return;
`;
    const def = parseWorkflowYaml(yaml);
    expect(def).not.toBeNull();
    const job = def!.jobs[0];
    expect(job.displayName).toBe("Build and publish graphifyy");
    expect(job.environment).toBe("pypi");
    expect(job.permissions).toBe("id-token: write");
    expect(job.steps[1].ifCondition).toBe("github.event_name == 'release'");
    expect(job.steps[2].withEntries[0][0]).toBe("script");
    expect(job.steps[2].withEntries[0][1]).toContain(
      "context.payload.pull_request",
    );
  });

  it("expands matrix strategies with include/exclude and resolves needs", () => {
    const yaml = `
name: CI Pipeline
on:
  push:
    branches: [main]
jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - run: cargo fmt --check
  build:
    needs: lint
    runs-on: ubuntu-latest
    strategy:
      matrix:
        os: [ubuntu-latest, macos-14]
        target: [x86_64, aarch64]
        exclude:
          - os: macos-14
            target: x86_64
        include:
          - os: ubuntu-latest
            target: aarch64
            extra: cross
    steps:
      - run: cargo build
  release:
    needs: [build, lint]
    uses: ./.github/workflows/release.yml
`;
    const def = parseWorkflowYaml(yaml);
    expect(def).not.toBeNull();
    const { jobs, jobMeta, totalSteps } = workflowDefinitionToJobs(def!);
    expect(totalSteps).toBe(2);

    const buildLegs = jobs.filter((j) => j.id.startsWith("build["));
    expect(buildLegs).toHaveLength(3);
    expect(buildLegs.every((j) => j.needs.includes("lint"))).toBe(true);
    expect(buildLegs.find((j) => j.matrix?.extra === "cross")).toBeTruthy();

    const release = jobs.find((j) => j.id === "release")!;
    expect(release.runner).toBe("reusable workflow");
    expect(release.needs).toEqual(["build[0]", "build[1]", "build[2]", "lint"]);
    expect(jobMeta.release.uses).toBe("./.github/workflows/release.yml");
  });
});
