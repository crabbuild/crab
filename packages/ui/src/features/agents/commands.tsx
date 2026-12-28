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
    <section className="min-w-0 space-y-2 text-xs" aria-label="Command result">
      <p className="flex flex-wrap items-center gap-2">
        <span
          className={commandFailed(event) ? "text-destructive" : "font-medium"}
        >
          {!event.timeout &&
            event.exit !== null &&
            event.exit !== 0 &&
            "Failed · "}
          {commandStatus(event)}
        </span>
        <span className="text-muted-foreground">
          Revision {event.revision} · Untrusted output
        </span>
        {event.truncated && <span>Truncated</span>}
      </p>
      {event.output && (
        <pre
          dir="ltr"
          className="max-h-64 overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3 [overflow-wrap:anywhere]"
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
}: {
  events: AgentEvent[];
  revision: number;
  available: boolean;
}) {
  // Journal::append pairs each tool decision with its observation. Pause
  // records can separate them, including a worker interruption and resume.
  const records = events.filter(
    (e) =>
      e.type !== "interrupted" && e.type !== "resumed" && e.type !== "waiting",
  );
  const runs = [];
  for (const [index, event] of records.entries()) {
    const call = records[index - 1];
    const command =
      call?.type === "command_call" && call.revision === revision
        ? call.command
        : undefined;
    if (event.type === "command_result" && event.revision === revision)
      runs.push({ command, event, status: commandStatus(event) });
    // A validation refusal happens before dispatch, so the journal contains
    // a plain tool observation without an execution receipt.
    if (
      command &&
      event.type === "tool_result" &&
      (event.omitted === "invalid_command" ||
        event.omitted === "invalid_output_paths" ||
        event.omitted === "stale_revision")
    )
      runs.push({
        command,
        event,
        status: "Skipped",
        reason: omissions[event.omitted],
      });
  }
  if (!runs.length)
    return (
      <p>
        {!available
          ? "Offline commands are unavailable for this profile."
          : "No command results for this revision."}
      </p>
    );
  return (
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
  );
}
