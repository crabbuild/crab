import { useEffect, useState } from "react";
import { HistoryIcon } from "lucide-react";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { useRequest } from "@/lib/api";
import { date, formatBytes } from "@/lib/format";
import {
  mutatePackage,
  retentionRules,
  type RegistryRecord,
  type RetentionApplied,
  type RetentionPreview,
} from "./api";

const versions = (count: number) =>
  `${count} ${count === 1 ? "version" : "versions"}`;

export function RetentionSettings({
  registry,
  csrf,
  owner,
  onUpdated,
}: {
  registry: RegistryRecord;
  csrf: string;
  owner: boolean;
  onUpdated: () => void;
}) {
  const saved = registry.retention;
  const [enabled, setEnabled] = useState(saved !== null);
  const [days, setDays] = useState(String(saved?.delete_after_days ?? 90));
  const [keep, setKeep] = useState(String(saved?.keep_latest ?? 10));
  const [running, setRunning] = useState<"save" | "remove">();
  const busy = running !== undefined;
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const [previewRevision, setPreviewRevision] = useState(0);

  const savedDays = saved?.delete_after_days;
  const savedKeep = saved?.keep_latest;
  useEffect(() => {
    setEnabled(savedKeep !== undefined);
    setDays(String(savedDays ?? 90));
    setKeep(String(savedKeep ?? 10));
  }, [registry.id, registry.policy_revision, savedDays, savedKeep]);

  const base = `/api/package-registries/${encodeURIComponent(registry.id)}/retention`;
  const rules = retentionRules(days, keep);
  const unsaved =
    enabled !== (saved !== null) ||
    (enabled &&
      (rules?.delete_after_days !== saved?.delete_after_days ||
        rules?.keep_latest !== saved?.keep_latest));
  const preview = useRequest<RetentionPreview>(
    owner && enabled && rules
      ? `${base}/preview?delete_after_days=${rules.delete_after_days}&keep_latest=${rules.keep_latest}`
      : null,
    undefined,
    undefined,
    { revision: previewRevision },
  );

  async function run(kind: "save" | "remove", action: () => Promise<string>) {
    setRunning(kind);
    setError(undefined);
    setNotice(undefined);
    try {
      setNotice(await action());
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "Request failed");
    } finally {
      setRunning(undefined);
    }
  }

  function save(event: React.FormEvent) {
    event.preventDefault();
    if (enabled && !rules) return;
    void run("save", async () => {
      await mutatePackage<RegistryRecord>(csrf, base, "PUT", {
        expected_policy_revision: registry.policy_revision,
        retention: enabled ? rules : null,
      });
      onUpdated();
      return enabled
        ? "Retention rules saved. They are applied once a day."
        : "Retention rules removed. Every version is kept.";
    });
  }

  function applyNow() {
    void run("remove", async () => {
      const applied = await mutatePackage<RetentionApplied>(
        csrf,
        `${base}/apply`,
        "POST",
      );
      setPreviewRevision((value) => value + 1);
      const removed = `Removed ${versions(applied?.removed ?? 0)}.`;
      return applied?.more
        ? `${removed} The rest are removed in the background.`
        : removed;
    });
  }

  return (
    <Card>
      <CardHeader className="border-b">
        <CardTitle className="flex items-center gap-2 text-base">
          <HistoryIcon className="size-4 text-muted-foreground" />
          <span>Version Retention</span>
        </CardTitle>
        <CardDescription>
          {saved
            ? `Keeps the newest ${versions(saved.keep_latest)} of each package and removes older versions ${saved.delete_after_days === 0 ? "of any age" : `published more than ${saved.delete_after_days} days ago`}.`
            : "Every version is kept."}{" "}
          Tagged versions are always kept, and versions that are not yanked are
          kept before yanked ones. Removed versions can be restored for 30 days.
        </CardDescription>
      </CardHeader>
      <CardContent>
        <form onSubmit={save} className="grid gap-4">
          {error && (
            <p
              role="alert"
              className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
            >
              {error}
            </p>
          )}
          {notice && (
            <p
              role="status"
              className="m-0 rounded-lg border border-success/40 bg-success/10 px-3 py-2 text-sm text-foreground"
            >
              {notice}
            </p>
          )}
          <div className="flex items-center gap-2">
            <Checkbox
              id="pkg-retention-enabled"
              checked={enabled}
              disabled={!owner || busy}
              onCheckedChange={(value) => setEnabled(value === true)}
            />
            <Label htmlFor="pkg-retention-enabled">
              Remove old versions automatically
            </Label>
          </div>
          {enabled && (
            <div className="grid gap-4 sm:grid-cols-2">
              <div className="grid gap-1.5">
                <Label htmlFor="pkg-retention-keep">
                  Versions to keep per package
                </Label>
                <Input
                  id="pkg-retention-keep"
                  inputMode="numeric"
                  value={keep}
                  onChange={(e) => setKeep(e.target.value)}
                  disabled={!owner || busy}
                  aria-invalid={rules === null}
                />
              </div>
              <div className="grid gap-1.5">
                <Label htmlFor="pkg-retention-days">
                  Remove versions older than (days, 0 for any age)
                </Label>
                <Input
                  id="pkg-retention-days"
                  inputMode="numeric"
                  value={days}
                  onChange={(e) => setDays(e.target.value)}
                  disabled={!owner || busy}
                  aria-invalid={rules === null}
                />
              </div>
            </div>
          )}
          {enabled && !rules && (
            <p className="m-0 text-xs text-muted-foreground">
              Keep 1 to 1000 versions, and use an age from 0 to 3650 days.
            </p>
          )}
          {owner && enabled && rules && (
            <Result state={preview} timingLabel="Retention preview">
              {(found) =>
                found.total === 0 ? (
                  <p className="m-0 rounded-lg border p-4 text-center text-sm text-muted-foreground">
                    No versions match these rules now.
                  </p>
                ) : (
                  <div className="grid gap-2">
                    <p className="m-0 text-sm">
                      {found.truncated ? "More than " : ""}
                      {versions(found.total)} ({formatBytes(found.total_size)})
                      {found.total === 1 ? " matches" : " match"} these rules
                      now.
                      {unsaved
                        ? ` Saving removes ${found.total === 1 ? "it" : "them"} within a day.`
                        : ""}
                    </p>
                    <Table>
                      <TableHeader>
                        <TableRow>
                          <TableHead>Package</TableHead>
                          <TableHead>Version</TableHead>
                          <TableHead>Published</TableHead>
                          <TableHead className="text-right">Size</TableHead>
                        </TableRow>
                      </TableHeader>
                      <TableBody>
                        {found.versions.map((item) => (
                          <TableRow key={`${item.package}@${item.version}`}>
                            <TableCell className="font-medium">
                              {item.package}
                            </TableCell>
                            <TableCell className="font-mono text-xs">
                              {item.version}
                            </TableCell>
                            <TableCell className="text-xs text-muted-foreground">
                              {date(Math.floor(item.created_at_ms / 1000))}
                            </TableCell>
                            <TableCell className="text-right text-xs">
                              {formatBytes(item.size)}
                            </TableCell>
                          </TableRow>
                        ))}
                      </TableBody>
                    </Table>
                    {!unsaved && (
                      <div className="flex justify-end">
                        <Button
                          type="button"
                          variant="outline"
                          disabled={busy || registry.writes_paused}
                          onClick={applyNow}
                        >
                          {running === "remove" ? "Removing..." : "Remove Now"}
                        </Button>
                      </div>
                    )}
                  </div>
                )
              }
            </Result>
          )}
          {owner && (
            <div className="flex justify-end">
              <Button
                type="submit"
                disabled={busy || !unsaved || (enabled && !rules)}
              >
                {running === "save" ? "Saving..." : "Save Retention"}
              </Button>
            </div>
          )}
        </form>
      </CardContent>
    </Card>
  );
}
