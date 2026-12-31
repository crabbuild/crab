import { useEffect, useMemo, useState } from "react";
import { LivePreview } from "./live-preview";
import DOMPurify from "dompurify";
import { Monitor, RotateCcw, Smartphone } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { endpoint, type Repository } from "@/lib/api";
import type { AgentSessionView } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";

// Only native controls are interactive. The empty sandbox gives this document
// an opaque origin. Strip navigation and resource attributes before parsing it
// there, and deny resource loads from CSS independently of the sanitizer.
function documentFor(html: string) {
  const body = DOMPurify.sanitize(html, {
    FORCE_BODY: true,
    ALLOWED_TAGS: [
      "style",
      "main",
      "header",
      "footer",
      "nav",
      "section",
      "article",
      "aside",
      "div",
      "span",
      "p",
      "br",
      "hr",
      "strong",
      "em",
      "b",
      "i",
      "small",
      "code",
      "pre",
      "h1",
      "h2",
      "h3",
      "h4",
      "h5",
      "h6",
      "ol",
      "ul",
      "li",
      "table",
      "thead",
      "tbody",
      "tr",
      "th",
      "td",
      "details",
      "summary",
      "label",
      "button",
      "input",
      "select",
      "option",
      "fieldset",
      "legend",
      "progress",
      "meter",
    ],
    ALLOWED_ATTR: [
      "class",
      "id",
      "style",
      "title",
      "role",
      "type",
      "for",
      "open",
      "name",
      "value",
      "checked",
      "disabled",
      "selected",
      "min",
      "max",
      "step",
      "hidden",
      "popover",
      "popovertarget",
      "popovertargetaction",
      "colspan",
      "rowspan",
    ],
    RETURN_DOM_FRAGMENT: true,
  });
  if (!body) return null;
  for (const input of body.querySelectorAll("input")) {
    if (!["radio", "checkbox", "range"].includes(input.type)) input.remove();
  }
  const template = document.createElement("template");
  template.content.append(body);
  return `<!doctype html><meta charset="utf-8">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
    <meta name="referrer" content="no-referrer">${template.innerHTML}`;
}

export function Preview({
  repo,
  detail,
  files,
  csrf,
  liveWorkspace,
  reconnect,
}: {
  repo: Repository;
  detail: AgentSessionView;
  files: { path: string; after: string | null }[];
  csrf: string;
  liveWorkspace?: number;
  reconnect: () => void;
}) {
  const [live, setLive] = useState(false);
  const [path, select] = useState(files[0]?.path ?? "/");
  const [entry, setEntry] = useState("index.html");
  const [mobile, narrow] = useState(false);
  const [generation, reset] = useState(0);
  const [state, setState] = useState<"checking" | "ready" | "expired">(
    "checking",
  );
  const file = files.find((f) => f.path === path);
  // Only reviewed replacements may enter the local, scriptless frame.
  // The guest resolves other entries against its own pinned checkout.
  const source = useMemo(
    () => (file ? documentFor(file.after ?? "") : null),
    [file],
  );
  const target = file?.path ?? entry;
  const invalid =
    !/\.html?$/i.test(target) ||
    /[\\:\p{Cc}\p{Surrogate}]/u.test(target) ||
    new TextEncoder().encode(target).length > 512 ||
    target
      .split("/")
      .some((part) => !part || part.startsWith(".") || /[. ]$/.test(part));
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const { session_id, revision, expires_ms } = detail;
  const url = endpoint(repo, "agents/sessions/" + session_id);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const lifetime = capture(() => !signal.aborted);
    let next: number;
    // A completed conversation has no live stream. Recheck the author and
    // revision only while viewing, with a hard deadline even on a hung read.
    const deadline = Math.min(expires_ms, Date.now() + 60_000);
    function close() {
      controller.abort();
      clearTimeout(next);
      setState("expired");
    }
    async function check() {
      if (document.hidden || Date.now() >= deadline) return close();
      try {
        const response = await lifetime.fetch(url, {
          signal,
          cache: "no-store",
          headers: { "X-Crab-Repository-Id": repo.id },
        });
        if (!response.ok) throw new Error();
        const fresh = await lifetime.read<AgentSessionView>(() =>
          response.json(),
        );
        if (
          fresh.session_id !== session_id ||
          fresh.revision !== revision ||
          !fresh.model_execution ||
          !fresh.source?.develop ||
          fresh.status !== "completed" ||
          fresh.expires_ms !== expires_ms
        )
          throw new Error();
        if (Date.now() >= deadline) return close();
        setState("ready");
        next = window.setTimeout(check, 15_000);
      } catch {
        if (lifetime.current()) {
          close();
          reconnect();
        }
      }
    }
    const timeout = window.setTimeout(close, deadline - Date.now());
    document.addEventListener("visibilitychange", close);
    queueMicrotask(() => {
      if (lifetime.current()) void check();
    });
    return () => {
      controller.abort();
      clearTimeout(next);
      clearTimeout(timeout);
      document.removeEventListener("visibilitychange", close);
    };
  }, [capture, url, repo.id, session_id, revision, expires_ms, reconnect]);

  if (state !== "ready")
    return (
      <p role="status">
        {state === "checking"
          ? "Checking preview access…"
          : "Preview closed. Return to changes and reopen to check access."}
      </p>
    );
  if (live && liveWorkspace !== undefined)
    return (
      <LivePreview
        repo={repo}
        detail={detail}
        path={target}
        csrf={csrf}
        workspace={liveWorkspace}
        back={() => setLive(false)}
      />
    );
  return (
    <div className="grid min-w-0 gap-3">
      {files.length > 0 && (
        <FieldSelect
          label="Preview file"
          value={path}
          onValueChange={select}
          className="mr-auto max-w-full truncate"
          options={[
            ...files.map((f) => ({ value: f.path, label: f.path })),
            ...(liveWorkspace !== undefined
              ? [{ value: "/", label: "Other page in checkout" }]
              : []),
          ]}
        />
      )}
      {!file && liveWorkspace !== undefined && (
        <label className="grid gap-1">
          HTML path in the pinned checkout
          <input
            className="min-w-0 rounded-md border bg-background px-3 py-2 font-mono text-sm"
            value={entry}
            spellCheck={false}
            autoComplete="off"
            aria-invalid={invalid}
            onChange={(event) => setEntry(event.target.value)}
          />
          <span className="text-xs text-muted-foreground">
            Use a repository-relative .html or .htm path, such as
            public/index.html. The browser applies your reviewed changes before
            loading it.
          </span>
        </label>
      )}
      {liveWorkspace !== undefined && (
        <div className="flex flex-wrap items-center gap-2">
          <Button disabled={invalid} onClick={() => setLive(true)}>
            Run in offline browser
          </Button>
          <span className="text-xs text-muted-foreground">
            Runs local scripts in a separate guest. Up to three starts per
            conversation.
          </span>
        </div>
      )}
      {file && (
        <>
          <div className="flex flex-wrap items-center gap-1">
            <Button
              size="icon-sm"
              variant="outline"
              aria-label="Fit preview"
              aria-pressed={!mobile}
              onClick={() => narrow(false)}
            >
              <Monitor />
            </Button>
            <Button
              size="icon-sm"
              variant="outline"
              aria-label="Phone preview"
              aria-pressed={mobile}
              onClick={() => narrow(true)}
            >
              <Smartphone />
            </Button>
            <Button
              size="icon-sm"
              variant="outline"
              aria-label="Reset preview"
              onClick={() => reset((n) => n + 1)}
            >
              <RotateCcw />
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">
            Untrusted HTML · Try native controls and inline styles. Scripts,
            links, network access and form submissions are blocked. Closes after
            one minute.
          </p>
          <div className="grid min-w-0 justify-items-center rounded-lg border bg-muted p-2">
            {source === null ? (
              <p role="alert">This file could not be previewed safely.</p>
            ) : (
              <iframe
                key={JSON.stringify([file.path, generation])}
                title="Isolated application preview"
                className="h-[max(15rem,calc(100dvh-24rem))] w-full rounded border bg-white"
                style={{ maxWidth: mobile ? 390 : undefined }}
                sandbox=""
                referrerPolicy="no-referrer"
                srcDoc={source}
              />
            )}
          </div>
        </>
      )}
    </div>
  );
}
