import { useEffect, useRef } from "react";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Textarea } from "@/components/ui/textarea";

export type InlineDraft = {
  key: string;
  path: string;
  side: "old" | "new";
  start: number;
  end: number;
  body: string;
  suggestion: string;
  suggestionEnabled: boolean;
};

export function InlineReviewComposer({
  draft,
  active,
  canPost,
  busy,
  pendingBusy,
  pendingReady,
  submitting,
  error,
  onChange,
  onSubmit,
  onCancel,
}: {
  draft: InlineDraft;
  active: boolean;
  canPost: boolean;
  busy: boolean;
  pendingBusy: boolean;
  pendingReady: boolean;
  submitting: boolean;
  error?: string;
  onChange: (
    patch: Partial<
      Pick<InlineDraft, "body" | "suggestion" | "suggestionEnabled">
    >,
  ) => void;
  onSubmit: (event: React.FormEvent) => void;
  onCancel: () => void;
}) {
  const node = useRef<HTMLDivElement>(null);
  const editor = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!active) return;
    // The editor opens at the selected line; keep the new box in view instead
    // of letting it appear below the viewport.
    node.current?.scrollIntoView({
      block: "nearest",
      behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches
        ? "auto"
        : "smooth",
    });
    editor.current?.focus({ preventScroll: true });
  }, [active]);
  const headingId = `${draft.key}-inline-review-heading`;
  const range =
    draft.start === draft.end
      ? `line ${draft.start}`
      : `lines ${draft.start}–${draft.end}`;
  return (
    <div ref={node} className="diff-selection-composer">
      <form
        className="diff-selection-form"
        onSubmit={onSubmit}
        aria-labelledby={headingId}
      >
        <div className="diff-selection-heading">
          <h4 id={headingId}>Comment on selected lines</h4>
          <p className="muted">
            {draft.side === "old" ? "Old" : "New"} {range} ·{" "}
            <code className="wrap-anywhere">{draft.path}</code>
          </p>
        </div>
        <Editor
          id={`${draft.key}-inline-review-body`}
          label="Comment"
          value={draft.body}
          onChange={(value) => onChange({ body: value })}
          disabled={busy}
          required
          autoFocus={active}
          ref={editor}
        />
        {draft.side === "new" && (
          <div className="inline-review-suggestion">
            <label>
              <Checkbox
                checked={draft.suggestionEnabled}
                disabled={busy}
                onCheckedChange={(checked) =>
                  onChange({ suggestionEnabled: checked === true })
                }
              />{" "}
              Include suggested replacement
            </label>
            {draft.suggestionEnabled && (
              <Textarea
                aria-label="Suggested replacement"
                value={draft.suggestion}
                rows={4}
                maxLength={65536}
                disabled={busy}
                onChange={(event) =>
                  onChange({ suggestion: event.target.value })
                }
              />
            )}
          </div>
        )}
        <Failure message={error} />
        <div className="discussion-actions">
          <Button
            type="submit"
            variant="default"
            disabled={!canPost || busy || pendingBusy || !draft.body.trim()}
          >
            {busy ? "Posting…" : "Comment"}
          </Button>
          <Button
            type="submit"
            value="pending-review"
            variant="outline"
            disabled={
              busy ||
              pendingBusy ||
              !pendingReady ||
              submitting ||
              !draft.body.trim()
            }
          >
            {pendingBusy ? "Saving…" : "Add to review"}
          </Button>
          <Button variant="outline" type="button" onClick={onCancel}>
            Cancel
          </Button>
        </div>
      </form>
    </div>
  );
}
