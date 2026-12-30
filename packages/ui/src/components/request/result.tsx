import { AlertCircleIcon, RotateCwIcon } from "lucide-react";
import { Disclosure } from "@/components/ui/collapsible";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { useLocation, type Loaded, type Timing } from "@/lib/api";
import type { ReactNode } from "react";

export function Result<T>({
  state,
  children,
  timingLabel,
}: {
  state: Loaded<T> & { retry: () => void };
  children: (data: T) => ReactNode;
  timingLabel?: string;
}) {
  if (state.error)
    return (
      <div className="request-error-shell">
        <div className="request-error" role="alert">
          <div className="request-error-content">
            <AlertCircleIcon
              className="request-error-icon"
              aria-hidden="true"
            />
            <div className="request-error-body">
              <strong className="request-error-title">
                Unable to load this view
              </strong>
              <p className="request-error-message">{state.error}</p>
            </div>
          </div>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="request-error-retry"
            onClick={state.retry}
          >
            <RotateCwIcon data-icon="inline-start" aria-hidden="true" />
            Try again
          </Button>
        </div>
      </div>
    );
  if (state.loading || state.data === undefined)
    return (
      <div className="notice" role="status">
        <Spinner aria-hidden="true" />{" "}
        {timingLabel
          ? `Loading ${timingLabel.toLowerCase()}…`
          : "Loading repository data…"}
      </div>
    );
  return (
    <RequestWidget timing={state.timing} label={timingLabel}>
      {children(state.data)}
    </RequestWidget>
  );
}

export function RequestWidget({
  timing,
  label: timingLabel,
  children,
}: {
  timing?: Timing;
  label?: string;
  children: ReactNode;
}) {
  const location = useLocation();
  const powerbar =
    new URL(location, window.location.origin).searchParams.get("powerbar") ===
    "1";
  const label = timingLabel ?? timing?.url;
  if (!powerbar || !label) return <>{children}</>;
  return (
    <div
      className="timing-widget"
      role="group"
      aria-label={`${label} request widget`}
    >
      {/* Keep the diagnostic header stable while a request refreshes;
          adding it after completion moves anchored menus during a click. */}
      <Disclosure
        className="timing"
        aria-label={`${label} request timing`}
        summary={
          <>
            <span>{label}</span>
            <strong aria-label={timing ? undefined : "No timing yet"}>
              {timing ? `${timing.roundtrip.toFixed(1)} ms` : "—"}
            </strong>
          </>
        }
      >
        <div className="timing-details">
          {timing ? (
            <>
              <code>{timing.url}</code>
              <p>
                Round trip includes the request, response transfer, and JSON
                parsing.
              </p>
              {timing.server && (
                <p>
                  Server-Timing: <code>{timing.server}</code>
                </p>
              )}
            </>
          ) : (
            <p>No completed request timing yet.</p>
          )}
        </div>
      </Disclosure>
      {children}
    </div>
  );
}
