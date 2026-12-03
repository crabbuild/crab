import { useEffect, useRef } from "react";
import { CommentIcon } from "@primer/octicons-react";
import { FileDiffIcon, XIcon } from "lucide-react";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { Button } from "@/components/ui/button";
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
  const sidePrefix = draft.side === "old" ? "L" : "R";
  const rangeLabel =
    draft.start === draft.end
      ? `Add a comment on line ${sidePrefix}${draft.start}`
      : `Add a comment on lines ${sidePrefix}${draft.start} to ${sidePrefix}${draft.end}`;
  const suggestionToggle =
    draft.side === "new" ? (
      <Button
        type="button"
        variant={draft.suggestionEnabled ? "secondary" : "ghost"}
        size="icon-sm"
        aria-label="Insert a suggestion"
        aria-pressed={draft.suggestionEnabled}
        title="Insert a suggestion"
        disabled={busy}
        onMouseDown={(event) => event.preventDefault()}
        onClick={() =>
          onChange({ suggestionEnabled: !draft.suggestionEnabled })
        }
      >
        <FileDiffIcon data-icon="inline-start" />
      </Button>
    ) : undefined;
  return (
    <div ref={node} className="diff-selection-composer">
      <form
        className="diff-selection-form"
        onSubmit={onSubmit}
        aria-label="Comment on selected lines"
      >
        <div className="diff-selection-heading">
          <div className="diff-selection-title">
            <CommentIcon size={16} aria-hidden="true" />
            <h4 id={headingId}>{rangeLabel}</h4>
          </div>
          <code className="diff-selection-path">{draft.path}</code>
        </div>
        <Editor
          id={`${draft.key}-inline-review-body`}
          label="Comment"
          placeholder="Leave a comment"
          compact
          rows={4}
          toolbarStart={suggestionToggle}
          value={draft.body}
          onChange={(value) => onChange({ body: value })}
          disabled={busy}
          required
          autoFocus={active}
          ref={editor}
        />
        {draft.side === "new" && draft.suggestionEnabled && (
          <div className="inline-review-suggestion">
            <div className="inline-review-suggestion-header">
              <span>Suggested change</span>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label="Remove suggested replacement"
                disabled={busy}
                onClick={() => onChange({ suggestionEnabled: false })}
              >
                <XIcon aria-hidden="true" />
              </Button>
            </div>
            <Textarea
              aria-label="Suggested replacement"
              value={draft.suggestion}
              rows={4}
              maxLength={65536}
              disabled={busy}
              onChange={(event) => onChange({ suggestion: event.target.value })}
            />
          </div>
        )}
        <Failure message={error} />
        <div className="discussion-actions diff-selection-footer">
          <Button variant="outline" size="sm" type="button" onClick={onCancel}>
            Cancel
          </Button>
          <Button
            type="submit"
            variant="outline"
            size="sm"
            disabled={!canPost || busy || pendingBusy || !draft.body.trim()}
          >
            {busy ? "Posting…" : "Comment"}
          </Button>
          <Button
            type="submit"
            value="pending-review"
            size="sm"
            className="pull-review-cta"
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
        </div>
      </form>
    </div>
  );
}
