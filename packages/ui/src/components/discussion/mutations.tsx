import {
  useRequestLifetime,
  isStaleRequest,
  type RequestLifetime,
  type RequestSessionOwner,
} from "@/lib/request-lifetime";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { useRequest, type Repository } from "@/lib/api";
import { Result } from "@/components/request/result";

export function useMutation(
  csrf: string,
  repo: Pick<Repository, "id" | "owner" | "name"> | null,
  session?: RequestSessionOwner | null,
  parseSuccess?: (text: string) => unknown,
) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const [conflict, setConflict] = useState(false);
  const [status, setStatus] = useState<number>();
  const [code, setCode] = useState<string>();
  const [existingPull, setExistingPull] = useState<number>();
  const [rejected, setRejected] = useState(false);
  function reset() {
    setError(undefined);
    setConflict(false);
    setStatus(undefined);
    setCode(undefined);
    setExistingPull(undefined);
    setRejected(false);
  }
  const busy = useRef<RequestLifetime | null>(null);
  const preparedBody = useRef<{ key: string; body: string } | undefined>(
    undefined,
  );
  const capture = useRequestLifetime({
    scope: repo?.id,
    session,
    reset: () => {
      busy.current = null;
      preparedBody.current = undefined;
      setPending(false);
      reset();
    },
  });
  async function run<T>(
    url: string,
    method: "POST" | "PUT" | "PATCH" | "DELETE",
    input: object,
    target: typeof repo = repo,
    checkpoint?: {
      prepared?: string;
      save: (body: string) => void;
      current: () => boolean;
    },
  ): Promise<T | undefined> {
    if (busy.current?.current()) return;
    const lifetime = capture(checkpoint?.current);
    busy.current = lifetime;
    setPending(true);
    reset();
    try {
      let payload = input;
      const path = url.split("?", 1)[0];
      if (
        !checkpoint?.prepared &&
        target &&
        "body" in input &&
        typeof input.body === "string" &&
        /^\/api\/repos\/[^/]+\/[^/]+\/(issues|pulls)(?:\/|$)/.test(path) &&
        /[\w.-]\/[\w.-]+#\d/.test(input.body)
      ) {
        const body = input.body;
        const revision =
          "request_id" in input
            ? input.request_id
            : "version" in input
              ? input.version
              : null;
        const key = JSON.stringify([target.id, method, url, revision, body]);
        if (preparedBody.current?.key !== key) {
          const { bindCrossReferences } =
            await import("./discussion-references");
          lifetime.check();
          const stable = await bindCrossReferences(body, target, lifetime);
          lifetime.check();
          const limit = /\/issues(?:\/|$)|\/state$/.test(path)
            ? 80 * 1024
            : 160 * 1024;
          const fits =
            new TextEncoder().encode(JSON.stringify({ ...input, body: stable }))
              .length <= limit;
          // Resolve only for the first attempt. A catalog rename or revoked
          // grant may change results while a previous write is being recovered.
          preparedBody.current = { key, body: fits ? stable : body };
        }
        payload = { ...input, body: preparedBody.current.body };
      }
      const serialized = checkpoint?.prepared ?? JSON.stringify(payload);
      // Capture the normalized wire bytes before HTTP. Recovery must not resolve
      // textual references again after a rename or permission change.
      if (!lifetime.current()) return;
      checkpoint?.save(serialized);
      const response = await lifetime.fetch(url, {
        method,
        headers: {
          "Content-Type": "application/json",
          "X-CSRF-Token": csrf,
          ...(target ? { "X-Crab-Repository-Id": target.id } : {}),
        },
        body: serialized,
        signal: AbortSignal.timeout(35_000),
      });
      if (!lifetime.current()) return;
      const body: unknown = await lifetime.read(() =>
        response.ok && parseSuccess
          ? response.text().then(parseSuccess)
          : response.json().catch(() => null),
      );
      if (!lifetime.current()) return;
      if (!response.ok) {
        if (lifetime.current()) {
          setStatus(response.status);
          setRejected(
            response.headers.get("X-Crab-Write-Outcome") === "rejected",
          );
        }
        const failure = body as {
          error?: { message?: string; code?: string; pull_number?: number };
        } | null;
        if (lifetime.current()) {
          setCode(failure?.error?.code);
          const number = failure?.error?.pull_number;
          if (
            failure?.error?.code === "open_pull_exists" &&
            typeof number === "number" &&
            Number.isSafeInteger(number) &&
            number > 0
          ) {
            setExistingPull(number);
          }
          setConflict(
            response.status === 409 && failure?.error?.code === "conflict",
          );
        }
        throw new Error(
          failure?.error?.message ?? `Request failed (${response.status})`,
        );
      }
      if (lifetime.current()) return body as T;
    } catch (error) {
      if (!isStaleRequest(error) && lifetime.current())
        setError(
          error instanceof Error &&
            error.name !== "TimeoutError" &&
            error.name !== "TypeError"
            ? error.message
            : "The response was lost. Retry this submission to recover a possible completed write.",
        );
    } finally {
      if (busy.current === lifetime) busy.current = null;
      if (lifetime.current()) setPending(false);
    }
  }
  return {
    run,
    pending,
    error,
    conflict,
    status,
    code,
    existingPull,
    rejected,
    reset,
  };
}

export function ConflictReview<
  T extends {
    body: string;
    title?: string;
    version: number;
    can_edit: boolean;
  },
>({
  url,
  repositoryId,
  onResolve,
}: {
  url: string;
  repositoryId?: string;
  onResolve: (latest: T, choice: "draft" | "saved") => void;
}) {
  const latest = useRequest<T>(url, repositoryId);
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (document.activeElement === document.body) panel.current?.focus();
  }, []);
  return (
    <div
      className="conflict-review"
      role="region"
      aria-label="Review newer content"
      ref={panel}
      tabIndex={-1}
    >
      <h3>Newer content was saved</h3>
      <p role="alert">
        Your draft is still in this form. Review the saved content before
        continuing.
      </p>
      <Result state={latest}>
        {(saved) => (
          <>
            <h4>Saved content · version {saved.version}</h4>
            {saved.title !== undefined && (
              <p>
                <strong>{saved.title}</strong>
              </p>
            )}
            <pre className="conflict-source">
              {saved.body || "(Empty description)"}
            </pre>
            {saved.can_edit ? (
              <>
                <p>
                  Copy any changes you want to keep into your draft. Continuing
                  does not save; your next save will replace this version with
                  the content in the form.
                </p>
                <div className="discussion-actions">
                  <Button
                    variant="outline"
                    type="button"
                    onClick={() => onResolve(saved, "draft")}
                  >
                    Continue with my draft
                  </Button>
                  <Button
                    variant="outline"
                    type="button"
                    onClick={() => onResolve(saved, "saved")}
                  >
                    Use saved content
                  </Button>
                </div>
              </>
            ) : (
              <p>
                You no longer have permission to edit this content. Your draft
                remains available to copy.
              </p>
            )}
          </>
        )}
      </Result>
    </div>
  );
}
