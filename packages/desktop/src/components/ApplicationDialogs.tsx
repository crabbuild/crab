import { ArrowUpRight, Bot, Paperclip, Shield } from "lucide-react";
import { formatBytes } from "@/lib/format";
import { cn, controlFocusOwner } from "@/lib/utils";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { applicationDialogs, type ApplicationDialog } from "@/lib/application-dialogs";
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

function LaunchReview({ title, launch }: { title: string; launch: NonNullable<ApplicationDialog["launch"]> }) {
  const { attachments = [] } = launch;
  return <>
    <AlertDialogTitle className="flex items-center gap-2 px-5 pt-4 text-sm">
      <Bot size={16} aria-hidden /> {title}
      <span className="ml-auto truncate font-mono text-xs font-normal text-muted-foreground" title={launch.name}>{launch.name}</span>
    </AlertDialogTitle>
    <div className="min-h-0 overflow-y-auto overscroll-contain px-5 py-4 text-xs [overflow-wrap:anywhere] select-text">
      {launch.requester && <p className="mb-2 text-muted-foreground">Requested by {launch.requester} · isolated specialist</p>}
      <AlertDialogDescription className="whitespace-pre-wrap rounded-md bg-muted px-3 py-2.5 text-sm text-foreground">
        {launch.task}
      </AlertDialogDescription>
      <dl className="mt-4 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2 leading-4 [&_dt]:text-muted-foreground">
        <dt>Agent</dt><dd className="font-medium">{launch.provider}</dd>
        <dt>Checkout</dt><dd>{launch.destination}</dd>
        {launch.branch && <><dt>Branch</dt><dd className="font-mono">{launch.branch}</dd></>}
        {launch.revision && <><dt>Revision</dt><dd className="font-mono">{launch.revision}</dd></>}
        <dt>Folder</dt><dd>{launch.cwd}</dd>
      </dl>
      <p className="mt-4 flex items-start gap-2 whitespace-pre-line leading-4 text-muted-foreground">
        <Shield size={14} aria-hidden className="mt-px shrink-0" />{launch.permissions}
      </p>
      {attachments.length > 0 && <section className="mt-4 space-y-2">
        <h3 className="flex items-center gap-1.5 font-medium"><Paperclip size={13} aria-hidden />Share with agent ({attachments.length})</h3>
        {attachments.map((item, i) => <details key={i} open={attachments.length === 1} className="rounded-md border">
          <summary className="cursor-pointer px-2 py-1.5">
            {item.repository && item.repository + " / "}{item.label}
          </summary>
          {(item.path || item.revision || item.reviewHead) && <p className="px-2 pb-1.5 font-mono text-muted-foreground">
            {item.path}{item.start != null && " · L" + item.start + (item.end != null ? "–" + item.end : "")}
            {item.revision && " " + item.revision}{item.reviewHead && " PR head " + item.reviewHead}
          </p>}
          <pre className="max-h-36 overflow-auto whitespace-pre-wrap border-t bg-muted p-2">{item.text}</pre>
        </details>)}
      </section>}
      {launch.patch && <section className="mt-4 space-y-2">
        <h3 className="font-medium">Copy this patch into the new worktree only?</h3>
        <pre className="max-h-[32vh] overflow-auto rounded-md bg-muted p-2">{launch.patch}</pre>
      </section>}
    </div>
  </>;
}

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
      // The composer restores the draft on cancellation before Radix's
      // deferred close callback. Don't hand typing back to the terminal.
      if (!request?.launch || document.activeElement === document.body) owner.current?.focus();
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
          overlayClassName={launch ? "bg-black/50 motion-safe:animate-[review-in_100ms_ease-out]" : undefined}
          className={launch
            ? "inset-0 left-0 top-0 m-auto flex h-fit max-h-[calc(100vh-2rem)] w-[calc(100%-2rem)] transform-none flex-col gap-0 overflow-hidden rounded-lg bg-popover p-0 shadow-xl"
            : integration ? "max-h-[90vh] overflow-auto sm:max-w-2xl" : undefined}
          onCloseAutoFocus={restoreOwner}
          {...(!launch && { "aria-describedby": undefined })}
        >
          {launch ? <LaunchReview title={request.message} launch={launch} /> : (
            <AlertDialogTitle className="max-h-[55vh] overflow-auto whitespace-pre-wrap text-sm [overflow-wrap:anywhere]">
              {request.message}
            </AlertDialogTitle>
          )}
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
            <label className={launch ? "flex shrink-0 cursor-pointer items-center gap-2 px-5 pb-3 text-xs" : "flex items-center gap-2 text-sm"}>
              <input type="checkbox" onChange={event => request.checkbox?.changed(event.target.checked)} />
              {request.checkbox.label}
            </label>
          )}
          <AlertDialogFooter className={launch ? "shrink-0 flex-row justify-end gap-2 border-t px-5 py-3 sm:space-x-0" : undefined}>
            <AlertDialogCancel
              className={launch ? "mt-0" : undefined}
              onClick={() => applicationDialogs.complete(request, false)}
            >
              Cancel
            </AlertDialogCancel>
            <AlertDialogAction
              className={launch ? cn(buttonVariants({ variant: "default" }), "gap-1.5") : undefined}
              onClick={() => applicationDialogs.complete(request, true)}
            >
              Confirm{launch && <ArrowUpRight size={14} aria-hidden />}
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
