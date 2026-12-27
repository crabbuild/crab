import { parseExactJson } from "./exact-json";
import {
  RequestIdentity,
  RequestSession,
  StaleRequest,
  isStaleRequest,
  useRequestLifetime,
  type RequestSessionOwner,
  type RequestLifetime,
} from "./request-lifetime";
import type { BranchProtection } from "@/lib/contracts";
import type { PropertyOverrides } from "@/features/organizations/property-fields";
import {
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

export type RepositoryVisibility = "private" | "public";

export interface GitImportInput {
  request_id: string;
  source: string;
  owner?: string;
  name: string;
  description?: string;
  visibility: RepositoryVisibility;
  properties?: PropertyOverrides;
  token?: string;
  mirror?: boolean;
  include_issues_and_pulls?: boolean;
}

export interface RepositoryForkInput {
  request_id: string;
  name: string;
  destination: "personal" | "organization";
  organization?: string;
  description?: string;
  default_branch_only: boolean;
  properties?: PropertyOverrides;
}

export interface GitImportJob {
  id: string;
  source: string;
  fork_source?: string;
  default_branch_only?: boolean;
  mirror?: boolean;
  github?: {
    state: "queued" | "running" | "succeeded" | "failed" | "interrupted";
    issues: number;
    pulls: number;
    labels: number;
    assignments: number;
    comments: number;
    reviews: number;
    skipped: number;
    stage:
      | "labels"
      | "issues"
      | "pulls"
      | "comments"
      | "inline_comments"
      | "reviews";
    reviewed_pulls: number;
    message: string | null;
  };
  owner: string;
  name: string;
  visibility: RepositoryVisibility;
  properties?: PropertyOverrides;
  state:
    | "queued"
    | "running"
    | "succeeded"
    | "failed"
    | "interrupted"
    | "abandoned";
  recovery?: "legacy_snapshot_unavailable" | "unpublished_proof_unsupported";
  legacy_publication?:
    | "matched_snapshot"
    | "different_snapshot"
    | "no_visible_refs";
  message: string;
  resumable: boolean;
  repository?: { owner: string; name: string };
}

export interface Repository {
  agent_enabled?: boolean;
  agent_review_context?: boolean;
  fork?: boolean;
  forked_from?: { id: string; owner: string; name: string };
  can_fork?: boolean;
  can_fork_to_organization?: boolean;
  can_fork_to_other_organizations?: boolean;
  visibility?: RepositoryVisibility;
  public_read_only?: boolean;
  can_configure_visibility?: boolean;
  forking?: { organization_allows: boolean; version: number; allowed: boolean };
  id: string;
  owner: string;
  name: string;
  description: string;
  huggingface_endpoint?: string;
  homepage?: string;
  license?: string;
  is_template?: boolean;
  topics?: string[];
  access: "read" | "write";
  can_admin: boolean;
  can_maintain?: boolean;
  organization_id?: string;
  archive_version: number;
  archived: boolean;
  protection_version: number;
  protected_branches: BranchProtection[];
}
export interface RepositoryLabel {
  id: number;
  name: string;
  color: string;
  description: string | null;
  version: number;
  created_at: number;
  updated_at: number;
}
export interface Ref {
  name: string;
  oid: string;
  peeled?: string;
}
export interface Refs {
  head: Ref | null;
  unborn_head: string | null;
  refs: Ref[];
  generation: number;
}
export interface CommitSummary {
  oid: string;
  author: string;
  author_seconds: number;
  message: string;
}
export interface Entry {
  path: string;
  path_hex: string;
  kind: string;
  oid: string;
  mode: string;
  last_commit?: CommitSummary;
  size?: number | null;
  classification?: "OrdinaryGit" | "LfsPointer" | "CrabPointer";
}
export interface Commit {
  oid: string;
  tree: string;
  parents: string[];
  author: string;
  author_seconds: number;
  message: string;
  change_kind?: string;
}
export interface Page<T> {
  items: T[];
  next: string | null;
  commit: string;
  generation: number;
  directory_oid?: string;
}
export type TreeAttribution =
  | ({ state: "ready" } & Page<Entry>)
  | { state: "indexing"; retry_after_ms: number };
export interface SearchResults {
  items: Entry[];
  commit: string;
  truncated: boolean;
}
// Diff retains the tagged embedded-content representation.
export interface Content {
  oid: string;
  size: number;
  mode: string;
  classification: string;
  text: string | null;
  text_truncated: boolean;
}
export interface Change {
  path: string;
  path_hex: string;
  kind: string;
  old: Entry | null;
  new: Entry | null;
  view_id?: string;
}
export interface Changes {
  base: string | null;
  commit: string;
  changes: Change[];
}
export interface Diff {
  base: string | null;
  commit: string;
  path: string;
  old: Content | null;
  new: Content | null;
}
export interface Blame {
  ranges: { start: number; lines: number; commit: Commit }[];
}
export interface Timing {
  url: string;
  roundtrip: number;
  server: string | null;
}
export interface Loaded<T> {
  data?: T;
  refreshFailed?: boolean;
  error?: string;
  code?: string;
  revision?: string | number;
  status?: number;
  unavailable?: boolean;
  loading: boolean;
  timing?: Timing;
}

type RequestResult = { data: unknown; timing: Timing };
type InFlightRequest = {
  promise: Promise<RequestResult>;
  controller: AbortController;
  consumers: number;
  settled: boolean;
  abortScheduled: boolean;
  owners: Set<() => boolean>;
  session?: RequestSessionOwner | null;
};

const inFlightRequests = new Map<string | symbol, InFlightRequest>();

function requestKey(url: string) {
  try {
    const parsed = new URL(url, "http://crab.local");
    parsed.searchParams.sort();
    // The sidebar and directory request the same initial tree page with
    // different presentation limits. Share that read, but keep paginated
    // requests distinct because cursors are bound to their page limit.
    if (parsed.pathname.endsWith("/tree") && !parsed.searchParams.has("cursor"))
      parsed.searchParams.delete("limit");
    return parsed.toString();
  } catch {
    return url;
  }
}

function abortReason(signal: AbortSignal) {
  return (
    signal.reason ?? new DOMException("The operation was aborted", "AbortError")
  );
}

function withAbort<T>(
  request: InFlightRequest,
  signal: AbortSignal,
  current: () => boolean,
): Promise<{ data: T; timing: Timing }> {
  if (signal.aborted) return Promise.reject(abortReason(signal));
  request.consumers += 1;
  request.owners.add(current);
  return new Promise((resolve, reject) => {
    let settled = false;
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      request.consumers -= 1;
      request.owners.delete(current);
      if (request.consumers !== 0 || request.settled || request.abortScheduled)
        return;
      request.abortScheduled = true;
      queueMicrotask(() => {
        request.abortScheduled = false;
        if (request.consumers === 0 && !request.settled)
          request.controller.abort();
      });
    };
    const cleanup = () => signal.removeEventListener("abort", onAbort);
    const onAbort = () => {
      if (settled) return;
      settled = true;
      cleanup();
      release();
      reject(abortReason(signal));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    request.promise.then(
      (result) => {
        if (settled) return;
        settled = true;
        cleanup();
        release();
        if (!current()) reject(new StaleRequest());
        else resolve(result as { data: T; timing: Timing });
      },
      (error: unknown) => {
        if (settled) return;
        settled = true;
        cleanup();
        release();
        reject(current() ? error : new StaleRequest());
      },
    );
  });
}

type RequestArgs = [
  url: string,
  signal: AbortSignal,
  repositoryId?: string,
  identity?: string | null,
  session?: RequestSessionOwner | null,
  current?: () => boolean,
];

export function request<T>(...args: RequestArgs) {
  return readJson<T>(false, ...args);
}

export function requestExactIntegers<T>(...args: RequestArgs) {
  return readJson<T>(true, ...args);
}

async function readJson<T>(
  exactIntegers: boolean,
  ...[url, signal, repositoryId, identity, session, current]: RequestArgs
): Promise<{ data: T; timing: Timing }> {
  if (signal.aborted) return Promise.reject(abortReason(signal));
  if ((session && !session.current()) || (current && !current()))
    throw new StaleRequest();
  // Stable cross-repository links carry their UUID through the server
  // redirect. Keep reads bound even if the name changes during page loading.
  const page = typeof window !== "undefined" ? window.location : undefined;
  const expected =
    page && new URLSearchParams(page.search).get("repository_id");
  const [, owner, name] = page?.pathname.split("/") ?? [];
  const requested =
    repositoryId ??
    (owner && name && url.startsWith(`/api/repos/${owner}/${name}/`)
      ? expected
      : null);
  // A response started under another account cannot satisfy a new account's
  // read, even when the URL and stable repository UUID are identical.
  // Imperative callers without an account binding cannot prove that two
  // requests share credentials. Keep those reads independent.
  const key =
    identity === undefined
      ? Symbol()
      : JSON.stringify([
          requestKey(url),
          exactIntegers,
          requested ?? null,
          identity,
          session?.key,
        ]);
  let shared = inFlightRequests.get(key);
  if (
    shared &&
    (shared.controller.signal.aborted ||
      (shared.session && !shared.session.current()))
  ) {
    inFlightRequests.delete(key);
    shared = undefined;
  }
  if (!shared) {
    const controller = new AbortController();
    const owners = new Set<() => boolean>();
    const currentOwner = () =>
      (!session || session.current()) &&
      Array.from(owners).some((owner) => owner());
    const promise = (async (): Promise<RequestResult> => {
      const start = performance.now();
      const response = await fetch(url, {
        signal: controller.signal,
        headers: {
          Accept: "application/json",
          ...(requested ? { "X-Crab-Repository-Id": requested } : {}),
        },
      });
      const body = await parseResponse<unknown>(
        response,
        controller.signal,
        currentOwner,
        exactIntegers,
      );
      return {
        data: body,
        timing: {
          url,
          roundtrip: performance.now() - start,
          server: response.headers.get("server-timing"),
        },
      };
    })();
    const entry: InFlightRequest = {
      promise,
      controller,
      consumers: 0,
      settled: false,
      abortScheduled: false,
      owners,
      session,
    };
    shared = entry;
    inFlightRequests.set(key, entry);
    void promise.then(
      () => {
        entry.settled = true;
        if (inFlightRequests.get(key) === entry) inFlightRequests.delete(key);
      },
      () => {
        entry.settled = true;
        if (inFlightRequests.get(key) === entry) inFlightRequests.delete(key);
      },
    );
  }
  return withAbort<T>(
    shared,
    signal,
    () => !signal.aborted && (!current || current()),
  );
}

export class RequestFailure extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly code?: string,
  ) {
    super(message);
  }
}

async function parseResponse<T>(
  response: Response,
  signal?: AbortSignal,
  current?: () => boolean,
  exactIntegers = false,
): Promise<T> {
  const check = () => {
    signal?.throwIfAborted();
    if (current && !current()) throw new StaleRequest();
  };
  check();
  if (response.status === 401)
    window.dispatchEvent(new Event("crab-session-expired"));
  const text = await response.text();
  check();
  let body: unknown;
  try {
    body =
      exactIntegers && response.ok ? parseExactJson(text) : JSON.parse(text);
  } catch (error) {
    if (error instanceof RangeError) throw error;
    if (!response.ok) {
      const message = text.trim().slice(0, 512);
      throw new RequestFailure(
        message || `Request failed (${response.status})`,
        response.status,
      );
    }
    throw new Error(`Server returned invalid JSON (${response.status})`);
  }
  if (!response.ok) {
    const failure = body as { error?: { message?: string; code?: string } };
    throw new RequestFailure(
      failure.error?.message ?? `Request failed (${response.status})`,
      response.status,
      failure.error?.code,
    );
  }
  return body as T;
}

function gitImportPath(organization?: string): string {
  return organization
    ? `/api/organizations/${encodeURIComponent(organization)}/repositories/imports/git`
    : "/api/imports/git";
}

export function startGitImport(
  lifetime: RequestLifetime,
  input: GitImportInput,
  csrf: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  return postGitImport(
    lifetime,
    gitImportPath(organization),
    input,
    csrf,
    signal,
  );
}

export function startRepositoryFork(
  lifetime: RequestLifetime,
  source: Pick<Repository, "id" | "owner" | "name">,
  input: RepositoryForkInput,
  csrf: string,
  signal: AbortSignal,
): Promise<GitImportJob> {
  return postGitImport(
    lifetime,
    endpoint(source, "forks"),
    input,
    csrf,
    signal,
    source.id,
  );
}

export function resumeGitImport(
  lifetime: RequestLifetime,
  id: string,
  token: string | undefined,
  csrf: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  return postGitImport(
    lifetime,
    `${gitImportPath(organization)}/${encodeURIComponent(id)}/resume`,
    { token },
    csrf,
    signal,
  );
}

export function cancelGitImport(
  lifetime: RequestLifetime,
  id: string,
  csrf: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  return postGitImport(
    lifetime,
    `${gitImportPath(organization)}/${encodeURIComponent(id)}/cancel`,
    {},
    csrf,
    signal,
  );
}

async function postGitImport(
  lifetime: RequestLifetime,
  path: string,
  input:
    | GitImportInput
    | { token?: string }
    | { request_id: string; name: string }
    | Record<string, never>,
  csrf: string,
  signal: AbortSignal,
  repository?: string,
): Promise<GitImportJob> {
  const response = await lifetime.read(() =>
    fetch(path, {
      method: "POST",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        ...(repository ? { "X-Crab-Repository-Id": repository } : {}),
      },
      body: JSON.stringify(input),
      signal,
    }),
  );
  return lifetime.read(() =>
    parseResponse<GitImportJob>(response, signal, lifetime.current),
  );
}

export async function gitImportStatus(
  lifetime: RequestLifetime,
  id: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  const result = await lifetime.read(() =>
    request<GitImportJob>(
      `${gitImportPath(organization)}/${encodeURIComponent(id)}`,
      signal,
      undefined,
      undefined,
      undefined,
      lifetime.current,
    ),
  );
  return result.data;
}

export function useRequest<T>(
  url: string | null,
  repositoryId?: string,
  load = request<T>,
  live?: {
    interval?: (data: T) => number | null;
    revision?: string | number;
    identity?: string | null;
    session?: RequestSessionOwner | null;
  },
): Loaded<T> & { retry: () => void } {
  const inheritedIdentity = useContext(RequestIdentity);
  const identity = live?.identity ?? inheritedIdentity;
  const inheritedSession = useContext(RequestSession);
  const session = live?.session === undefined ? inheritedSession : live.session;
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((value) => value + 1), []);
  const [state, setState] = useState<
    Loaded<T> & {
      url?: string | null;
      repositoryId?: string;
      identity?: string | null;
      session?: string;
    }
  >({
    loading: true,
  });
  const watch = live?.interval !== undefined;
  const revision = live?.revision;
  const capture = useRequestLifetime({
    scope: JSON.stringify([url, repositoryId, identity, attempt, revision]),
    session,
  });
  const lastRead = useRef<typeof capture>(null);
  const interval = useEffectEvent((data: T) => live?.interval?.(data) ?? null);
  useEffect(() => {
    if (!url) {
      setState({
        loading: false,
        url,
        repositoryId,
        identity,
        session: session?.key,
      });
      return;
    }
    const address = url;
    const controller = new AbortController();
    const lifetime = capture(() => !controller.signal.aborted);
    let timer: ReturnType<typeof setTimeout>;
    let busy = false;
    let last: T | undefined;
    // Activity reconnects effects on return. Revalidate in place so the
    // loading state doesn't unmount a resumed editor or its draft.
    const resuming = lastRead.current === capture;
    lastRead.current = capture;
    // Preserve same-address controls during a revision read, and keep denied
    // content hidden until a new response proves the address is available.
    setState((previous) =>
      previous.url === address &&
      previous.repositoryId === repositoryId &&
      previous.identity === identity &&
      previous.session === session?.key &&
      (previous.unavailable ||
        ((resuming || revision !== undefined) && previous.data !== undefined))
        ? previous
        : {
            loading: true,
            url: address,
            repositoryId,
            identity,
            session: session?.key,
          },
    );

    // The session read establishes its own lifetime and never shares a prior
    // refresh's pending promise. Let provisional effects clean up before it starts.
    const bootstrap = address === "/api/session";
    async function read(quiet: boolean) {
      if (
        busy ||
        !lifetime.current() ||
        controller.signal.aborted ||
        (quiet && document.hidden)
      )
        return;
      busy = true;
      let backedOff = false;
      try {
        const signal = quiet
          ? AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)])
          : controller.signal;
        const owner = bootstrap
          ? { key: "bootstrap", current: lifetime.current }
          : session;
        const result = await lifetime.read(() =>
          load(
            address,
            signal,
            repositoryId,
            bootstrap ? undefined : identity,
            owner,
            lifetime.current,
          ),
        );
        if (controller.signal.aborted || !lifetime.current()) return;
        last = result.data;
        setState({
          ...result,
          revision,
          loading: false,
          url: address,
          repositoryId,
          identity,
          session: session?.key,
        });
      } catch (error) {
        if (
          controller.signal.aborted ||
          isStaleRequest(error) ||
          !lifetime.current()
        )
          return;
        const denied =
          error instanceof RequestFailure &&
          error.status >= 400 &&
          error.status < 500 &&
          error.status !== 429;
        if (!quiet || last === undefined || denied) {
          last = undefined;
          setState({
            loading: false,
            error: error instanceof Error ? error.message : "Request failed",
            status: error instanceof RequestFailure ? error.status : undefined,
            code: error instanceof RequestFailure ? error.code : undefined,
            revision,
            unavailable: denied,
            url: address,
            repositoryId,
            identity,
            session: session?.key,
          });
        } else {
          backedOff = true;
          // A live view can label its last successful sample during an outage.
          // Access denial above still clears the sample immediately.
          setState((previous) =>
            previous.refreshFailed
              ? previous
              : { ...previous, refreshFailed: true },
          );
        }
      } finally {
        busy = false;
        if (
          watch &&
          lifetime.current() &&
          !controller.signal.aborted &&
          !document.hidden &&
          last !== undefined
        ) {
          const delay = backedOff ? 15_000 : interval(last);
          if (delay !== null) timer = setTimeout(() => void read(true), delay);
        }
      }
    }

    function visibilityChanged() {
      clearTimeout(timer);
      if (!document.hidden) void read(true);
    }
    if (watch) document.addEventListener("visibilitychange", visibilityChanged);
    if (bootstrap) queueMicrotask(() => void read(false));
    else void read(false);
    return () => {
      controller.abort();
      clearTimeout(timer);
      if (watch)
        document.removeEventListener("visibilitychange", visibilityChanged);
    };
  }, [
    url,
    repositoryId,
    attempt,
    load,
    watch,
    revision,
    identity,
    session,
    capture,
  ]);
  // Never paint the preceding route's data while the new effect is pending.
  return {
    ...(state.url === url &&
    state.repositoryId === repositoryId &&
    state.identity === identity &&
    state.session === session?.key
      ? state
      : { loading: !!url }),
    retry,
  };
}

export function endpoint(
  repo: Pick<Repository, "owner" | "name">,
  action: string,
  params: Record<string, string | undefined> = {},
) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params))
    if (value !== undefined) query.set(key, value);
  return `/api/repos/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}/${action}?${query}`;
}

const subscribe = (listener: () => void) => {
  window.addEventListener("popstate", listener);
  window.addEventListener("hashchange", listener);
  return () => {
    window.removeEventListener("popstate", listener);
    window.removeEventListener("hashchange", listener);
  };
};
export function useLocation() {
  return useSyncExternalStore(
    subscribe,
    () =>
      window.location.pathname + window.location.search + window.location.hash,
  );
}
export function navigate(href: string, replace = false) {
  const current = new URL(window.location.href);
  const destination = new URL(href, current);
  if (
    current.searchParams.get("powerbar") === "1" &&
    destination.origin === current.origin &&
    !destination.searchParams.has("powerbar")
  ) {
    destination.searchParams.set("powerbar", "1");
    href = destination.pathname + destination.search + destination.hash;
  }
  if (
    href ===
    window.location.pathname + window.location.search + window.location.hash
  )
    return;
  if (replace) window.history.replaceState(null, "", href);
  else window.history.pushState(null, "", href);
  window.dispatchEvent(new PopStateEvent("popstate"));
}
export function parentHex(path: string) {
  for (let offset = path.length - 2; offset >= 0; offset -= 2)
    if (path.slice(offset, offset + 2) === "2f") return path.slice(0, offset);
  return "";
}
export function encodePath(path: string) {
  return Array.from(new TextEncoder().encode(path), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

export function displayHex(path: string) {
  const bytes = path.match(/../g)?.map((value) => parseInt(value, 16)) ?? [];
  const components: number[][] = [[]];
  for (const byte of bytes) {
    if (byte === 47) components.push([]);
    else components[components.length - 1].push(byte);
  }
  return components
    .map((component) => {
      try {
        return new TextDecoder("utf-8", { fatal: true })
          .decode(new Uint8Array(component))
          .replaceAll("%", "%25");
      } catch {
        return component
          .map((byte) => `%${byte.toString(16).padStart(2, "0").toUpperCase()}`)
          .join("");
      }
    })
    .join("/");
}
