import { useState } from "react";
import { HistoryIcon } from "lucide-react";
import { RelativeTime, timestamp } from "@/components/discussion/time";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useRequest } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { mutatePackage, type RegistryRecord } from "./api";
import { ListError } from "./paged-list";

interface DeletedVersion {
  package: string;
  version: string;
  deleted_at_ms: number;
  expires_at_ms: number;
}

interface DeletedPage {
  items: DeletedVersion[];
  more: boolean;
}

export function DeletedVersions({
  registry,
  csrf,
  onRestored,
}: {
  registry: RegistryRecord;
  csrf: string;
  onRestored: (name: string, version: string) => void;
}) {
  const [cursors, setCursors] = useState<string[]>([]);
  const [target, setTarget] = useState<DeletedVersion>();
  const base = `/api/package-registries/${registry.id}`;
  const page = useRequest<DeletedPage>(
    `${base}/deleted${cursors.at(-1) ?? ""}`,
  );
  const oci = registry.ecosystem === "oci";
  return (
    <section className="grid min-w-0 gap-3">
      <h3 className="m-0 text-base font-semibold">Recently deleted</h3>
      <p className="m-0 text-sm text-muted-foreground">
        Restore {oci ? "manifests" : "versions"} within 30 days of deletion.
        Previous tags stay unassigned.
        {registry.retention &&
          " Retention rules still apply to restored versions."}
      </p>
      <Result state={page} timingLabel="Deleted versions">
        {({ items, more }) => (
          <>
            {items.length ? (
              <ul className="m-0 grid min-w-0 list-none divide-y rounded-lg border p-0">
                {items.map((item) => (
                  <li
                    key={JSON.stringify([item.package, item.version])}
                    className="flex min-w-0 flex-wrap items-center justify-between gap-3 p-4"
                  >
                    <div className="grid min-w-0 gap-1">
                      <strong className="wrap-anywhere text-sm">
                        {item.package}
                      </strong>
                      <code className="break-all text-xs">{item.version}</code>
                      <span className="text-xs text-muted-foreground">
                        Deleted <RelativeTime value={item.deleted_at_ms} /> ·
                        Recover by {timestamp(item.expires_at_ms)}
                      </span>
                    </div>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={registry.writes_paused}
                      onClick={() => setTarget(item)}
                    >
                      <HistoryIcon /> Restore
                    </Button>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="m-0 rounded-lg border border-dashed p-8 text-center text-sm text-muted-foreground">
                No deleted versions in this recovery window.
              </p>
            )}
            {(more || cursors.length > 0) && (
              <div className="flex justify-between gap-2">
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!cursors.length}
                  onClick={() => setCursors(cursors.slice(0, -1))}
                >
                  Newer
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!more}
                  onClick={() => {
                    const last = items.at(-1);
                    if (!last) return;
                    const params = new URLSearchParams({
                      before_ms: String(last.deleted_at_ms),
                      before_package: last.package,
                      before_version: last.version,
                    });
                    setCursors([...cursors, `?${params}`]);
                  }}
                >
                  Older
                </Button>
              </div>
            )}
          </>
        )}
      </Result>
      {target && !registry.writes_paused && (
        <VersionActionDialog
          registry={registry}
          csrf={csrf}
          target={{
            name: target.package,
            version: target.version,
            action: "restore",
          }}
          onClose={() => setTarget(undefined)}
          onChanged={() => onRestored(target.package, target.version)}
        />
      )}
    </section>
  );
}

export interface VersionAction {
  name: string;
  version: string;
  action: "delete" | "restore";
}

export function VersionActionDialog({
  registry,
  csrf,
  target,
  onClose,
  onChanged,
}: {
  registry: RegistryRecord;
  csrf: string;
  target: VersionAction;
  onClose: () => void;
  onChanged: () => void;
}) {
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [openedAt] = useState(() => window.location.href);
  const capture = useRequestLifetime({
    scope: registry.id,
    route: true,
    reset: () => {
      if (busy || window.location.href !== openedAt) onClose();
    },
  });
  const restoring = target.action === "restore";
  const action = restoring ? "Restore" : "Delete";

  async function submit() {
    if (busy) return;
    const operation = capture();
    const base = `/api/package-registries/${registry.id}`;
    const name = encodeURIComponent(target.name);
    const version = encodeURIComponent(target.version);
    const suffix = restoring ? "/restore" : "";
    const url =
      registry.ecosystem === "oci"
        ? `${base}/versions/${version}${suffix}?image=${name}`
        : `${base}/packages/versions${suffix}?package=${name}&version=${version}`;
    setBusy(true);
    setError(undefined);
    try {
      await operation.read(() =>
        mutatePackage(csrf, url, restoring ? "POST" : "DELETE"),
      );
      onClose();
      onChanged();
    } catch (failure) {
      if (operation.current()) {
        setBusy(false);
        setError(
          failure instanceof Error ? failure.message : `${action} failed`,
        );
      }
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent className="wrap-anywhere">
        <DialogHeader>
          <DialogTitle>
            {action} {target.name}?
          </DialogTitle>
          <DialogDescription>
            {restoring ? (
              <>
                Version <code>{target.version}</code> will be accessible again
                to{" "}
                {registry.visibility === "public"
                  ? "anyone"
                  : "registry readers"}
                . Reassign tags separately.
              </>
            ) : (
              <>
                Deleting <code>{target.version}</code> removes all its tags and
                stops downloads. Owners can restore the version for 30 days.
                Tags must be reassigned separately.
              </>
            )}
          </DialogDescription>
        </DialogHeader>
        {error && <ListError message={error} />}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant={restoring ? "default" : "destructive"}
            disabled={busy}
            onClick={submit}
          >
            {busy ? "Saving…" : `${action} version`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
