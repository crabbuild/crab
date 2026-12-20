import { Button } from "@/components/ui/button";
import { useState } from "react";
import {
  CheckCircle2,
  AlertTriangle,
  Circle,
  Snowflake,
  RefreshCw,
  Play,
} from "lucide-react";
import { StatusBadge } from "./StatusBadge";
import type {
  WorkflowStatusReport,
  StageStatusEntry,
} from "../../lib/workflow-types";

interface Props {
  report: WorkflowStatusReport | null;
  loading: boolean;
  error: string | null;
  disabled: boolean;
  onRefresh: () => void;
  onRunOutdated: (stages: string[]) => void;
}

export function StatusDashboard({ report, loading, error, disabled, onRefresh, onRunOutdated }: Props) {
  const outdatedStages = report?.stages.filter((s) => s.status === "outdated") ?? [];
  const upToDateCount = report?.stages.filter((s) => s.status === "up_to_date").length ?? 0;
  const notRunCount = report?.stages.filter((s) => s.status === "not_run").length ?? 0;
  const frozenCount = report?.stages.filter((s) => s.status === "frozen").length ?? 0;

  return (
    <div className="flex h-full flex-col">
      {/* Summary bar */}
      <div className="flex flex-wrap items-center gap-4 border-b border-border px-4 py-3">
        <div className="flex flex-1 flex-wrap items-center gap-3 text-xs">
          {upToDateCount > 0 && (
            <span className="flex items-center gap-1 text-success">
              <CheckCircle2 size={12} /> {upToDateCount} up-to-date
            </span>
          )}
          {outdatedStages.length > 0 && (
            <span className="flex items-center gap-1 text-warning">
              <AlertTriangle size={12} /> {outdatedStages.length} outdated
            </span>
          )}
          {notRunCount > 0 && (
            <span className="flex items-center gap-1 text-muted-foreground">
              <Circle size={12} /> {notRunCount} not run
            </span>
          )}
          {frozenCount > 0 && (
            <span className="flex items-center gap-1 text-info">
              <Snowflake size={12} /> {frozenCount} frozen
            </span>
          )}
        </div>

        <div className="flex items-center gap-2">
          {outdatedStages.length > 0 && (
            <Button variant="default"
              type="button"
              className="flex items-center gap-1 text-xs"
              disabled={disabled || loading}
              onClick={() => onRunOutdated(outdatedStages.map((s) => s.name))}
            >
              <Play size={12} /> Run Outdated
            </Button>
          )}
          <Button variant="outline" type="button" className="flex items-center gap-1 text-xs"
            onClick={onRefresh} disabled={loading || disabled}>
            <RefreshCw size={12} className={loading ? "animate-spin" : ""} /> Refresh
          </Button>
        </div>
      </div>

      {/* Error state */}
      {error && (
        <div role="alert" className="break-words border-b border-border bg-destructive/10 px-4 py-2 text-xs text-destructive">
          {error}
        </div>
      )}

      {/* Stage table */}
      <div className="flex-1 overflow-y-auto">
        {report && report.stages.length > 0 && (
          <table className="w-full text-xs">
            <thead>
              <tr className="border-b border-border text-left text-muted-foreground">
                <th className="px-4 py-2 font-medium">Stage</th>
                <th className="px-4 py-2 font-medium">Status</th>
                <th className="px-4 py-2 font-medium">Changed</th>
                <th className="px-4 py-2 font-medium text-right">Duration</th>
              </tr>
            </thead>
            <tbody>
              {report.stages.map((stage) => (
                <StageRow key={stage.name} stage={stage} />
              ))}
            </tbody>
          </table>
        )}

        {!error && !report?.stages.length && (
          <div role="status" className="flex h-full items-center justify-center text-sm text-muted-foreground">
            {loading ? "Checking workflow status…" : disabled ? "Status updates after saving or running." : "No stages in this workflow."}
          </div>
        )}
      </div>
    </div>
  );
}

function StageRow({ stage }: { stage: StageStatusEntry }) {
  const [expanded, setExpanded] = useState(false);

  const hasDetails = stage.changed_deps.length > 0 || stage.changed_params.length > 0;

  return (
    <>
      <tr className="border-b border-border/50 hover:bg-accent">
        <td className="max-w-xs break-words px-4 py-2 font-mono text-foreground">
          {hasDetails ? <Button variant="link" size="compact" aria-expanded={expanded}
            className="h-auto max-w-full whitespace-normal break-all px-0" onClick={() => setExpanded(!expanded)}>
            {stage.name}
          </Button> : stage.name}
        </td>
        <td className="px-4 py-2">
          <StatusBadge status={stage.status} showLabel />
        </td>
        <td className="px-4 py-2 text-muted-foreground">
          {stage.changed_deps.length > 0 && (
            <span>{stage.changed_deps.length} dep{stage.changed_deps.length > 1 ? "s" : ""}</span>
          )}
          {stage.changed_params.length > 0 && (
            <span className="ml-2">
              {stage.changed_params.length} param{stage.changed_params.length > 1 ? "s" : ""}
            </span>
          )}
        </td>
        <td className="px-4 py-2 text-right text-muted-foreground">
          {stage.last_duration_ms != null
            ? `${(stage.last_duration_ms / 1000).toFixed(1)}s`
            : "—"}
        </td>
      </tr>
      {expanded && hasDetails && (
        <tr className="border-b border-border/50 bg-background/50">
          <td colSpan={4} className="px-6 py-2">
            {stage.changed_deps.length > 0 && (
              <div className="mb-1">
                <span className="text-muted-foreground">Changed deps: </span>
                {stage.changed_deps.map((d) => (
                  <span key={d} className="mr-2 font-mono text-warning">
                    {d}
                  </span>
                ))}
              </div>
            )}
            {stage.changed_params.length > 0 && (
              <div>
                <span className="text-muted-foreground">Changed params: </span>
                {stage.changed_params.map((p) => (
                  <span key={p.key} className="mr-2">
                    <span className="font-mono text-foreground">{p.key}</span>
                    <span className="text-muted-foreground">: </span>
                    <span className="text-destructive line-through">{p.old_value}</span>
                    <span className="text-muted-foreground"> → </span>
                    <span className="text-success">{p.new_value}</span>
                  </span>
                ))}
              </div>
            )}
          </td>
        </tr>
      )}
    </>
  );
}
