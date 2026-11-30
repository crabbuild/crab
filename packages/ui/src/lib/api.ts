import type { BranchProtection } from "@/lib/contracts";
import type { PropertyOverrides } from "@/features/organizations/property-fields";
import {
  useCallback,
  createContext,
  useContext,
  useEffect,
  useEffectEvent,
  useState,
  useSyncExternalStore,
} from "react";

export const RequestIdentity = createContext<string | null>(null);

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
}

export interface GitImportJob {
  id: string;
  source: string;
  fork_source?: string;
  default_branch_only?: boolean;
  mirror?: boolean;
  owner: string;
  name: string;
  visibility: RepositoryVisibility;
  properties?: PropertyOverrides;
  state: "queued" | "running" | "succeeded" | "failed" | "interrupted";
  message: string;
  resumable: boolean;
  repository?: { owner: string; name: string };
}

export interface Repository {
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
  error?: string;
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
): Promise<{ data: T; timing: Timing }> {
  if (signal.aborted) return Promise.reject(abortReason(signal));
  request.consumers += 1;
  return new Promise((resolve, reject) => {
    let settled = false;
    let released = false;
    const release = () => {
      if (released) return;
      released = true;
      request.consumers -= 1;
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
        resolve(result as { data: T; timing: Timing });
      },
      (error: unknown) => {
        if (settled) return;
        settled = true;
        cleanup();
        release();
        reject(error);
      },
    );
  });
}

export async function request<T>(
  url: string,
  signal: AbortSignal,
  repositoryId?: string,
  identity?: string | null,
): Promise<{ data: T; timing: Timing }> {
  if (signal.aborted) return Promise.reject(abortReason(signal));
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
      : JSON.stringify([requestKey(url), requested ?? null, identity]);
  let shared = inFlightRequests.get(key);
  if (shared?.controller.signal.aborted) {
    inFlightRequests.delete(key);
    shared = undefined;
  }
  if (!shared) {
    const controller = new AbortController();
    const promise = (async (): Promise<RequestResult> => {
      const start = performance.now();
      const response = await fetch(url, {
        signal: controller.signal,
        headers: {
          Accept: "application/json",
          ...(requested ? { "X-Crab-Repository-Id": requested } : {}),
        },
      });
      const body = await parseResponse<unknown>(response, controller.signal);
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
  return withAbort<T>(shared, signal);
}

class RequestFailure extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

async function parseResponse<T>(
  response: Response,
  signal?: AbortSignal,
): Promise<T> {
  signal?.throwIfAborted();
  if (response.status === 401)
    window.dispatchEvent(new Event("crab-session-expired"));
  const text = await response.text();
  signal?.throwIfAborted();
  let body: unknown;
  try {
    body = JSON.parse(text);
  } catch {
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
    const failure = body as { error?: { message?: string } };
    throw new RequestFailure(
      failure.error?.message ?? `Request failed (${response.status})`,
      response.status,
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
  input: GitImportInput,
  csrf: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  return postGitImport(gitImportPath(organization), input, csrf, signal);
}

export function startRepositoryFork(
  source: Pick<Repository, "id" | "owner" | "name">,
  input: {
    request_id: string;
    name: string;
    destination: "personal" | "organization";
    organization?: string;
    description?: string;
    default_branch_only: boolean;
    properties?: PropertyOverrides;
  },
  csrf: string,
  signal: AbortSignal,
): Promise<GitImportJob> {
  return postGitImport(
    endpoint(source, "forks"),
    input,
    csrf,
    signal,
    source.id,
  );
}

export async function updateForkBranch(
  repo: Repository,
  comparison: { branch: string; upstream_oid: string } & (
    | { fork_oid: string; request_id?: never }
    | { fork_oid: null; request_id: string }
  ),
  csrf: string,
) {
  const response = await fetch(endpoint(repo, "fork-sync"), {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      "X-CSRF-Token": csrf,
      "X-Crab-Repository-Id": repo.id,
    },
    body: JSON.stringify(comparison),
  });
  return parseResponse<{ branch: string; commit: string }>(response);
}

export function resumeGitImport(
  id: string,
  token: string | undefined,
  csrf: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  return postGitImport(
    `${gitImportPath(organization)}/${encodeURIComponent(id)}/resume`,
    { token },
    csrf,
    signal,
  );
}

async function postGitImport(
  path: string,
  input:
    | GitImportInput
    | { token?: string }
    | { request_id: string; name: string },
  csrf: string,
  signal: AbortSignal,
  repository?: string,
): Promise<GitImportJob> {
  const response = await fetch(path, {
    method: "POST",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
      "X-CSRF-Token": csrf,
      ...(repository ? { "X-Crab-Repository-Id": repository } : {}),
    },
    body: JSON.stringify(input),
    signal,
  });
  return parseResponse<GitImportJob>(response, signal);
}

export async function gitImportStatus(
  id: string,
  signal: AbortSignal,
  organization?: string,
): Promise<GitImportJob> {
  const result = await request<GitImportJob>(
    `${gitImportPath(organization)}/${encodeURIComponent(id)}`,
    signal,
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
  },
): Loaded<T> & { retry: () => void } {
  const inheritedIdentity = useContext(RequestIdentity);
  const identity = live?.identity ?? inheritedIdentity;
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((value) => value + 1), []);
  const [state, setState] = useState<
    Loaded<T> & {
      url?: string | null;
      repositoryId?: string;
      identity?: string | null;
    }
  >({
    loading: true,
  });
  const watch = live?.interval !== undefined;
  const revision = live?.revision;
  const interval = useEffectEvent((data: T) => live?.interval?.(data) ?? null);
  useEffect(() => {
    if (!url) {
      setState({ loading: false, url, repositoryId, identity });
      return;
    }
    const address = url;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let busy = false;
    let last: T | undefined;
    // Preserve same-address controls during a revision read, and keep denied
    // content hidden until a new response proves the address is available.
    setState((previous) =>
      previous.url === address &&
      previous.repositoryId === repositoryId &&
      previous.identity === identity &&
      (previous.unavailable ||
        (revision !== undefined && previous.data !== undefined))
        ? previous
        : { loading: true, url: address, repositoryId, identity },
    );

    async function read(quiet: boolean) {
      if (busy || controller.signal.aborted || (quiet && document.hidden))
        return;
      busy = true;
      let backedOff = false;
      try {
        const signal = quiet
          ? AbortSignal.any([controller.signal, AbortSignal.timeout(15_000)])
          : controller.signal;
        const result = await load(address, signal, repositoryId, identity);
        if (controller.signal.aborted) return;
        last = result.data;
        setState({
          ...result,
          loading: false,
          url: address,
          repositoryId,
          identity,
        });
      } catch (error) {
        if (controller.signal.aborted) return;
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
            unavailable: denied,
            url: address,
            repositoryId,
            identity,
          });
        } else backedOff = true;
      } finally {
        busy = false;
        if (
          watch &&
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
    void read(false);
    return () => {
      controller.abort();
      clearTimeout(timer);
      if (watch)
        document.removeEventListener("visibilitychange", visibilityChanged);
    };
  }, [url, repositoryId, attempt, load, watch, revision, identity]);
  // Never paint the preceding route's data while the new effect is pending.
  return {
    ...(state.url === url &&
    state.repositoryId === repositoryId &&
    state.identity === identity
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
export function navigate(href: string) {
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
  window.history.pushState(null, "", href);
  window.dispatchEvent(new PopStateEvent("popstate"));
}
export function parentHex(path: string) {
  for (let offset = path.length - 2; offset >= 0; offset -= 2)
    if (path.slice(offset, offset + 2) === "2f") return path.slice(0, offset);
  return "";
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
