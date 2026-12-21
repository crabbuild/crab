import { formatBytes } from "@/lib/format";
import { controlFocusOwner } from "@/lib/utils";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogFooter,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { applicationDialogs } from "@/lib/application-dialogs";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

export function ApplicationDialogs() {
  const request = useSyncExternalStore(
    applicationDialogs.subscribe,
    applicationDialogs.current,
  );
  const [value, setValue] = useState("");
  const owner = useRef<HTMLElement | null>(null);
  if (request && !owner.current) owner.current = controlFocusOwner();
  const restoreOwner = (event: Event) => {
    // A queued dialog is one interaction. Closing an earlier request must not
    // steal focus from the next request or lose the original calling control.
    event.preventDefault();
    if (!applicationDialogs.current()) {
      owner.current?.focus();
      owner.current = null;
    }
  };
  useLayoutEffect(() => {
    setValue(request?.initialValue ?? "");
  }, [request]);
  useEffect(() => () => applicationDialogs.cancel(), []);
  if (!request) return null;
  const { preview, integration, launch } = request;
  if (request.kind === "confirm")
    return (
      <AlertDialog
        key={request.id}
        open
        onOpenChange={(open) => {
          if (!open) applicationDialogs.complete(request, false);
        }}
      >
        <AlertDialogContent
          className={integration ? "max-h-[90vh] overflow-auto sm:max-w-2xl" : launch ? "max-h-[90vh] overflow-auto sm:max-w-xl" : undefined}
          onCloseAutoFocus={restoreOwner}
          aria-describedby={undefined}
        >
          <AlertDialogTitle className="max-h-[55vh] overflow-auto whitespace-pre-wrap text-sm [overflow-wrap:anywhere]">
            {request.message}
          </AlertDialogTitle>
          {launch && <div className="min-w-0 space-y-3 text-xs text-muted-foreground [overflow-wrap:anywhere]">
            {launch.requester && <p>Requested by {launch.requester} · isolated specialist</p>}
            <p className="max-h-36 overflow-auto rounded-md bg-muted px-3 py-2.5 text-sm leading-relaxed text-foreground select-text">{launch.task}</p>
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2">
              <dt>Checkout</dt><dd className="text-foreground">{launch.destination}</dd>
              {launch.branch && <><dt>Branch</dt><dd className="font-mono text-foreground">{launch.branch}</dd></>}
              {launch.revision && <><dt>Revision</dt><dd className="font-mono select-text">{launch.revision}</dd></>}
              <dt>Folder</dt><dd className="select-text">{launch.cwd}</dd>
            </dl>
            {launch.attachments && <div className="space-y-2 text-foreground">
              <p>Share these snapshots with the agent?</p>
              <pre className="max-h-[32vh] overflow-auto whitespace-pre-wrap rounded-md bg-muted p-2 select-text">{launch.attachments}</pre>
            </div>}
            {launch.patch && <div className="space-y-2 text-foreground">
              <p>Copy this patch into the new worktree only?</p>
              <pre className="max-h-[32vh] overflow-auto rounded-md bg-muted p-2 select-text">{launch.patch}</pre>
            </div>}
            <p className="whitespace-pre-line border-t border-border pt-3 leading-relaxed">{launch.permissions}</p>
          </div>}
          {integration && <details className="min-w-0 text-xs">
            <summary className="cursor-pointer">Resulting changes · {integration.files} {integration.files === 1 ? "file" : "files"} · +{integration.added} −{integration.deleted}</summary>
            {integration.truncated && <p className="text-warning">Large diff. Partial preview of {integration.files} files.</p>}
            <pre className="mt-2 max-h-[38vh] overflow-auto rounded bg-muted p-2">{integration.patch || integration.paths.join("\n") || "No file changes"}</pre>
          </details>}
          {preview && (
            <div className="max-h-[60vh] space-y-3 overflow-y-auto break-words text-sm">
              <p className="text-muted-foreground">{preview.base.slice(0, 10) || "New"} → {preview.tip.slice(0, 10)} · Local refs only</p>
              <dl className="grid grid-cols-2 gap-1 rounded-md bg-muted p-3 text-xs tabular-nums">
                <dt>Git data, uncompressed</dt><dd>{formatBytes(preview.bytes)} · {preview.objects} objects</dd>
                <dt>Large blobs and pointers</dt><dd>{preview.large}</dd>
                <dt>Pointer content</dt><dd>{formatBytes(preview.hydration)}</dd>
                <dt>Available locally</dt><dd>{formatBytes(preview.available)}</dd>
              </dl>
              <p className="text-xs text-muted-foreground">Estimated before compression, cache reuse and content deduplication.</p>
              {preview.warnings.map(w => <p className="text-warning" key={w}>{w}</p>)}
              <details open><summary>Commits {preview.commits.length > 20 ? "(first 20)" : "(" + preview.commits.length + ")"}</summary>
                {preview.commits.slice(0, 20).map(c => <div key={c} className="py-0.5 font-mono text-xs">{c}</div>)}
              </details>
              <details open={preview.paths.length <= 6}><summary>Changed files ({preview.paths.length})</summary>
                {preview.paths.map(path => <div key={path} className="py-0.5 font-mono text-xs">{path}</div>)}
              </details>
            </div>
          )}
          {request.checkbox && (
            <label className="flex items-center gap-2 text-sm">
              <input type="checkbox" onChange={event => request.checkbox?.changed(event.target.checked)} />
              {request.checkbox.label}
            </label>
          )}
          <AlertDialogFooter>
            <AlertDialogCancel
              onClick={() => applicationDialogs.complete(request, false)}
            >
              Cancel
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() => applicationDialogs.complete(request, true)}
            >
              Confirm
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    );
  return (
    <Dialog
      key={request.id}
      open
      onOpenChange={(open) => {
        if (!open) applicationDialogs.complete(request, null);
      }}
    >
      <DialogContent
        onCloseAutoFocus={restoreOwner}
        aria-describedby={undefined}
        showCloseButton={false}
      >
        <DialogTitle className="text-sm">{request.message}</DialogTitle>
        <form
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            event.preventDefault();
            applicationDialogs.complete(request, value);
          }}
        >
          <Input
            autoFocus
            aria-label={request.message}
            value={value}
            onChange={(event) => setValue(event.target.value)}
            onFocus={(event) => event.currentTarget.select()}
          />
          {request.checkbox && (
            <label className="flex items-center gap-2 text-xs">
              <input type="checkbox" onChange={event => request.checkbox?.changed(event.target.checked)} />
              {request.checkbox.label}
            </label>
          )}
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              onClick={() => applicationDialogs.complete(request, null)}
            >
              Cancel
            </Button>
            <Button type="submit" variant="default">
              OK
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
