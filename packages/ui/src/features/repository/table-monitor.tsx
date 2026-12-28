import { useId, useState } from "react";
import { CalendarClockIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogTrigger,
} from "@/components/ui/dialog";
import { FieldSelect } from "@/components/ui/field-select";
import { Label } from "@/components/ui/label";
import { CopyButton } from "@/features/packages/copy-button";

const schedules = [
  { label: "Daily at 06:17", value: "17 6 * * *", runs: 30 },
  { label: "Monday at 06:17", value: "17 6 * * 1", runs: 4 },
  { label: "Hourly at :17", value: "17 * * * *", runs: 720 },
];

export function MonitorSetup({
  table,
  rules,
}: {
  table: string;
  rules: string;
}) {
  const frequencyId = useId();
  const [schedule, setSchedule] = useState(schedules[0]);
  // Keep repository, branch and host values out of shell syntax. Only Iceberg
  // identifiers with the checker's restricted grammar may enter the file path.
  if (!/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/.test(table)) return null;
  const path = "queries/" + table + ".checks.json";
  const command =
    schedule.value +
    ' cd "$CRAB_CONTROL" && python3 crates/crab-server/examples/ci/table_checks.py --server "$CRAB_ORIGIN" --s3 "$CRAB_S3" --repository "$CRAB_REPOSITORY" --branch "$CRAB_BRANCH" --quiet-on-success ' +
    path;
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button size="sm" variant="outline">
          <CalendarClockIcon />
          Schedule checks
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="pr-6 text-lg font-semibold">
            Schedule quality checks
          </DialogTitle>
          <DialogDescription className="m-0">
            Install this schedule on a trusted cron runner. Each run checks the
            latest commit on the configured branch.
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h3 className="m-0 text-sm font-semibold">
              1. Review and save the rules
            </h3>
            <CopyButton label="Copy rules" value={rules} />
          </div>
          <code className="block text-xs wrap-anywhere">{path}</code>
          <p className="m-0 text-xs leading-5 text-muted-foreground">
            Keep the approved rules and checker in a protected checkout at{" "}
            <code>CRAB_CONTROL</code>. Configure Git read access and read-only
            Crab S3 credentials on the runner.
          </p>
        </div>
        <div className="space-y-2 rounded-lg border p-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Label htmlFor={frequencyId} className="font-semibold">
              2. Choose frequency
            </Label>
            <FieldSelect
              id={frequencyId}
              value={schedule.value}
              onValueChange={(value) => {
                const next = schedules.find((s) => s.value === value);
                if (next) setSchedule(next);
              }}
              options={schedules}
            />
          </div>
          <div className="text-xs leading-5 text-muted-foreground">
            Runner time zone · About {schedule.runs} column scans per month.
            Checks stop with an error above one million rows.
          </div>
        </div>
        <div className="min-w-0">
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            <h3 className="m-0 text-sm font-semibold">3. Install in crontab</h3>
            <CopyButton key={command} label="Copy schedule" value={command} />
          </div>
          <pre
            tabIndex={0}
            aria-label="Cron schedule"
            className="m-0 rounded-lg border bg-muted/40 p-3 text-xs leading-5 whitespace-pre-wrap wrap-anywhere"
          >
            <code>{command}</code>
          </pre>
        </div>
        <div className="text-xs leading-5 text-muted-foreground">
          Set the variables above in the runner environment. Use your cron mail
          service and <code>MAILTO</code> for failure alerts. Successful checks
          are silent. Nothing is scheduled by copying.
        </div>
      </DialogContent>
    </Dialog>
  );
}
