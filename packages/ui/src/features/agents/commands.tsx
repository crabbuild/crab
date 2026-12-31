import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import type { AgentEvent } from "@/lib/contracts";

type Result = Extract<AgentEvent, { type: "command_result" }>;

const omissions: Record<string, string> = {
  capture_refused:
    "No files captured. One or more outputs were missing, unsafe or too large.",
  capture_limit:
    "No files captured. The conversation has too little space left.",
  sandbox_capacity: "No sandbox was available to run the command.",
  checkout_refused: "The sandbox could not prepare the checkout.",
  checkout_space:
    "The checkout exceeds the sandbox disk budget. The command did not run.",
  command_unknown:
    "The command may have run. Check its effects before retrying.",
  command_interrupted: "The command was interrupted.",
  invalid_output_paths: "The requested output paths were invalid.",
  invalid_command: "The command failed validation.",
  stale_revision: "The command requested an outdated workspace revision.",
};

export function commandFailed(event: Result) {
  return (
    event.timeout ||
    (event.exit !== 0 &&
      !skipped(event) &&
      event.omitted !== "sandbox_capacity")
  );
}

function skipped(event: Result) {
  return (
    event.omitted === "checkout_refused" || event.omitted === "checkout_space"
  );
}

function commandStatus(event: Result) {
  if (event.timeout) return "Timed out";
  if (event.exit !== null) return "Exit " + event.exit;
  if (event.omitted === "sandbox_capacity") return "Unavailable";
  if (skipped(event)) return "Skipped";
  return "No confirmed exit";
}

export function CommandResult({
  event,
  revision,
}: {
  event: Result;
  revision: number;
}) {
  return (
    <section
      className="min-w-0 space-y-2 rounded-sm text-xs focus:ring-2 focus:ring-ring focus:ring-offset-2"
      aria-label="Command result"
      data-command-result={event.seq}
      tabIndex={-1}
    >
      <p className="mt-0 flex flex-wrap items-center gap-2">
        {/* A receipt also lives inside collapsed review details. Switch themes
            immediately so hidden badges never hold a pending transition. */}
        <Badge
          className="transition-none"
          variant={
            commandFailed(event)
              ? "destructive"
              : event.exit === 0
                ? "success"
                : "secondary"
          }
        >
          {!event.timeout &&
            event.exit !== null &&
            event.exit !== 0 &&
            "Failed · "}
          {commandStatus(event)}
        </Badge>
        <span className="text-muted-foreground">
          Revision {event.revision} · Untrusted output
        </span>
        {event.truncated && <span>Truncated</span>}
      </p>
      {event.output && (
        <pre
          dir="ltr"
          tabIndex={0}
          className="max-h-64 overflow-auto whitespace-pre-wrap rounded-lg bg-primary px-3 py-2.5 leading-5 text-primary-foreground [overflow-wrap:anywhere] dark:border dark:bg-background dark:text-foreground"
        >
          <code>{event.output}</code>
        </pre>
      )}
      {event.outputs.length > 0 && (
        <p className="[overflow-wrap:anywhere]">
          Captured for possible import · {event.outputs.join(", ")}
        </p>
      )}
      {event.omitted && (
        <p>{omissions[event.omitted] ?? event.omitted.replaceAll("_", " ")}</p>
      )}
      {event.revision < revision && (
        <p className="font-medium">
          Outdated result. The workspace changed after this command.
        </p>
      )}
    </section>
  );
}

export function CommandReview({
  events,
  revision,
  available,
  showResult,
}: {
  events: AgentEvent[];
  revision: number;
  available: boolean;
  showResult: (seq: number) => void;
}) {
  // Journal::append pairs each tool decision with its observation. Pause
  // records can separate them, including a worker interruption and resume.
  const records = events.filter(
    (e) =>
      e.type !== "interrupted" && e.type !== "resumed" && e.type !== "waiting",
  );
  const runs = [];
  let workspace = 0;
  const outdated: Result[] = [];
  for (const [index, event] of records.entries()) {
    if (event.type === "workspace") workspace = event.revision;
    const call = records[index - 1];
    if (event.type === "command_result") {
      if (event.revision < revision) outdated.push(event);
      if (event.revision !== revision) continue;
      const command =
        call?.type === "command_call" && call.revision === revision
          ? call.command
          : undefined;
      runs.push({ command, event, status: commandStatus(event) });
    }
    if (call?.type !== "command_call" || event.type !== "tool_result") continue;
    const reason = event.omitted;
    if (
      reason !== "stale_revision" &&
      reason !== "invalid_command" &&
      reason !== "invalid_output_paths"
    )
      continue;
    // A stale request can name a past or future revision. Only the last
    // accepted edit identifies the workspace where Crab refused it.
    const attemptedAt = reason === "stale_revision" ? workspace : call.revision;
    if (attemptedAt !== revision) continue;
    runs.push({
      command: call.command,
      event,
      status: "Skipped",
      reason: omissions[reason],
    });
  }
  const last = outdated.at(-1);
  return (
    <>
      {last && (
        <div className="flex flex-wrap items-center gap-x-2 rounded-lg border px-3 py-2 text-sm">
          <p>
            {outdated.length === 1
              ? "1 command result is outdated."
              : `${outdated.length} command results are outdated.`}
          </p>
          <Button
            type="button"
            variant="link"
            size="sm"
            className="px-0"
            onClick={() => showResult(last.seq)}
          >
            View last outdated result
          </Button>
        </div>
      )}
      {!runs.length ? (
        <p>
          {!available
            ? "Offline commands are unavailable for this profile."
            : "No command results for this revision."}
        </p>
      ) : (
        <details className="min-w-0 rounded-lg border text-sm">
          <summary className="cursor-pointer px-3 py-2 font-medium">
            Offline commands at revision {revision} ·{" "}
            {runs.map((run) => run.status).join(", ")}
          </summary>
          {runs.map(({ command, event, reason }) => (
            <div
              key={event.seq}
              className="grid min-w-0 gap-2 border-t p-3 text-xs"
            >
              <code
                dir="ltr"
                className="whitespace-pre-wrap [overflow-wrap:anywhere]"
              >
                {command ?? "Command unavailable"}
              </code>
              {event.type === "command_result" ? (
                <CommandResult event={event} revision={revision} />
              ) : (
                <p>Skipped · {reason}</p>
              )}
            </div>
          ))}
        </details>
      )}
    </>
  );
}
