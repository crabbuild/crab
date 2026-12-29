import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import type { AgentPreviewFrame, AgentSessionView } from "@/lib/contracts";
import { useRequestLifetime } from "@/lib/request-lifetime";

export function LivePreview({
  repo,
  detail,
  path,
  csrf,
  workspace,
  back,
}: {
  repo: Repository;
  detail: AgentSessionView;
  path: string;
  csrf: string;
  workspace: number;
  back: () => void;
}) {
  const capture = useRequestLifetime({ scope: repo.id, route: true });
  const [id] = useState(() => crypto.randomUUID());
  const [frame, show] = useState<AgentPreviewFrame>();
  const [error, fail] = useState("");
  const [point, move] = useState({ x: 384, y: 240 });
  const send = useRef<(x: number, y: number) => void>(undefined);
  const { session_id, revision, expires_ms } = detail;
  const action = "agents/sessions/" + session_id + "/previews/" + id;
  useEffect(() => {
    const controller = new AbortController();
    const lifetime = capture(() => !controller.signal.aborted);
    const url = endpoint(repo, action);
    const headers = {
      "Content-Type": "application/json",
      "X-CSRF-Token": csrf,
      "X-Crab-Repository-Id": repo.id,
    };
    let started = false;
    let step = 0;
    let after: number | undefined;
    let next: number;
    let deadline = Math.min(expires_ms, Date.now() + 60_000);
    let timeout = window.setTimeout(expire, deadline - Date.now());
    function close() {
      if (controller.signal.aborted) return;
      clearTimeout(next);
      clearTimeout(timeout);
      send.current = undefined;
      controller.abort();
      // The view is already unmounted on navigation. Release just its UUID.
      // The Cell deadline still owns retirement if the browser disconnects.
      if (started)
        void fetch(url, {
          method: "POST",
          headers,
          keepalive: true,
          body: JSON.stringify({ revision, action: { type: "close" } }),
        }).catch(() => {});
    }
    function expire() {
      if (lifetime.current()) {
        fail(
          "Live preview closed. Check access, browser capacity and remaining starts.",
        );
        show(undefined);
      }
      close();
    }
    async function update(input?: object) {
      try {
        const signal = AbortSignal.any([
          controller.signal,
          AbortSignal.timeout(8000),
        ]);
        if (input) {
          started = true;
          const response = await lifetime.fetch(url, {
            method: "POST",
            headers,
            signal,
            body: JSON.stringify({ revision, action: input }),
          });
          if (response.status === 409 && step === 0) {
            started = false;
            fail(
              "Could not open this page. Check the HTML path, workspace revision and remaining starts.",
            );
            return close();
          }
          if (response.status !== 202) throw new Error();
        }
        const response = await lifetime.fetch(
          endpoint(repo, action, { after: after?.toString() }),
          {
            headers: { "X-Crab-Repository-Id": repo.id },
            signal,
            cache: "no-store",
          },
        );
        if (!response.ok) throw new Error();
        const page = await lifetime.read<AgentPreviewFrame>(() =>
          response.json(),
        );
        // A click can overtake an idle status read. Never redisplay that frame.
        if (page.step < step && !input) return;
        if (page.step !== step || !Number.isSafeInteger(page.expires_ms))
          throw new Error();
        // A server deadline can precede the local timer. Hide the last
        // screenshot even if the next status read stalls.
        if (page.expires_ms < deadline) {
          deadline = page.expires_ms;
          clearTimeout(timeout);
          timeout = window.setTimeout(expire, deadline - Date.now());
        }
        if (Date.now() >= deadline) return expire();
        if (page.jpeg) {
          after = page.step;
          show(page);
          send.current = (x, y) => {
            if (Date.now() >= deadline) return expire();
            if (step >= 12) return;
            send.current = undefined;
            clearTimeout(next);
            show(undefined);
            void update({ type: "click", step: ++step, x, y });
          };
        }
        next = window.setTimeout(
          () => void update(),
          after === step ? 4000 : 1000,
        );
      } catch {
        if (lifetime.current()) expire();
      }
    }
    queueMicrotask(() => {
      if (lifetime.current())
        void update({ type: "open", path, workspace_revision: workspace });
    });
    return close;
  }, [action, capture, csrf, expires_ms, path, repo.id, revision, workspace]);
  return (
    <div className="grid min-w-0 gap-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs text-muted-foreground">
          Offline Chromium · 60 seconds · {frame?.step ?? "–"}/12 clicks
        </span>
        <Button variant="outline" size="sm" onClick={back}>
          Close live preview
        </Button>
      </div>
      {error ? (
        <p role="alert">{error}</p>
      ) : !frame ? (
        <p role="status">Waiting for the isolated browser…</p>
      ) : (
        <>
          <button
            type="button"
            aria-label="Interact with remote application"
            aria-describedby="preview-keys"
            disabled={frame.step >= 12}
            className="relative block w-full cursor-crosshair overflow-hidden rounded-lg border bg-white focus-visible:outline-2 disabled:cursor-default"
            onKeyDown={(e) => {
              const dx =
                Number(e.key === "ArrowRight") - Number(e.key === "ArrowLeft");
              const dy =
                Number(e.key === "ArrowDown") - Number(e.key === "ArrowUp");
              if (dx || dy) {
                e.preventDefault();
                const scale = e.shiftKey ? 1 : 12;
                move(({ x, y }) => ({
                  x: Math.max(0, Math.min(767, x + dx * scale)),
                  y: Math.max(0, Math.min(479, y + dy * scale)),
                }));
              }
            }}
            onClick={(e) => {
              const rect = e.currentTarget.getBoundingClientRect();
              const { x, y } =
                e.detail === 0
                  ? point
                  : {
                      x: Math.max(
                        0,
                        Math.min(
                          767,
                          Math.floor(
                            (768 * (e.clientX - rect.left)) / rect.width,
                          ),
                        ),
                      ),
                      y: Math.max(
                        0,
                        Math.min(
                          479,
                          Math.floor(
                            (480 * (e.clientY - rect.top)) / rect.height,
                          ),
                        ),
                      ),
                    };
              move({ x, y });
              send.current?.(x, y);
            }}
          >
            <img
              src={"data:image/jpeg;base64," + frame.jpeg}
              className="aspect-[8/5] w-full"
              alt="Remote browser view"
              draggable={false}
            />
            <span
              aria-hidden="true"
              className="pointer-events-none absolute size-3 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-white bg-blue-600 ring-1 ring-black"
              style={{
                left: (point.x / 768) * 100 + "%",
                top: (point.y / 480) * 100 + "%",
              }}
            />
          </button>
          <p className="text-xs text-muted-foreground" id="preview-keys">
            Click to update the screenshot, or use arrows and Enter. Hold Shift
            for single pixels. Do not enter secrets.
          </p>
        </>
      )}
    </div>
  );
}
