// Run against the isolated Lima demo or a dedicated, enrolled staging repository.
import { isDeepStrictEqual, promisify } from "node:util";
import { execFile } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { chromium, request } from "@playwright/test";
import { unzipSync, strFromU8 } from "fflate";

const main = "refs/heads/main";
const file = ".github/workflows/smoke.yml";
const workflow = "/actions/workflows/smoke.yml";
const fixture = new URL(
  "../../../crates/crab-server/examples/actions/smoke.yml",
  import.meta.url,
);
const markers = {
  "build[0]": "Checkout verified",
  "verify[0]": "Artifact verified",
};
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/;
const sha = /^[a-f0-9]{64}$/;
class Failure extends Error {}
function requireThat(ok, message) {
  if (!ok) throw new Failure(message);
}

export function verifyProof(artifact, bytes, commit, event, attempt) {
  requireThat(
    artifact.name === "run-proof" &&
      artifact.sealed &&
      bytes.length === artifact.bytes &&
      bytes.length <= 65536 &&
      createHash("sha256").update(bytes).digest("hex") === artifact.sha256,
    "Artifact metadata or digest mismatch",
  );
  const expected = {
    "commit.txt": commit,
    "event.txt": event,
    "attempt.txt": String(attempt),
  };
  let count = 0;
  const files = unzipSync(bytes, {
    filter(entry) {
      requireThat(
        ++count <= 3 &&
          Object.hasOwn(expected, entry.name) &&
          entry.originalSize <= 128,
        "Unexpected ZIP entry",
      );
      return true;
    },
  });
  for (const [name, value] of Object.entries(expected))
    requireThat(
      files[name] && strFromU8(files[name]) === value + "\n",
      "Incorrect proof in " + name,
    );
}

export function verifyJobs(view) {
  requireThat(
    view.execution_enabled &&
      sha.test(view.run.enrollment) &&
      view.status === "success" &&
      view.executor_jobs.length === 0 &&
      view.jobs.length === 2 &&
      Object.keys(markers).every((id) =>
        view.jobs.some((job) => job.id === id && job.state === "success"),
      ),
    "Expected two successful enrolled jobs and no remaining claims",
  );
}

async function poll(read) {
  const deadline = performance.now() + 180000;
  do {
    const result = await read();
    if (result) return result;
    await sleep(2500);
  } while (performance.now() < deadline);
  throw new Failure("Timed out waiting for Actions");
}

async function exercise(api, git, cwd, report, mode, dir) {
  const { repository, fullName } = report;
  const old =
    mode === "recover"
      ? JSON.parse(await readFile(join(dir, "verify.json"), "utf8"))
      : null;
  async function check(id, event, reference, commit, attempt = 1) {
    requireThat(uuid.test(id), "Invalid run ID");
    report.stage = event + " attempt " + attempt;
    report.run = id;
    const detail = "/actions/runs/" + id;
    const view = await poll(async () => {
      const v = await api(detail);
      const { key } = v.run;
      requireThat(
        key.run === id &&
          key.repository === repository &&
          v.run.full_name === fullName &&
          v.run.path === file &&
          v.run.reference === reference &&
          (!commit || v.run.commit === commit) &&
          /^[0-9a-f]{40}$/.test(v.run.commit),
        "Wrong run identity",
      );
      if (key.attempt < attempt) return;
      requireThat(
        key.attempt === attempt && v.execution_enabled,
        "Unexpected attempt or missing approval",
      );
      if (
        ["pending", "queued", "executing", "cancelling"].includes(v.status) ||
        (v.status === "success" && v.executor_jobs.length)
      )
        return;
      return v;
    });
    verifyJobs(view);
    for (const [job, marker] of Object.entries(markers)) {
      let found = false;
      for (let cursor = 0; cursor < 64; cursor++) {
        const page = await api(
          `${detail}/jobs/${encodeURIComponent(job)}/logs?cursor=${cursor}&attempt=${attempt}`,
        );
        found = page.step.stdout.lines.includes(marker);
        if (found || page.eof) break;
      }
      requireThat(found, "Missing " + marker);
    }
    const [artifact] = view.artifacts;
    requireThat(
      view.artifacts.length === 1 &&
        uuid.test(artifact.id) &&
        artifact.bytes <= 65536,
      "Unexpected run artifacts",
    );
    const bytes = await api(
      detail + "/artifacts/" + artifact.id + "?attempt=" + attempt,
      undefined,
      true,
    );
    verifyProof(artifact, bytes, view.run.commit, event, attempt);
    report.runs.push({
      id,
      event,
      attempt,
      commit: view.run.commit,
      enrollment: view.run.enrollment,
      sha256: artifact.sha256,
      bytes: bytes.length,
    });
    delete report.run;
    return view.run;
  }
  async function automatic(event, reference, commit) {
    report.stage = "find " + event;
    const row = await poll(async () =>
      (await api("/actions/runs")).runs.find(
        (r) =>
          r.trigger === event &&
          r.reference === reference &&
          r.path === file &&
          (!commit || r.commit === commit),
      ),
    );
    return check(row.id, event, reference, commit);
  }
  async function dispatch(commit) {
    const submission = await api(workflow + "/dispatch", {
      expected_commit: commit,
      submission_id: randomUUID(),
    });
    const id = submission.run.key.run;
    await check(id, "workflow_dispatch", main, commit);
    return id;
  }
  if (old) {
    const previous = old.runs.find(
      (r) => r.event === "workflow_dispatch" && r.attempt === 2,
    );
    requireThat(
      old.ok &&
        old.origin === report.origin &&
        old.repository === repository &&
        previous,
      "Missing pre-restart evidence",
    );
    await check(previous.id, previous.event, main, previous.commit, 2);
    requireThat(
      report.runs[0].sha256 === previous.sha256,
      "Artifact changed on restart",
    );
    requireThat(
      (await dispatch(previous.commit)) !== previous.id,
      "Expected a fresh run",
    );
    return;
  }
  report.stage = "prepare Git repository";
  await git("init", "-q", "--initial-branch=main", "--object-format=sha1");
  await git("config", "user.name", "Crab Actions qualification");
  await git("config", "user.email", "qualification@example.invalid");
  await git(
    "remote",
    "add",
    "origin",
    report.origin + "/git/" + fullName + ".git",
  );
  const smoke = await readFile(fixture, "utf8");
  if (mode === "seed") {
    await mkdir(join(cwd, ".github/workflows"), { recursive: true });
    await writeFile(join(cwd, file), smoke);
    await git("add", file);
  } else {
    // Keep remote files out of the worktree and never run code from the target.
    await git("fetch", "--no-tags", "--depth=1", "origin", main);
    await git("reset", "--mixed", "FETCH_HEAD");
    requireThat(
      (await git("show", "HEAD:" + file)) === smoke,
      "Unrecognized smoke workflow",
    );
  }
  const nonce = randomUUID();
  await git(
    "commit",
    "-q",
    "--allow-empty",
    "-m",
    "Qualify Crab Actions " + nonce,
  );
  const tip = (await git("rev-parse", "HEAD")).trim();
  report.stage = "push main";
  await git("push", "origin", "HEAD:" + main);
  report.commit = tip;
  if (mode === "seed") {
    report.plans = {};
    for (const input of [
      { event: "workflow_dispatch" },
      { event: "push", branch: "main" },
      { event: "pull_request", base: "main", activity: "opened" },
    ]) {
      report.stage = "preview " + input.event;
      const plan = await api(workflow + "/plan", input);
      requireThat(
        plan.matched &&
          plan.commit === tip &&
          plan.repository === repository &&
          sha.test(plan.plan_digest) &&
          !plan.unset.length &&
          !plan.runner_labels.length &&
          !plan.shared_actions.length &&
          isDeepStrictEqual(
            plan.jobs.map((j) => [j.id, j.needs]),
            [
              ["build[0]", []],
              ["verify[0]", ["build[0]"]],
            ],
          ),
        "Unexpected plan",
      );
      report.plans[input.event] = {
        owner_epoch: plan.owner_epoch,
        plan_digest: plan.plan_digest,
      };
    }
    return;
  }
  await automatic("push", main, tip);
  report.stage = "dispatch";
  const id = await dispatch(tip);
  report.stage = "rerun";
  await api("/actions/runs/" + id + "/rerun", {
    expected_attempt: 1,
    submission_id: randomUUID(),
  });
  await check(id, "workflow_dispatch", main, tip, 2);
  report.stage = "push PR branch";
  const branch = "refs/heads/qualification-" + nonce;
  const marker = "qualification-" + nonce + ".txt";
  await writeFile(join(cwd, marker), nonce + "\n", { flag: "wx" });
  await git("add", "-f", marker);
  await git("commit", "-qm", "Test proposed merge");
  const head = (await git("rev-parse", "HEAD")).trim();
  await git("push", "origin", "HEAD:" + branch);
  report.branch = branch;
  try {
    report.stage = "open PR";
    const pull = await api("/pulls", {
      request_id: randomUUID(),
      title: "Qualify proposed merge",
      body: "",
      base_ref: main,
      head_ref: branch,
    });
    requireThat(
      Number.isSafeInteger(pull.number) && pull.number > 0,
      "Invalid PR number",
    );
    report.pull = pull.number;
    try {
      const merge = await automatic(
        "pull_request",
        "refs/pull/" + pull.number + "/merge",
      );
      requireThat(
        merge.pull.base_oid === tip &&
          merge.pull.head_oid === head &&
          ![tip, head].includes(merge.commit),
        "Unexpected merge parents",
      );
    } finally {
      const stage = report.stage;
      report.stage = "close PR";
      await api(
        "/pulls/" + pull.number,
        { version: pull.version, state: "closed" },
        false,
        "PATCH",
      );
      report.closed = true;
      report.stage = stage;
    }
  } finally {
    if (!report.pull || report.closed) {
      const stage = report.stage;
      report.stage = "delete temporary branch";
      await git(
        "push",
        "--force-with-lease=" + branch + ":" + head,
        "origin",
        ":" + branch,
      );
      delete report.branch;
      report.stage = stage;
    }
  }
}

async function qualify(mode, dir, local, report) {
  const env = process.env;
  const origin = local ? "http://127.0.0.1:19140" : env.CRAB_ORIGIN;
  const fullName = local ? "crab/actions-demo" : env.CRAB_REPOSITORY;
  requireThat(
    ["seed", "verify", "recover"].includes(mode) &&
      (!local || mode !== "seed") &&
      (local ||
        (new URL(origin).origin === origin && origin.startsWith("https://"))) &&
      /^[a-z0-9][a-z0-9_-]*\/[a-z0-9][a-z0-9_-]*$/.test(fullName),
    "Invalid qualification target",
  );
  Object.assign(report, { origin, fullName });
  const [owner, name] = fullName.split("/");
  const cwd = await mkdtemp(join(tmpdir(), "qualify-actions-"));
  const clean = { PATH: env.PATH, HOME: cwd };
  let browser, client, csrf;
  async function send(
    path,
    data,
    binary = false,
    method = data ? "POST" : "GET",
  ) {
    const response = await client.fetch(path, {
      method,
      data,
      headers: {
        Origin: origin,
        ...(csrf ? { "X-CSRF-Token": csrf } : {}),
        ...(path.startsWith("/api/repos/")
          ? { "X-Crab-Repository-Id": report.repository }
          : {}),
      },
      maxRedirects: 0,
      timeout: 30000,
    });
    try {
      requireThat(response.ok(), "HTTP " + response.status());
      if (response.status() !== 204)
        return binary ? await response.body() : await response.json();
    } finally {
      await response.dispose();
    }
  }
  try {
    report.stage = "sign in";
    if (local) client = await request.newContext({ baseURL: origin });
    else {
      const issuer = new URL(env.CRAB_ISSUER);
      const trusted = (url) =>
        url.origin === issuer.origin &&
        url.pathname.startsWith(issuer.pathname + "/");
      requireThat(
        issuer.protocol === "https:" &&
          /^\/realms\/[\w.-]+$/.test(issuer.pathname) &&
          env.CRAB_USERNAME &&
          env.CRAB_PASSWORD,
        "Missing Keycloak settings",
      );
      browser = await chromium.launch({ env: clean });
      const page = await browser.newPage({
        baseURL: origin,
        serviceWorkers: "block",
      });
      await page.route("**/*", (route) => {
        const url = new URL(route.request().url());
        return url.origin === origin || url.origin === issuer.origin
          ? route.continue()
          : route.abort();
      });
      await page.goto("/auth/login?return_to=%2F");
      const action = await page
        .locator("#kc-form-login")
        .getAttribute("action");
      requireThat(
        trusted(new URL(page.url())) && trusted(new URL(action)),
        "Unexpected login realm",
      );
      await page.locator("#username").fill(env.CRAB_USERNAME);
      await page.locator("#password").fill(env.CRAB_PASSWORD);
      await page.locator("#kc-login").click();
      await page.waitForURL(
        (url) => url.origin === origin && url.pathname === "/",
      );
      client = page.request;
    }
    const session = await send("/api/session");
    requireThat(
      session.authenticated &&
        (local
          ? session.mode === "local"
          : session.mode === "oidc" && session.csrf),
      "Wrong authentication mode",
    );
    if (!local) csrf = session.csrf;
    report.stage = "pin repository";
    let pinned = env.CRAB_REPOSITORY_ID;
    if (mode === "seed") {
      const { organization } = await send(
        "/api/organizations/by-handle/" + owner,
      );
      requireThat(
        organization.handle === owner &&
          uuid.test(organization.id) &&
          !env.CRAB_REPOSITORY_ID,
        "Seed requires an unpinned organization destination",
      );
      const path =
        "/api/organizations/" + organization.id + "/repositories/creation";
      const options = await send(path);
      requireThat(
        options.owner === owner &&
          options.default_branch === "main" &&
          options.visibilities.includes("private"),
        "Expected private repository creation on main",
      );
      const created = await send(path, {
        request_id: randomUUID(),
        name,
        description: "Crab Actions qualification",
        visibility: "private",
      });
      pinned = created.id;
    }
    const findRepo = async () =>
      (await send(`/api/repos?owner=${owner}&name=${name}`)).repositories[0];
    const repository =
      mode === "seed" ? await poll(findRepo) : await findRepo();
    requireThat(
      repository?.owner === owner &&
        repository.name === name &&
        repository.visibility === "private" &&
        uuid.test(repository.id) &&
        (local || repository.id === pinned),
      "Expected the dedicated private repository",
    );
    report.repository = repository.id;
    const gitEnv = {
      ...clean,
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_CONFIG_GLOBAL: "/dev/null",
      GIT_TERMINAL_PROMPT: "0",
    };
    // This short-lived sign-in owns the Git token. Logout revokes it even on failure.
    if (!local && mode !== "recover") {
      report.stage = "issue Git token";
      const { token } = await send("/api/git-token", {
        owner,
        repository: name,
        access: "write",
      });
      Object.assign(gitEnv, {
        CRAB_TEST_TOKEN: token,
        GIT_CONFIG_COUNT: "1",
        GIT_CONFIG_KEY_0: "credential.helper",
        GIT_CONFIG_VALUE_0:
          '!f() { if test "$1" = get; then printf "username=crab\\npassword=%s\\n" "$CRAB_TEST_TOKEN"; fi; }; f',
      });
    }
    const git = async (...args) =>
      (
        await promisify(execFile)(
          "git",
          ["-c", "http.followRedirects=false", ...args],
          { cwd, env: gitEnv, timeout: 60000 },
        )
      ).stdout;
    await exercise(
      (path, ...args) => send("/api/repos/" + fullName + path, ...args),
      git,
      cwd,
      report,
      mode,
      dir,
    );
  } finally {
    try {
      if (csrf) await send("/auth/logout", undefined, false, "POST");
    } finally {
      await browser?.close();
      if (local) await client?.dispose();
      await rm(cwd, { recursive: true, force: true });
    }
  }
}

if (import.meta.main) {
  const [, , mode, dir, local] = process.argv;
  const report = { mode, ok: false, stage: "configure", runs: [] };
  try {
    await qualify(mode, dir, local === "--local", report);
    report.stage = "complete";
    report.ok = true;
  } catch (error) {
    // Git, browser and API exceptions can contain credentials or response data.
    report.error =
      error instanceof Failure ? error.message : "Operation failed";
    process.exitCode = 1;
  }
  const json = JSON.stringify(report, null, 2);
  console.log(json);
  await writeFile(join(dir, mode + ".json"), json + "\n");
}
