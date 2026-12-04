import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { endpoint } from "@/lib/api";
import type { Release } from "./api";
import type { ReleaseEditIntent } from "./recovery-storage";

export function ReleaseEditComparison({
  intent,
  disabled,
}: {
  intent: Pick<
    ReleaseEditIntent,
    "repo" | "release" | "tag" | "body" | "prepared"
  >;
  disabled: boolean;
}) {
  const [release, setRelease] = useState<Release>();
  const [error, setError] = useState<string>();
  const [pending, setPending] = useState(false);
  const capture = useRequestLifetime({
    scope: JSON.stringify([intent.repo.id, intent.release, intent.prepared]),
    reset: () => {
      setRelease(undefined);
      setError(undefined);
      setPending(false);
    },
  });
  async function compare() {
    const operation = capture();
    setPending(true);
    setError(undefined);
    try {
      const response = await operation.fetch(
        endpoint(intent.repo, `releases/${intent.release}`),
        {
          headers: {
            Accept: "application/json",
            "X-Crab-Repository-Id": intent.repo.id,
          },
        },
      );
      const value: Release = await operation.read(() => response.json());
      operation.check();
      if (
        !response.ok ||
        value.number !== intent.release ||
        value.tag_name !== intent.tag
      )
        throw new Error(
          "Current access to the original release is required for comparison. The saved edit is unchanged.",
        );
      setRelease(value);
    } catch (cause) {
      if (operation.current())
        setError(
          cause instanceof Error
            ? cause.message
            : "Current release could not be read.",
        );
    } finally {
      if (operation.current()) setPending(false);
    }
  }
  return (
    <div className="grid min-w-0 gap-2">
      <Button
        size="sm"
        variant="outline"
        disabled={disabled || pending}
        onClick={() => void compare()}
      >
        Compare current release
      </Button>
      {error && <p role="alert">{error}</p>}
      <p>Original proposal · version {intent.body.version}</p>
      <pre className="max-h-48 overflow-auto whitespace-pre-wrap wrap-anywhere">
        {intent.prepared}
      </pre>
      {release && (
        <div role="status">
          <p>
            Current release · version {release.version}. This read cannot
            confirm the outcome of the original PATCH. Export or keep the
            original proposal before explicitly discarding local recovery and
            reviewing a new edit.
          </p>
          <pre className="max-h-48 overflow-auto whitespace-pre-wrap wrap-anywhere">
            {JSON.stringify({
              version: release.version,
              title: release.title,
              body: release.body,
              prerelease: release.prerelease,
              draft: release.draft,
            })}
          </pre>
        </div>
      )}
    </div>
  );
}
