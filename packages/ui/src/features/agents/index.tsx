import { useEffect, useRef, useState } from "react";
import {
  ArrowUp,
  Blocks,
  Bot,
  Bug,
  CodeXml,
  FileSearch,
  ListChecks,
  MessageCircleQuestion,
  PencilLine,
  Search,
  TestTubeDiagonal,
  GitBranch,
  GitCommitHorizontal,
  LockKeyhole,
  MessagesSquare,
  Plus,
  Square,
  Trash2,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupTextarea,
} from "@/components/ui/input-group";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import type {
  AgentCapabilities,
  AgentEvent,
  AgentSessionView,
} from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";
import type { CodeThemes } from "@/lib/code-theme";
import { repoHref } from "@/lib/repository-route";
import { retrySeconds, useConversation } from "./conversation";
import { loadChanges, Review, type ReviewChanges } from "./review";
import { useSelectedIssue } from "./issue";
import { AttachFile, useSelectedSource } from "./selection";
import { Transcript } from "./messages";
import { ProfileSettings } from "./profiles";
import { useMediaQuery } from "@/lib/media-query";
import { cn } from "@/lib/utils";

interface Props {
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  repo: Repository;
  account: string;
  csrf: string;
  refs?: Refs;
  id?: string;
  selection: URLSearchParams;
}

type Action = "ask" | "resume" | "check" | "stop" | "delete" | "admin-stop";

function usd(microusd: number) {
  return "$" + (microusd / 1e6).toFixed(6);
}

function sessionDuration(minutes: number) {
  if (minutes % 1440 === 0)
    return minutes === 1440 ? "1 day" : `${minutes / 1440} days`;
  if (minutes % 60 === 0)
    return minutes === 60 ? "1 hour" : `${minutes / 60} hours`;
  return `${minutes} minutes`;
}

function promptError(prompt: string, limit: number) {
  const encoder = new TextEncoder();
  if (prompt.length > limit || encoder.encode(prompt).length > limit)
    return "Keep the prompt within " + limit / 1024 + " KiB of UTF-8 text.";
  if (/\p{Surrogate}/u.test(prompt))
    return "Remove incomplete Unicode characters before sending.";
  // Each prompt must fit in a single replay event, including JSON escapes.
  if (encoder.encode(JSON.stringify(prompt)).length > 30 * 1024)
    return "Shorten the prompt. It exceeds 30 KiB after JSON encoding.";
}

function stored(key: string) {
  try {
    return sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function AnswerForm({
  choices,
  busy,
  send,
}: {
  choices: string[];
  busy: boolean;
  send: (index: number) => void;
}) {
  const [choice, select] = useState<number>();
  return (
    <form
      className="grid max-h-[35dvh] shrink-0 gap-2 overflow-y-auto rounded-xl border p-3 text-sm"
      onSubmit={(e) => {
        e.preventDefault();
        if (choice !== undefined && !busy) send(choice);
      }}
    >
      <fieldset disabled={busy} className="grid min-w-0 gap-1">
        <legend className="mb-1 font-medium">Choose an answer</legend>
        {choices.map((text, index) => (
          <label
            key={index}
            className="flex cursor-pointer items-start gap-2 rounded-lg border px-3 py-2 hover:bg-muted has-checked:border-info has-checked:bg-info/5 has-focus-visible:ring-2 has-focus-visible:ring-ring"
          >
            <input
              type="radio"
              name="choice"
              className="mt-1 accent-info"
              checked={choice === index}
              onChange={() => select(index)}
            />
            <bdi className="[overflow-wrap:anywhere]">{text}</bdi>
          </label>
        ))}
      </fieldset>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          Your answer goes to the model. It cannot approve publication.
        </span>
        <Button type="submit" disabled={busy || choice === undefined}>
          Send answer
        </Button>
      </div>
    </form>
  );
}

export default function Agents(props: Props) {
  const [attempt, setAttempt] = useState(0);
  // Retire every private read and local draft together on manual recovery.
  // A fresh panel checks the profile and access again without reloading Crab.
  return (
    <AgentPanel
      key={attempt}
      {...props}
      onReconnect={() => setAttempt((n) => n + 1)}
    />
  );
}

function AgentPanel({
  theme,
  codeThemes,
  repo,
  account,
  csrf,
  refs,
  id,
  selection,
  onReconnect,
}: Props & { onReconnect: () => void }) {
  const root = repoHref(repo, { view: "agents" });
  const path = "agents/sessions" + (id ? "/" + id : "");
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const {
    detail,
    starting,
    events,
    preview: responsePreview,
    error,
    reconnect,
  } = useConversation(repo, id);
  const caps = useRequest<AgentCapabilities>(
    endpoint(repo, "agents/capabilities"),
    repo.id,
    undefined,
    { interval: () => null },
  );
  const [browsing, setBrowsing] = useState(false);
  const tablet = useMediaQuery("(min-width: 48rem)");
  // A phone can open a session directly. Keep other private titles off
  // the device until the author opens the list, including after a reload.
  const list = useRequest<AgentSessionView[]>(
    !id || tablet || browsing ? endpoint(repo, "agents/sessions") : null,
    repo.id,
    undefined,
    { interval: () => null },
  );
  const refreshList = list.retry;
  const refreshCapabilities = caps.retry;
  const channel = useRef<BroadcastChannel | null>(null);
  useEffect(() => {
    if (typeof BroadcastChannel === "undefined") return;
    // Other tabs can invalidate a view, never authorize it. Only send the
    // affected route ID, and read the new state from the repository owner.
    const updates = new BroadcastChannel("crab.agent." + repo.id);
    channel.current = updates;
    updates.onmessage = ({ data }) => {
      if (typeof data !== "string") return;
      refreshList();
      if (data === "profiles") refreshCapabilities();
      if (id === data || (id && data === "profiles")) reconnect();
    };
    return () => {
      channel.current = null;
      updates.close();
    };
  }, [repo.id, id, refreshList, refreshCapabilities, reconnect]);
  // An idle list must retire private titles and selected answers even
  // without another HTTP read. The open conversation has its own deadline.
  const [, tick] = useState(0);
  const now = Date.now();
  const sessions = list.data?.filter(
    (s) => s.expires_ms > now && s.session_id !== detail?.session_id,
  );
  if (detail && sessions && detail.expires_ms > now) {
    sessions.push(detail);
    sessions.sort((a, b) => b.updated_ms - a.updated_ms);
  }
  const deadline = sessions?.reduce(
    (min, s) => Math.min(min, s.expires_ms),
    Infinity,
  );
  useEffect(() => {
    if (deadline === undefined || !Number.isFinite(deadline)) return;
    const timer = window.setTimeout(
      () => tick((n) => n + 1),
      Math.max(0, deadline - Date.now()),
    );
    return () => window.clearTimeout(timer);
  }, [deadline]);
  const wide = useMediaQuery("(min-width: 1024px)");
  const [showChanges, setShowChanges] = useState(false);
  const focusResult = useRef<((seq: number) => void) | null>(null);
  const fromAnswer = !id && selection.has("from_answer");
  const [mode, setMode] = useState(
    fromAnswer || selection.get("mode") === "develop" ? "develop" : "ask",
  );
  const [chosen, selectProfile] = useState<{ id: string; model: string }>();
  const [query, search] = useState("");
  const models = caps.data?.profiles.filter((p) => p.model_execution) ?? [];
  const develop = id ? detail?.source.develop : mode === "develop";
  const eligible = models.filter(
    (p) => !develop || p.tools.includes("edit_files"),
  );
  const parentId = fromAnswer ? selection.get("from_answer") : null;
  const pinned = id
    ? detail?.profile
    : fromAnswer
      ? sessions?.find((s) => s.session_id === parentId)?.profile
      : chosen?.id;
  // A changing catalog must never redirect a draft to another provider.
  const profile = pinned
    ? eligible.find(
        (p) => p.id === pinned && (!chosen || p.model === chosen.model),
      )
    : eligible[0];
  useEffect(() => {
    if (!id && !fromAnswer && !chosen && profile)
      selectProfile({ id: profile.id, model: profile.model });
  }, [id, fromAnswer, chosen, profile]);
  const answerSeq = Number(selection.get("answer_seq"));
  const [copyAnswer, setCopyAnswer] = useState(false);
  // Resolve the route only against this account's visible sessions. Never
  // accept transcript text, a profile or a replacement tip from a link.
  const parent = fromAnswer
    ? sessions?.find(
        (s) =>
          s.session_id === parentId &&
          s.profile === profile?.id &&
          !s.source.develop &&
          s.status === "completed" &&
          Number.isSafeInteger(answerSeq) &&
          answerSeq > 0 &&
          answerSeq < s.last_seq,
      )
    : undefined;
  const answerPage = useRequest<{ events: AgentEvent[] }>(
    parent
      ? endpoint(repo, "agents/sessions/" + parent.session_id + "/events", {
          after: String(answerSeq - 1),
        })
      : null,
    repo.id,
    undefined,
    // Reauthorize when returning from another tab without polling idle drafts.
    { interval: () => null },
  );
  const answer = answerPage.data?.events[0];
  const selectedText =
    answer?.type === "assistant" && answer.seq === answerSeq
      ? answer.text
      : undefined;
  const caughtUp = detail && events.length === detail.last_seq;
  // A new event can arrive before the queued snapshot is refreshed.
  const active =
    id &&
    (!detail ||
      detail.status === "queued" ||
      detail.status === "running" ||
      events.length > detail.last_seq);
  const changes = useRequest<ReviewChanges>(
    id && develop && caughtUp && !active
      ? endpoint(repo, path + "/changes", { revision: String(detail.revision) })
      : null,
    repo.id,
    loadChanges,
    // Keep a confirmed publication check mounted during a receipt refresh.
    { revision: detail?.revision },
  );
  const [attached, setAttached] = useState<{ path: string; commit: string }>();
  const file = !id && (attached?.path ?? selection.get("from_file"));
  const selectedHead =
    parent?.source.commit ?? attached?.commit ?? selection.get("at");
  const comparison = !id && selection.get("from_comparison");
  const review = !id && selection.get("from_pull");
  const run = !id && selection.get("from_run");
  const [limitLog, setLimitLog] = useState(
    selection.has("from_line") || selection.has("through_line"),
  );
  const initialLine = run && limitLog ? 0 : 1;
  const [start, setStart] = useState(
    Number(selection.get("from_line") ?? initialLine),
  );
  const [end, setEnd] = useState(
    Number(selection.get("through_line") ?? initialLine),
  );
  const logRange =
    run && !file && !comparison && !review && limitLog
      ? { start, end }
      : undefined;
  const invalidRange =
    (!!file || !!logRange) &&
    (!Number.isSafeInteger(start) ||
      !Number.isSafeInteger(end) ||
      start < 1 ||
      end < start ||
      end - start >= 100);
  const fileRange = file ? { path: file, start, end } : undefined;
  const attachment = fileRange
    ? { kind: "file", ...fileRange }
    : comparison
      ? {
          kind: "comparison",
          pull: Number(comparison),
          base: selection.get("review_base"),
        }
      : review
        ? {
            kind: "review",
            pull: Number(review),
            thread: Number(selection.get("thread")),
            version: Number(selection.get("version")),
            base: selection.get("review_base"),
          }
        : run
          ? {
              kind: "failure",
              run,
              attempt: Number(selection.get("attempt")),
              job: selection.get("job"),
              cursor: Number(selection.get("cursor")),
              range: logRange,
              comparison: selection.has("failed_pull")
                ? {
                    pull: Number(selection.get("failed_pull")),
                    base: selection.get("review_base"),
                    tested: selection.get("tested"),
                  }
                : undefined,
            }
          : parent
            ? { kind: "answer", session: parent.session_id, seq: answerSeq }
            : undefined;
  const [selectedBranch, choose] = useState(selection.get("from_branch") ?? "");
  const branch = parent?.source.branch ?? selectedBranch;
  const branches =
    refs?.refs.filter((r) => r.name.startsWith("refs/heads/")) ?? [];
  const ref =
    branches.find((r) => r.name === (branch || refs?.head?.name)) ??
    (!branch ? branches[0] : undefined);
  const [prompt, edit] = useState("");
  const [operation, setOperation] = useState<Action>();
  const busy = operation !== undefined;
  const [notice, setNotice] = useState("");
  const [stopId, setStopId] = useState("");
  const [stopAccepted, setStopAccepted] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const key = JSON.stringify(["crab.agent", account, repo.id, id]);
  const [pending, setPending] = useState(() => stored(key));
  const [original, setOriginal] = useState<{ body: string; resume: boolean }>();
  const [delay, setDelay] = useState(0);
  // Only unlock recovery controls. A timer must never repeat a paid write.
  useEffect(() => {
    if (!delay) return;
    const timer = window.setTimeout(() => setDelay(0), delay * 1000);
    return () => window.clearTimeout(timer);
  }, [delay]);
  const last = events.at(-1);
  const head = id ? detail?.source.commit : ref?.oid;
  const issueNumber = id
    ? detail?.source.issue
    : Number(selection.get("from_issue")) || null;
  const issueVersion = id
    ? detail?.source.issue_version
    : Number(selection.get("issue_version")) || null;
  const issue = useSelectedIssue(repo, issueNumber, issueVersion, !id);
  const source = useSelectedSource(
    repo,
    csrf,
    attachment &&
      !fromAnswer &&
      profile &&
      !pending &&
      !invalidRange &&
      branch &&
      head &&
      head === selectedHead &&
      caps.data?.disabled_reason !== "draining" &&
      (attachment.kind === "file" || repo.agent_review_context)
      ? JSON.stringify({
          profile: profile.id,
          branch,
          expected_head: head,
          selection: attachment,
        })
      : null,
    head,
    fileRange ?? logRange,
  );
  // A refreshed ref cannot silently move a manually selected excerpt.
  const moved = !!attached && head !== attached.commit;
  const sourceBlocked = moved || source.blocked;
  const promptIssue = promptError(
    prompt,
    profile?.limits.prompt_bytes ?? 16384,
  );
  const canSendPrompt = !promptIssue && !!prompt.trim();
  const sessionLink = (agent: string) =>
    repoHref(repo, { view: "agents", agent });
  const invalidAnswer = fromAnswer && !copyAnswer;
  function clear(requestId: string) {
    if (stored(key) === requestId) {
      try {
        sessionStorage.removeItem(key);
      } catch {
        setNotice("The saved request identifier could not be removed.");
      }
    }
    setOriginal(undefined);
    setPending(null);
    setDelay(0);
  }

  useEffect(() => {
    if (
      id &&
      pending &&
      events.some(
        (e) =>
          (e.type === "user" ||
            e.type === "resumed" ||
            e.type === "answered") &&
          e.request_id === pending,
      )
    ) {
      clear(pending);
      edit("");
      setNotice("");
    }
  }, [events, pending, id]);

  async function dispatch(action: Action, choice?: number) {
    if (
      busy ||
      (delay && (action === "check" || action === "ask")) ||
      (action === "ask" && !pending && sourceBlocked) ||
      (issue.blocked && !pending && (action === "ask" || action === "resume"))
    )
      return;
    const lifetime = capture();
    const headers = {
      "Content-Type": "application/json",
      "X-CSRF-Token": csrf,
      "X-Crab-Repository-Id": repo.id,
    };
    setOperation(action);
    setNotice("");
    try {
      if (action === "admin-stop") {
        const target = stopId.trim();
        if (
          !window.confirm(
            "Stop session " +
              target +
              "? Its author will lose access to this conversation.",
          )
        )
          return;
        setStopAccepted(false);
        const response = await lifetime.fetch(
          endpoint(
            repo,
            "agents/admin/sessions/" + encodeURIComponent(target) + "/cancel",
          ),
          { method: "POST", headers },
        );
        if (response.status !== 202)
          throw new Error(
            "Could not confirm the stop request. Check your access and retry.",
          );
        setStopId("");
        setStopAccepted(true);
        channel.current?.postMessage(target.toLowerCase());
        refreshList();
        return;
      }
      if (action === "stop" || action === "delete") {
        const deleting = action === "delete";
        const response = await lifetime.fetch(
          endpoint(repo, path + (deleting ? "" : "/cancel")),
          { method: deleting ? "DELETE" : "POST", headers },
        );
        if (response.status === 403 || response.status === 404) reconnect();
        if (!response.ok)
          throw new Error(
            "Could not confirm the change. Reload to check the session.",
          );
        channel.current?.postMessage(id);
        if (pending) clear(pending);
        navigate(root);
        return;
      }
      if (action === "check" && id) {
        reconnect();
        return;
      }
      const requestId = pending ?? crypto.randomUUID();
      const check = action === "check";
      const resume = original?.resume ?? action === "resume";
      const body =
        original?.body ??
        JSON.stringify(
          id
            ? {
                request_id: requestId,
                revision: detail?.revision,
                prompt: resume ? undefined : prompt,
                choice,
              }
            : {
                request_id: requestId,
                mode,
                profile: profile?.id,
                expected_model: profile?.model,
                branch: ref?.name,
                expected_head: ref?.oid,
                prompt,
                issue: issueNumber,
                issue_version: issueVersion,
                selection: attachment,
              },
        );
      if (!check && !pending) {
        try {
          sessionStorage.setItem(key, requestId);
        } catch {
          throw new Error(
            "Allow browser session storage to save a recovery ID before sending.",
          );
        }
        setPending(requestId);
        setOriginal({ body, resume });
      }
      const target = check
        ? "agents/submissions/" + encodeURIComponent(requestId)
        : path + (id ? (resume ? "/resume" : "/turns") : "");
      const response = await lifetime.fetch(
        endpoint(repo, target),
        check ? { headers } : { method: "POST", headers, body },
      );
      if (id && (response.status === 403 || response.status === 404))
        reconnect();
      if (
        !check &&
        response.headers.get("x-crab-write-outcome") === "rejected"
      ) {
        clear(requestId);
        if (issue.valid && response.status === 409) issue.retry();
        if (response.status === 413)
          throw new Error("Shorten the prompt before sending again.");
        if (!id && response.status === 503)
          throw new Error("New conversations are paused for maintenance.");
        throw new Error(
          response.status === 409
            ? issue.valid && !id
              ? "The branch or issue changed. Review the current source before sending."
              : "The branch or conversation changed. Reload and review before sending."
            : "Submission rejected. Check the selected source and budget.",
        );
      }
      if (!response.ok || (!check && response.status !== 202)) {
        setDelay(retrySeconds(response));
        throw new Error(
          "Submission unconfirmed. Check its status before starting another.",
        );
      }
      const saved = await lifetime.read<{
        session_id: string;
        request_id?: string;
      }>(() => response.json());
      // Only the admission lookup echoes the submission ID. Keep the
      // original request recoverable if the receipt belongs to another tab.
      if (check && saved.request_id !== requestId)
        throw new Error("Could not verify the submission ID.");
      if (
        typeof saved.session_id !== "string" ||
        !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(
          saved.session_id,
        ) ||
        saved.session_id === "00000000-0000-0000-0000-000000000000" ||
        (id && id !== saved.session_id)
      )
        throw new Error("Could not verify the session ID.");
      clear(requestId);
      edit("");
      if (!id) navigate(sessionLink(saved.session_id));
      else reconnect();
    } catch (err) {
      if (lifetime.current())
        setNotice(
          err instanceof Error ? err.message : "Submission unconfirmed.",
        );
    } finally {
      if (lifetime.current()) setOperation(undefined);
    }
  }

  const denied = changes.unavailable && changes.error;
  if (error || caps.error || list.error || denied)
    return (
      <div role="alert" className="notice">
        <p>{error || caps.error || list.error || denied}</p>
        <Button variant="outline" onClick={onReconnect}>
          Reconnect
        </Button>
        <Link href={root}>All conversations</Link>
      </div>
    );
  if (
    !id &&
    (selection.has("from_issue") || selection.has("issue_version")) &&
    !issue.valid
  ) {
    return <p role="alert">Reopen the issue and select its current version.</p>;
  }
  if ((comparison || review || run) && !repo.agent_review_context) {
    return (
      <p role="alert">
        This repository does not allow sharing review or job details with the
        model.
      </p>
    );
  }
  if (fromAnswer && !pending) {
    if (caps.loading || list.loading || (parent && answerPage.loading))
      return <p role="status">Loading the selected answer…</p>;
    if (!selectedText || attachment?.kind !== "answer" || issueNumber)
      return (
        <p role="alert">
          This answer is unavailable.{" "}
          <Link className="underline" href={root}>
            Return to conversations
          </Link>
        </p>
      );
  }
  if (
    attachment &&
    !attached &&
    refs &&
    !pending &&
    (!branch || !ref || ref.oid !== selectedHead)
  ) {
    return (
      <p role="alert">
        The branch changed. Reopen the source to select its current version.
      </p>
    );
  }
  if (caps.loading) return <p role="status">Checking agent availability…</p>;
  const settings = !id && repo.can_admin && (
    <ProfileSettings
      repo={repo}
      csrf={csrf}
      refresh={() => {
        refreshCapabilities();
        refreshList();
        channel.current?.postMessage("profiles");
      }}
    />
  );
  if (!profile)
    return (
      <div className="notice">
        <p role="alert">
          {caps.data?.disabled_reason === "repository_policy"
            ? "Crab Agent is disabled by the repository’s profile settings."
            : "Crab Agent is unavailable for this repository. Check the approved profile and server readiness."}
        </p>
        {!id && !fromAnswer && chosen && eligible.length > 0 && !pending && (
          <Button variant="outline" onClick={() => selectProfile(undefined)}>
            Review available models
          </Button>
        )}
        {settings}
      </div>
    );
  const draining = caps.data?.disabled_reason === "draining";
  const currentChanges =
    caughtUp && develop && changes.data?.revision === detail.revision
      ? changes.data
      : undefined;
  const saved = currentChanges?.files.length ? currentChanges : undefined;
  const reviewing = !!saved && !wide && showChanges;
  const split = !!saved && wide;
  const limits = profile.limits;
  const usage = detail?.usage;
  const expiry = detail && new Date(detail.expires_ms);
  // The snapshot's saved usage can lag an active reservation. Only show
  // remaining capacity at a confirmed pause between model requests.
  const settled =
    caughtUp &&
    !pending &&
    !busy &&
    (detail.status === "waiting" || detail.status === "completed");
  // A pre-dispatch hold and a possible provider charge have different
  // consequences. A saved decision already contributes to recorded usage.
  const interruption = last?.type === "interrupted" ? last.reason : undefined;
  const reservation =
    interruption === "unconfirmed_charge" ||
    interruption === "reservation_unconfirmed"
      ? events.at(-2)
      : undefined;
  const filter = query.trim().toLowerCase();
  const matches = sessions?.filter((s) =>
    [
      s.title,
      s.source.branch,
      s.source.commit,
      s.profile,
      s.status,
      s.source.develop ? "develop" : "ask",
    ].some((field) => field.toLowerCase().includes(filter)),
  );
  const conversationList = (
    <div className="grid min-w-0 gap-1">
      {!!sessions?.length && (
        <div className="relative mb-1">
          <Search
            aria-hidden
            className="absolute top-2 left-2 size-4 text-muted-foreground"
          />
          <Input
            type="search"
            autoComplete="off"
            aria-label="Filter conversations"
            placeholder="Find conversations"
            className="pl-8"
            value={query}
            onChange={(e) => search(e.target.value)}
          />
        </div>
      )}
      {list.loading && !sessions && <p role="status">Loading conversations…</p>}
      {matches?.map((s) => (
        <Link
          key={s.session_id}
          href={sessionLink(s.session_id)}
          onClick={() => setBrowsing(false)}
          aria-current={id === s.session_id ? "page" : undefined}
          className="min-w-0 rounded-lg px-3 py-2 text-sm hover:bg-muted aria-current:bg-info/5 aria-current:ring-1 aria-current:ring-inset aria-current:ring-info/20"
        >
          <span className="block truncate font-medium">{s.title}</span>
          <span className="mt-1 flex items-center gap-1.5 text-xs text-muted-foreground">
            <span
              aria-hidden
              className={cn(
                "size-1.5 rounded-full bg-muted-foreground",
                s.status === "completed" && "bg-success",
                s.status === "running" && "bg-info motion-safe:animate-pulse",
                (s.status === "waiting" || s.status === "interrupted") &&
                  "bg-warning",
              )}
            />
            {s.status} · {s.source.develop ? "Develop" : "Ask"} ·{" "}
            {s.source.commit.slice(0, 8)}
          </span>
          <span className="block truncate text-xs text-muted-foreground">
            {s.profile} · {s.source.branch.replace(/^refs\/heads\//, "")}
          </span>
        </Link>
      ))}
      {!!sessions?.length && !matches?.length && (
        <p role="status" className="py-2 text-sm text-muted-foreground">
          No matching conversations.
        </p>
      )}
      {sessions?.length === 0 && (
        <p className="py-2 text-sm text-muted-foreground">
          No private conversations yet.
        </p>
      )}
    </div>
  );
  const reviewPane = detail && saved && (
    <Review
      key={saved.digest}
      theme={theme}
      codeThemes={codeThemes}
      account={account}
      repo={repo}
      csrf={csrf}
      detail={detail}
      changes={saved}
      commandsAvailable={profile.tools.includes("run_command")}
      showResult={(seq) => {
        // On phones the hidden transcript needs layout before it can scroll.
        setShowChanges(false);
        requestAnimationFrame(() => focusResult.current?.(seq));
      }}
      events={events}
      issueBlocked={issue.blocked && !saved.request_id}
      reload={() => {
        changes.retry();
        if (issue.valid && !saved.request_id) issue.retry();
      }}
      reconnect={reconnect}
    />
  );
  return (
    <section
      aria-label="Crab Agent"
      className={cn(
        "mx-auto grid w-full min-w-0 gap-4",
        id && "h-[max(28rem,calc(100dvh-10rem))] grid-rows-[minmax(0,1fr)]",
        split
          ? "grid-cols-[minmax(0,4fr)_minmax(0,5fr)] xl:grid-cols-[12rem_minmax(0,4fr)_minmax(0,5fr)]"
          : "max-w-6xl md:grid-cols-[14rem_minmax(0,1fr)]",
      )}
    >
      <aside
        aria-label="Private conversations"
        className={cn(
          "min-w-0",
          id
            ? "min-h-0 overflow-y-auto"
            : "max-md:order-last max-md:border-t max-md:pt-4 md:border-r md:pr-4",
          id && (split ? "hidden xl:block" : "hidden md:block"),
        )}
      >
        <div className="mb-3 flex items-center justify-between gap-2">
          <h2 className="text-sm font-semibold">Conversations</h2>
          {!draining && (
            <Button asChild size="sm" variant="outline">
              <Link href={root}>
                <Plus /> New
              </Link>
            </Button>
          )}
        </div>
        {!browsing && conversationList}
        {settings}
        {!id && repo.can_admin && (
          <details className="mt-5 text-sm">
            <summary className="cursor-pointer">Stop a session by ID</summary>
            <form
              className="mt-3 grid min-w-0 gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                void dispatch("admin-stop");
              }}
            >
              <p className="text-muted-foreground">
                Admins can stop a session without opening the conversation. Ask
                the author for the ID at the end of its URL.
              </p>
              <label htmlFor="stop-session">Session ID</label>
              <Input
                id="stop-session"
                required
                pattern="[a-fA-F0-9]{8}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{12}"
                disabled={busy}
                value={stopId}
                onChange={(e) => setStopId(e.target.value)}
              />
              <Button type="submit" variant="outline" disabled={busy}>
                Stop session
              </Button>
              {stopAccepted && (
                <p role="status">
                  Stop request accepted for any matching session.
                </p>
              )}
            </form>
          </details>
        )}
      </aside>
      <div
        className={cn(
          "flex min-h-0 min-w-0 flex-col gap-3 max-md:px-2",
          !id && "mx-auto w-full max-w-3xl md:py-6",
        )}
      >
        {id && (
          <div
            className={cn(
              "flex flex-wrap items-center justify-between gap-2 text-sm",
              split ? "xl:hidden" : !saved && "md:hidden",
            )}
          >
            <Dialog open={browsing} onOpenChange={setBrowsing}>
              <DialogTrigger asChild>
                <Button
                  variant="ghost"
                  size="sm"
                  className={cn(!split && "md:hidden")}
                >
                  <MessagesSquare aria-hidden="true" />
                  <span className="max-[400px]:sr-only">Conversations</span>
                </Button>
              </DialogTrigger>
              <DialogContent className="max-h-[85dvh] grid-rows-[auto_auto_minmax(0,1fr)_auto]">
                <DialogTitle className="pr-7">
                  Private conversations
                </DialogTitle>
                <DialogDescription>
                  Close to return to this session. Switching conversations
                  discards unsent text.
                </DialogDescription>
                <div className="min-h-0 overflow-y-auto overscroll-contain p-1">
                  {conversationList}
                </div>
                <Link className="w-fit underline" href={root}>
                  All conversations
                </Link>
              </DialogContent>
            </Dialog>
            {saved && !wide && (
              <Button
                variant="outline"
                size="sm"
                className="ml-auto"
                onClick={() => setShowChanges(!reviewing)}
              >
                {reviewing
                  ? "Conversation"
                  : `Review changes (${saved.files.length})`}
              </Button>
            )}
          </div>
        )}
        <header className="flex min-w-0 flex-wrap items-center gap-3">
          <span
            className={cn(
              "rounded-xl bg-info/10 text-info",
              id ? "p-1.5" : "p-2",
            )}
          >
            <Bot aria-hidden="true" size={id ? 19 : 24} />
          </span>
          <h1
            title={detail?.title}
            className={cn(
              "min-w-0 flex-1 truncate font-semibold",
              id ? "text-lg" : "text-2xl tracking-tight max-[370px]:text-xl",
            )}
          >
            {detail?.title ??
              (id
                ? "Crab Agent"
                : develop
                  ? "Develop with Crab Agent"
                  : "Ask Crab Agent")}
          </h1>
          {id &&
            (starting || detail) &&
            (active ? (
              <Button
                variant="outline"
                disabled={busy}
                onClick={() => dispatch("stop")}
              >
                <Square /> {operation === "stop" ? "Stopping…" : "Stop"}
              </Button>
            ) : (
              <Button variant="ghost" onClick={() => setConfirm(true)}>
                <Trash2 /> Delete
              </Button>
            ))}
        </header>
        {!id && !fromAnswer && (
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <div
              role="group"
              aria-label="Mode"
              className="flex gap-1 rounded-xl bg-muted p-1"
            >
              <Button
                aria-pressed={!develop}
                variant={!develop ? "default" : "ghost"}
                disabled={!!pending || busy}
                onClick={() => setMode("ask")}
              >
                <MessageCircleQuestion /> Ask
              </Button>
              {models.some((model) => model.tools.includes("edit_files")) && (
                <Button
                  aria-pressed={!!develop}
                  variant={develop ? "default" : "ghost"}
                  disabled={
                    !!pending || busy || !profile.tools.includes("edit_files")
                  }
                  onClick={() => setMode("develop")}
                >
                  <CodeXml /> Develop
                </Button>
              )}
            </div>
            <p className="m-0 min-w-0 flex-1 basis-64 text-sm text-muted-foreground">
              {develop
                ? "Review private changes before publishing a branch and draft pull request."
                : profile.tools.includes("edit_files")
                  ? "Explore the code and plan changes in read-only mode."
                  : models.some((p) => p.tools.includes("edit_files"))
                    ? "This profile is read-only. Choose a profile with editing enabled to develop."
                    : "Explore the code and plan changes in read-only mode."}
            </p>
          </div>
        )}
        {confirm && (
          <div className="flex flex-wrap items-center gap-2 rounded-lg border p-3 text-sm">
            <span>Delete this conversation and its private history?</span>
            <Button variant="outline" onClick={() => setConfirm(false)}>
              Keep
            </Button>
            <Button
              variant="destructive"
              disabled={busy}
              onClick={() => dispatch("delete")}
            >
              Delete conversation
            </Button>
          </div>
        )}
        <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm">
          <GitBranch size={16} />
          {id ? (
            <span title={detail?.source.branch} className="min-w-0 truncate">
              {detail?.source.branch.replace(/^refs\/heads\//, "")}
            </span>
          ) : branches.length ? (
            <FieldSelect
              label="Branch"
              className="max-w-full"
              disabled={busy || !!pending || !!attachment}
              value={ref?.name ?? ""}
              onValueChange={choose}
              options={branches.map((b) => ({
                value: b.name,
                label: b.name.slice(11),
              }))}
            />
          ) : (
            <span>
              {refs
                ? "A branch is required to ask a question."
                : "Loading branches…"}
            </span>
          )}
          {!id && branch && refs && !ref && !attachment && (
            <p role="alert">
              The selected branch is unavailable. Choose a branch before
              sending.
            </p>
          )}
          {head && (
            <Link
              href={repoHref(repo, { view: "commit", rev: head })}
              aria-label={`Commit ${head}`}
              className={cn(
                "inline-flex min-w-0 items-center gap-1 font-mono text-xs hover:underline",
                !id && "max-sm:order-last",
              )}
            >
              <GitCommitHorizontal size={15} />
              <span className="break-all" title={head}>
                {id ? head.slice(0, 10) : head}
              </span>
            </Link>
          )}
          {issueNumber && (
            <Link
              className="underline"
              href={repoHref(repo, {
                view: "issues",
                issue: String(issueNumber),
              })}
            >
              Issue #{issueNumber} · version {issueVersion}
            </Link>
          )}
          {!id &&
            ref &&
            !busy &&
            !pending &&
            !draining &&
            !attachment &&
            !fromAnswer && (
              <AttachFile
                key={ref.oid}
                attach={(path) => {
                  choose(ref.name);
                  setStart(1);
                  setEnd(100);
                  setAttached({ path, commit: ref.oid });
                }}
              />
            )}
          {attached && (
            <Button
              size="sm"
              variant="outline"
              disabled={busy || !!pending}
              onClick={() => setAttached(undefined)}
            >
              Remove attachment
            </Button>
          )}
        </div>
        {moved && !pending && (
          <p role="alert">
            The branch changed. Remove the attachment and select the file again.
          </p>
        )}
        {issue.preview}
        {fromAnswer && parent && selectedText && (
          <section
            aria-label="Selected Ask answer"
            className="grid min-w-0 gap-3 rounded-xl border p-4 text-sm"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h2 className="font-medium">Selected answer</h2>
              <Link className="underline" href={sessionLink(parent.session_id)}>
                Back to Ask
              </Link>
            </div>
            <blockquote
              tabIndex={0}
              className="max-h-[28dvh] overflow-y-auto rounded-md bg-muted p-3 whitespace-pre-wrap [overflow-wrap:anywhere]"
            >
              {selectedText}
            </blockquote>
            <label className="flex items-start gap-2">
              <input
                type="checkbox"
                className="mt-1"
                checked={copyAnswer}
                disabled={busy || !!pending || draining}
                onChange={(event) => setCopyAnswer(event.target.checked)}
              />
              Copy this answer into a new Develop conversation. It will go to
              the model and stay in Develop if I delete the original Ask.
            </label>
          </section>
        )}
        {attachment?.kind === "comparison" && (
          <p className="text-sm [overflow-wrap:anywhere]">
            Share up to 64 changed paths and change types from PR #
            {attachment.pull} since its merge base. Base branch tip{" "}
            {attachment.base}. The agent can read files on the selected head.
          </p>
        )}
        {attachment?.kind === "review" && (
          <p className="text-sm [overflow-wrap:anywhere]">
            Share the published comment from PR #{attachment.pull}, thread #
            {attachment.thread}, version {attachment.version}. Base commit{" "}
            {attachment.base}.
          </p>
        )}
        {attachment?.kind === "failure" && (
          <>
            <p className="text-sm [overflow-wrap:anywhere]">
              Failed job {attachment.job}, run {attachment.run}, attempt{" "}
              {attachment.attempt}, page {attachment.cursor}. Redactions remain
              in place.
              {attachment.comparison && (
                <>
                  {" "}
                  PR #{attachment.comparison.pull} tested merge{" "}
                  {attachment.comparison.tested} against base{" "}
                  {attachment.comparison.base}. The agent starts from the PR
                  head.
                </>
              )}
            </p>
            <label className="flex items-start gap-2 text-sm">
              <input
                type="checkbox"
                className="mt-1"
                checked={limitLog}
                disabled={busy || !!pending}
                onChange={(event) => setLimitLog(event.target.checked)}
              />
              Share selected log lines only
            </label>
            {!limitLog && (
              <p className="text-sm text-muted-foreground">
                Share rendered output from this page and up to four annotations.
                Crab includes stderr first and stops at 100 lines or 4 KiB.
              </p>
            )}
          </>
        )}
        {(file || logRange) && (
          <fieldset
            disabled={busy || !!pending}
            className="flex flex-wrap items-center gap-3 text-sm"
          >
            <legend className="mb-2 font-mono [overflow-wrap:anywhere]">
              {file ||
                "Use the line numbers on this Actions page. Page annotations are excluded."}
            </legend>
            <label>
              From line{" "}
              <input
                autoFocus={!!attached}
                type="number"
                className="w-20 rounded border bg-transparent p-1"
                min={1}
                value={start || ""}
                onChange={(e) => setStart(Number(e.target.value))}
              />
            </label>
            <label>
              Through line{" "}
              <input
                type="number"
                className="w-20 rounded border bg-transparent p-1"
                min={start}
                max={start + 99}
                value={end || ""}
                onChange={(e) => setEnd(Number(e.target.value))}
              />
            </label>
            <p role={invalidRange ? "alert" : undefined}>
              Attach up to 100 lines and 4 KiB of source text.
            </p>
          </fieldset>
        )}
        {source.preview}
        <div
          className={cn(
            "flex min-w-0 flex-col gap-2",
            id && "min-h-0 flex-1",
            reviewing && "hidden",
          )}
        >
          {id && (
            <Transcript
              ref={focusResult}
              events={events}
              preview={responsePreview}
              active={!!active}
              phase={
                starting
                  ? "Starting conversation…"
                  : !detail
                    ? "Checking conversation access…"
                    : detail.status === "queued" && caughtUp
                      ? "Queued for a worker…"
                      : undefined
              }
              developHref={
                !develop &&
                !busy &&
                !pending &&
                !draining &&
                caughtUp &&
                detail.status === "completed" &&
                profile.tools.includes("edit_files")
                  ? (seq) =>
                      repoHref(repo, {
                        view: "agents",
                        from_answer: id,
                        answer_seq: String(seq),
                      })
                  : undefined
              }
              status={
                detail?.status === "interrupted"
                  ? "Turn interrupted"
                  : detail?.status === "waiting"
                    ? "Waiting for your answer"
                    : changes.loading
                      ? "Loading changes for review…"
                      : changes.error
                        ? "Review unavailable"
                        : changes.data?.request_id
                          ? "Conversation closed for edits"
                          : detail?.remaining_turns === 0
                            ? "Turn limit reached"
                            : "Ready for a follow-up"
              }
            />
          )}
          {changes.error && (
            <p role="alert">
              Could not load the saved changes.{" "}
              <Button variant="outline" onClick={changes.retry}>
                Retry
              </Button>
            </p>
          )}
          {currentChanges &&
            !saved &&
            currentChanges.workspace_revision > 0 && (
              <p role="status" className="text-sm text-muted-foreground">
                All edits were undone. There are no changes to publish.
              </p>
            )}
          <div
            className={cn(
              "grid min-w-0 gap-1.5 text-xs leading-5 text-muted-foreground [&_p]:m-0",
              !id && "rounded-xl bg-muted/60 px-3 py-2",
              id && "max-h-[26dvh] overflow-y-auto border-t pt-2",
              id && !detail && "hidden",
            )}
          >
            {!id && (
              <p className="[overflow-wrap:anywhere]">
                Prompts, conversation and selected source excerpts go to{" "}
                <strong className="font-medium text-foreground">
                  {profile.destination}
                </strong>
                . {profile.retention}
              </p>
            )}
            {!id && develop && (
              <p>
                {profile.tools.includes("run_command")
                  ? "Offline commands can read the checkout. Output goes to the model. Selected files can be imported for review."
                  : "Text edits only. No command execution."}{" "}
                Publication requires approval.
              </p>
            )}
            <details>
              <summary className="cursor-pointer rounded-md py-1">
                <LockKeyhole size={13} className="mr-1 inline" />
                <span className="font-medium text-foreground">
                  Private {develop ? "Develop" : "Ask"} · {profile.model}
                </span>
                {" · "}
                {id && <>{usd(usage?.microusd ?? 0)} recorded of </>}
                {usd(limits.spend_microusd)} USD per conversation
                {reservation?.type === "reserved" && (
                  <span className="font-medium text-foreground">
                    {" "}
                    · Up to {usd(reservation.maximum.microusd)}{" "}
                    {interruption === "reservation_unconfirmed"
                      ? "may be held"
                      : "unconfirmed"}
                  </span>
                )}{" "}
                · Limits
              </summary>
              <div className="grid gap-1 rounded-lg bg-muted p-3 [overflow-wrap:anywhere]">
                {id && (
                  <p>
                    Prompts, conversation and selected source excerpts go to{" "}
                    {profile.destination}. {profile.retention}
                  </p>
                )}
                <p>
                  {develop
                    ? profile.tools.includes("run_command")
                      ? "Offline commands · Console output goes to the model"
                      : "Private edits"
                    : "Read only"}
                  {" · "}
                  {expiry ? (
                    <time dateTime={expiry.toISOString()}>
                      Expires {expiry.toLocaleString()}
                    </time>
                  ) : (
                    <>{sessionDuration(limits.session_minutes)} from creation</>
                  )}
                </p>
                {limits.session_minutes * 60 > limits.queued_seconds && (
                  <p>
                    A queued turn waits up to {limits.queued_seconds / 60}{" "}
                    minutes for a worker. Waiting and review count toward
                    expiry.
                  </p>
                )}
                {develop && limits.command_seconds != null && (
                  <p>
                    Each offline command can run for up to{" "}
                    {limits.command_seconds} seconds or until the session
                    expires, whichever comes first.
                  </p>
                )}
                <p>
                  Tool attempts ·{" "}
                  {detail ? (
                    <>
                      {detail.tool_calls} of {limits.tool_calls} used
                      {settled
                        ? ` · ${limits.tool_calls - detail.tool_calls} left`
                        : active && " at last refresh"}
                    </>
                  ) : (
                    <>{limits.tool_calls} maximum</>
                  )}
                  . Retrying a tool can use another attempt.
                </p>
                <p>
                  {(usage?.input ?? 0).toLocaleString()} /{" "}
                  {limits.input_tokens.toLocaleString()} input tokens ·{" "}
                  {usage?.output ?? 0} / {limits.output_tokens} output tokens
                </p>
                {settled && usage && (
                  <p>
                    Remaining in this conversation ·{" "}
                    {!changes.data?.request_id && (
                      <>
                        {detail.remaining_turns}{" "}
                        {detail.remaining_turns === 1 ? "turn" : "turns"} ·{" "}
                      </>
                    )}
                    {(limits.input_tokens - usage.input).toLocaleString()} input
                    tokens ·{" "}
                    {(limits.output_tokens - usage.output).toLocaleString()}{" "}
                    output tokens ·{" "}
                    {usd(limits.spend_microusd - usage.microusd)} USD. Shared
                    budgets can limit the next request.
                  </p>
                )}
                {limits.organization_spend_microusd != null &&
                  limits.organization_actor_spend_microusd != null && (
                    <p>
                      Shared across this organization’s repositories ·{" "}
                      {usd(limits.organization_spend_microusd)} total ·{" "}
                      {usd(limits.organization_actor_spend_microusd)} per
                      person. Pending requests count toward both limits.
                    </p>
                  )}
              </div>
            </details>
            {usage && (
              <meter
                className="block h-1.5 w-full"
                aria-label="Recorded spend in USD"
                min={0}
                max={limits.spend_microusd / 1e6}
                value={usage.microusd / 1e6}
              />
            )}
          </div>
          {notice && (
            <p role="alert" className="text-sm text-destructive">
              {notice}
            </p>
          )}
          {detail?.status === "waiting" &&
            last?.type === "waiting" &&
            last.seq === detail.revision &&
            !pending && (
              <AnswerForm
                key={last.seq}
                choices={last.choices}
                busy={busy || issue.blocked}
                send={(choice) => dispatch("resume", choice)}
              />
            )}
          {caughtUp && detail.resumable && !pending && (
            <div className="flex flex-wrap items-center gap-2 text-sm">
              <Button
                variant="outline"
                disabled={busy || issue.blocked}
                onClick={() => dispatch("resume")}
              >
                Resume from checkpoint
              </Button>
              <span>
                {interruption === "settlement_unconfirmed"
                  ? "Crab will retry the budget update and reuse the saved response."
                  : "Saved results are reused."}{" "}
                New model calls count against your budget.
              </span>
            </div>
          )}
          {!id && (operation === "ask" || operation === "check") && (
            <p role="status" className="text-sm text-muted-foreground">
              {operation === "ask"
                ? "Confirming the selected source and submission…"
                : "Checking submission…"}
            </p>
          )}
          {pending && !busy && (
            <div className="flex flex-wrap items-center gap-2 text-sm">
              <span role="status">
                {delay
                  ? `Server busy. Wait ${delay} ${delay === 1 ? "second" : "seconds"} before checking or retrying.`
                  : "Submission unconfirmed."}
              </span>
              {!original && (
                <Button
                  variant="outline"
                  onClick={() => {
                    if (
                      window.confirm(
                        "Forget this recovery ID? An accepted request can still finish and incur charges.",
                      )
                    )
                      clear(pending);
                  }}
                >
                  Forget recovery ID
                </Button>
              )}
              <Button
                variant="outline"
                disabled={!!delay}
                onClick={() => dispatch("check")}
              >
                Check submission
              </Button>
              {original && (
                <Button
                  variant="outline"
                  disabled={!!delay}
                  onClick={() => dispatch("ask")}
                >
                  Retry original request
                </Button>
              )}
            </div>
          )}
          {draining && (
            <p role="status" className="notice">
              New conversations are paused for maintenance. You can still open
              existing conversations.
            </p>
          )}
          {((!id && !draining) ||
            (caughtUp &&
              detail.status === "completed" &&
              detail.remaining_turns > 0 &&
              (!develop || (changes.data && !changes.data.request_id)))) && (
            <form
              className={cn(
                "grid min-w-0 shrink-0 grid-cols-1 gap-2",
                id && "sticky bottom-2",
              )}
              onSubmit={(event) => {
                event.preventDefault();
                if (
                  !pending &&
                  canSendPrompt &&
                  !invalidRange &&
                  !invalidAnswer &&
                  head
                )
                  void dispatch("ask");
              }}
            >
              <label htmlFor="agent-prompt" className="sr-only">
                {id
                  ? "Follow-up"
                  : develop
                    ? "Development request"
                    : "Question"}
              </label>
              {!id && !prompt && !busy && !pending && (
                <div
                  className="order-last flex flex-wrap gap-1.5 pt-1"
                  role="group"
                  aria-label="Prompt starters"
                >
                  {(develop
                    ? ([
                        [
                          Bug,
                          "Fix a bug",
                          "Identify the cause and propose a minimal fix with a regression test. The problem is ",
                        ],
                        [
                          TestTubeDiagonal,
                          "Add tests",
                          "Find untested behavior and add focused regression tests for ",
                        ],
                        [
                          PencilLine,
                          "Implement",
                          "Propose a small, reviewable change that implements ",
                        ],
                      ] as const)
                    : ([
                        [
                          FileSearch,
                          "Explain code",
                          "Trace the implementation from entry point to observable behavior. Cite files and lines for ",
                        ],
                        [
                          ListChecks,
                          "Plan a change",
                          "Outline the smallest implementation plan, affected files, risks and verification steps for ",
                        ],
                        [
                          Search,
                          "Investigate",
                          "Cite the relevant code and suggest how to reproduce and diagnose ",
                        ],
                      ] as const)
                  ).map(([Icon, label, text]) => (
                    <Button
                      key={label}
                      variant="outline"
                      className="rounded-full px-2.5"
                      size="sm"
                      onClick={() => {
                        edit(text);
                        document.getElementById("agent-prompt")?.focus();
                      }}
                    >
                      <Icon aria-hidden /> {label}
                    </Button>
                  ))}
                </div>
              )}
              <InputGroup
                data-slot="prompt-input"
                className="rounded-2xl shadow-sm has-disabled:bg-background has-disabled:opacity-100 focus-within:border-ring"
              >
                <InputGroupTextarea
                  id="agent-prompt"
                  aria-invalid={!!promptIssue}
                  aria-describedby={
                    promptIssue ? "agent-prompt-error" : undefined
                  }
                  className={cn(
                    "max-h-[22dvh] overflow-y-auto rounded-2xl p-3.5",
                    id ? "min-h-12" : "min-h-24",
                  )}
                  rows={id ? 2 : 4}
                  onKeyDown={(event) => {
                    if (
                      event.key === "Enter" &&
                      !event.nativeEvent.isComposing &&
                      (event.metaKey || event.ctrlKey)
                    ) {
                      event.preventDefault();
                      event.currentTarget.form?.requestSubmit();
                    }
                  }}
                  disabled={busy || !!pending}
                  placeholder={
                    id
                      ? develop
                        ? "Request another change…"
                        : "Ask about this answer…"
                      : develop
                        ? "Describe the change you want to review…"
                        : "Where is this behavior implemented?"
                  }
                  value={prompt}
                  onChange={(e) => edit(e.target.value)}
                />
                {promptIssue && (
                  <p
                    id="agent-prompt-error"
                    role="alert"
                    className="m-0 w-full px-3 text-sm text-destructive"
                  >
                    {promptIssue}
                  </p>
                )}
                <InputGroupAddon align="block-end" className="gap-2 pb-2.5">
                  {!id && !fromAnswer && (
                    <FieldSelect
                      label="Model and profile"
                      className="bg-muted border-transparent rounded-full disabled:opacity-100 text-xs"
                      disabled={!!pending || busy || eligible.length < 2}
                      value={profile.id}
                      onValueChange={(id) => {
                        const next = eligible.find((p) => p.id === id);
                        if (next) selectProfile({ id, model: next.model });
                      }}
                      options={eligible.map((p) => ({
                        value: p.id,
                        label: (
                          <>
                            <Blocks aria-hidden />
                            <span className="truncate">
                              {p.model} · {p.id}
                            </span>
                          </>
                        ),
                        group: p.tools.includes("run_command")
                          ? "Develop with commands"
                          : p.tools.includes("edit_files")
                            ? "Ask and Develop"
                            : "Ask only",
                      }))}
                    />
                  )}
                  <span className="shrink-0 text-xs font-normal text-muted-foreground tabular-nums">
                    <span className="hidden lg:inline">
                      Ctrl / ⌘ + Enter ·{" "}
                    </span>
                    {new TextEncoder().encode(prompt).length.toLocaleString()} /{" "}
                    {limits.prompt_bytes.toLocaleString()} bytes
                  </span>
                  <InputGroupButton
                    className={cn(
                      "ml-auto rounded-full px-3",
                      !id && !fromAnswer && "max-sm:size-9 max-sm:p-0",
                    )}
                    variant="default"
                    size="sm"
                    type="submit"
                    disabled={
                      !head ||
                      busy ||
                      !!pending ||
                      !canSendPrompt ||
                      invalidAnswer ||
                      issue.blocked ||
                      sourceBlocked ||
                      invalidRange
                    }
                  >
                    <ArrowUp data-icon="inline-start" />
                    <span
                      className={cn(!id && !fromAnswer && "max-sm:sr-only")}
                    >
                      {develop ? "Send request" : "Send question"}
                    </span>
                  </InputGroupButton>
                </InputGroupAddon>
              </InputGroup>
            </form>
          )}
        </div>
        {reviewing && (
          <div className="min-h-0 flex-1 overflow-y-auto">{reviewPane}</div>
        )}
      </div>
      {split && (
        <div className="min-h-0 min-w-0 overflow-y-auto overscroll-contain border-l pl-4 pr-1">
          {reviewPane}
        </div>
      )}
    </section>
  );
}
