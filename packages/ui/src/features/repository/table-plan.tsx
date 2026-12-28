import { useEffect, useRef, useState } from "react";
import {
  ArrowDownWideNarrowIcon,
  CalculatorIcon,
  DatabaseIcon,
  FilterIcon,
  GitMergeIcon,
  GitCommitIcon,
  ListTreeIcon,
  PlayIcon,
  SigmaIcon,
  Table2Icon,
  WorkflowIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { isStaleRequest } from "@/lib/request-lifetime";
import type { Input as Source, Plan } from "./table-query";

type Props = {
  inputs: Source[];
  sql: string;
  actual?: number;
  disabled: boolean;
  load: (signal: AbortSignal) => Promise<Plan>;
  run: () => void;
};

function size(bytes: number) {
  const unit = Math.min(5, Math.floor(Math.log2(Math.max(1, bytes)) / 10));
  return (
    (bytes / 1024 ** unit).toLocaleString(undefined, {
      maximumFractionDigits: 2,
    }) +
    " " +
    ["B", "KiB", "MiB", "GiB", "TiB", "PiB"][unit]
  );
}

function operator(name: string) {
  if (name.includes("Join"))
    return [GitMergeIcon, "Join matching rows"] as const;
  if (name.includes("Aggregate")) return [SigmaIcon, "Aggregate rows"] as const;
  if (name.includes("Filter")) return [FilterIcon, "Apply filters"] as const;
  if (name.includes("Sort"))
    return [ArrowDownWideNarrowIcon, "Sort rows"] as const;
  if (name.includes("Projection"))
    return [Table2Icon, "Select columns"] as const;
  if (name.includes("Limit")) return [FilterIcon, "Limit rows"] as const;
  if (name.includes("StreamingTable") || name.includes("DataSource"))
    return [DatabaseIcon, "Read input"] as const;
  return [
    WorkflowIcon,
    name.replace(/Exec$/, "").replace(/([a-z])([A-Z])/g, "$1 $2"),
  ] as const;
}

function Forecast({
  plan,
  inputs,
  actual,
}: {
  plan: Plan;
  inputs: Source[];
  actual?: number;
}) {
  const [rate, setRate] = useState("");
  const bytes = plan.inputs.reduce((n, i) => n + Number(i.estimate.bytes), 0);
  const files = plan.inputs.reduce((n, i) => n + i.estimate.files, 0);
  const rows = plan.inputs.reduce((n, i) => n + BigInt(i.estimate.rows), 0n);
  const price = Number(rate.trim().replace(",", "."));
  const cost = (bytes / 1e12) * price;
  const valid = /^\d*([.,]\d+)?$/.test(rate.trim()) && Number.isFinite(cost);
  return (
    <>
      <dl className="grid grid-cols-3 divide-x rounded-lg border bg-muted/40 py-3 text-center text-xs">
        {[
          ["Scan estimate", size(bytes)],
          ["Data files", files.toLocaleString()],
          ["Physical rows", rows.toLocaleString()],
        ].map(([label, value]) => (
          <div key={label} className="min-w-0 px-1">
            <dt className="text-muted-foreground">{label}</dt>
            <dd className="mt-1 text-sm font-semibold tabular-nums wrap-anywhere sm:text-lg">
              {value}
            </dd>
          </div>
        ))}
      </dl>
      <Tabs defaultValue="plan" className="mt-4 gap-3">
        <TabsList className="h-9 w-full sm:w-fit">
          <TabsTrigger value="plan" className="px-3 text-xs">
            <WorkflowIcon />
            Physical plan
          </TabsTrigger>
          <TabsTrigger value="cost" className="px-3 text-xs">
            <CalculatorIcon />
            Scan cost
          </TabsTrigger>
        </TabsList>
        <TabsContent value="plan">
          <p className="mb-2 text-xs text-muted-foreground">
            DataFusion · Output at the top, inputs below. Distributed execution
            may add stages.
          </p>
          <ol aria-label="Physical operators" className="rounded-lg border p-2">
            {plan.steps.map(([depth, name], i) => {
              const [Icon, label] = operator(name);
              return (
                <li
                  key={i}
                  className="flex items-center gap-2 py-1.5 text-xs"
                  style={{ paddingInlineStart: Math.min(depth, 8) * 10 }}
                >
                  <span className="sr-only">Depth {depth}</span>
                  {depth > 0 && (
                    <span
                      aria-hidden
                      className="h-4 w-2 shrink-0 -translate-y-1 rounded-bl border-b border-l border-muted-foreground/50"
                    />
                  )}
                  <span className="grid size-7 shrink-0 place-items-center rounded-md bg-info/10 text-info">
                    <Icon className="size-4" />
                  </span>
                  <div className="flex min-w-0 flex-1 flex-col gap-x-2 wrap-anywhere sm:flex-row sm:items-center sm:justify-between">
                    <span className="font-medium">{label}</span>
                    <code className="text-muted-foreground">{name}</code>
                  </div>
                </li>
              );
            })}
          </ol>
        </TabsContent>
        <TabsContent value="cost" className="space-y-3 text-xs">
          <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-info/25 bg-info/5 p-3">
            <Label className="grid gap-1 font-medium">
              USD per TB
              <Input
                inputMode="decimal"
                value={rate}
                placeholder="Enter rate"
                className="w-28 bg-background"
                aria-invalid={!valid}
                onChange={(e) => setRate(e.target.value)}
              />
            </Label>
            <div className="text-right">
              <p>Estimated scan cost</p>
              <output className="block text-lg font-semibold tabular-nums wrap-anywhere">
                {!valid
                  ? "Invalid rate"
                  : !rate.trim()
                    ? "—"
                    : cost > 0 && cost < 0.0001
                      ? "< $0.0001"
                      : cost.toLocaleString("en-US", {
                          style: "currency",
                          currency: "USD",
                          maximumFractionDigits: 4,
                        })}
              </output>
            </div>
          </div>
          <p className="leading-5 text-muted-foreground">
            Selected data file bytes ÷ 1 trillion × your rate. Includes entire
            files before column and row group pruning. Excludes delete files,
            metadata, requests and compute. This is a planning estimate.
          </p>
          {actual !== undefined && (
            <p className="font-medium">
              Last run read {size(actual)} from data and delete files.
            </p>
          )}
        </TabsContent>
      </Tabs>
      <h3 className="mt-4 mb-2 text-xs font-semibold">Scan inputs</h3>
      {plan.inputs.map(({ alias, snapshot, columns, filters, estimate }, i) => (
        <div
          key={alias}
          className="mb-2 space-y-1.5 rounded-lg border p-3 text-xs wrap-anywhere"
        >
          <div className="flex items-center gap-2">
            <DatabaseIcon className="size-4 shrink-0 text-muted-foreground" />
            <strong className="mr-auto">
              {[...inputs[i].namespace, inputs[i].table].join(".")}
            </strong>
            <span className="shrink-0 font-medium">
              {size(Number(estimate.bytes))}
            </span>
          </div>
          <div className="flex flex-wrap justify-between gap-x-3 gap-y-1 text-muted-foreground">
            <span>
              {alias} · Snapshot {snapshot ?? "none"}
            </span>
            <span>
              {estimate.selected_manifests} of {estimate.manifests} manifests
              {filters > 0 && (
                <>
                  {" "}
                  · {filters} filter {filters === 1 ? "hint" : "hints"}
                </>
              )}
            </span>
          </div>
          <div className="flex flex-wrap gap-1">
            {columns.length
              ? columns.map((name) => (
                  <code key={name} className="rounded bg-muted px-1.5 py-0.5">
                    {name}
                  </code>
                ))
              : "Row counts only"}
          </div>
        </div>
      ))}
    </>
  );
}

export function QueryPlan({ disabled, load, inputs, sql, run, actual }: Props) {
  const [open, setOpen] = useState(false);
  const [plan, setPlan] = useState<Plan>();
  const [error, setError] = useState<string>();
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  function toggle(show: boolean) {
    pending.current?.abort();
    setOpen(show);
    setPlan(undefined);
    setError(undefined);
    if (!show) return;
    const request = new AbortController();
    pending.current = request;
    load(request.signal)
      .then((result) => {
        if (!request.signal.aborted) setPlan(result);
      })
      .catch((reason) => {
        if (request.signal.aborted) return;
        if (isStaleRequest(reason)) return setOpen(false);
        setError(
          reason instanceof Error
            ? reason.message
            : "Could not plan this query.",
        );
      });
  }
  return (
    <Dialog open={open} onOpenChange={toggle}>
      <DialogTrigger asChild>
        <Button
          size="xs"
          variant="outline"
          disabled={disabled}
          title="Preview the execution plan and scan cost"
        >
          <ListTreeIcon />
          Explain
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] max-w-[calc(100%-1rem)] grid-rows-[auto_minmax(0,1fr)_auto] gap-0 overflow-hidden p-0 sm:max-w-2xl">
        <div className="border-b p-4 pr-10 sm:px-5">
          <DialogTitle className="flex items-center gap-2">
            <ListTreeIcon className="size-5 text-info" />
            Query plan
          </DialogTitle>
          <DialogDescription className="mt-1 mb-0 flex flex-wrap items-center gap-1 text-xs">
            {plan && (
              <>
                <GitCommitIcon className="size-3.5" />
                <code className="mr-1.5">{plan.commit.slice(0, 9)}</code>
              </>
            )}
            <span>Preview only · No history entry</span>
          </DialogDescription>
        </div>
        <div className="min-w-0 overflow-auto p-4 sm:p-5">
          {error ? (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          ) : plan ? (
            <Forecast plan={plan} inputs={inputs} actual={actual} />
          ) : (
            <p
              role="status"
              className="flex items-center justify-center gap-2 py-10"
            >
              <Spinner
                aria-hidden="true"
                className="size-4 motion-reduce:animate-none"
              />
              Planning query…
            </p>
          )}
          <Disclosure
            className="mt-3 text-xs"
            summaryClassName="font-medium"
            summary="SQL statement"
          >
            <pre className="mt-2 rounded-md bg-muted p-3 whitespace-pre-wrap wrap-anywhere">
              {sql}
            </pre>
          </Disclosure>
        </div>
        <div className="flex justify-end gap-2 border-t bg-muted/30 p-3 sm:px-5">
          <DialogClose asChild>
            <Button variant="outline">
              {plan || error ? "Edit SQL" : "Cancel"}
            </Button>
          </DialogClose>
          {error && <Button onClick={() => toggle(true)}>Retry</Button>}
          {plan && (
            <Button
              disabled={disabled}
              onClick={() => {
                toggle(false);
                run();
              }}
            >
              <PlayIcon />
              Run on server
            </Button>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
