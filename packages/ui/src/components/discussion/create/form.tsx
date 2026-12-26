import type { AttachmentDraft } from "../attachment-draft";
import { useRef, type FormEventHandler, type ReactNode } from "react";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { AlertIcon } from "@primer/octicons-react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Editor } from "../editor";
import { CreationMetadata, type MetadataDraft } from "./metadata";
import type { Repository } from "@/lib/api";

export function CreationForm({
  repo,
  title,
  body,
  onTitle,
  onBody,
  attachmentDraft,
  metadata,
  onMetadata,
  disabled,
  onSubmit,
  error,
  recovering,
  rejected,
  onReview,
  suggestedTitle,
  descriptionBefore,
  descriptionHint,
  descriptionFields,
  metadataFields,
  children,
}: {
  repo: Repository;
  title: string;
  body: string;
  onTitle: (value: string) => void;
  onBody: (value: string) => void;
  attachmentDraft: AttachmentDraft;
  metadata: MetadataDraft;
  onMetadata: (value: MetadataDraft) => void;
  disabled: boolean;
  onSubmit: FormEventHandler<HTMLFormElement>;
  error?: string;
  recovering: boolean;
  rejected: boolean;
  onReview: () => void;
  suggestedTitle?: string;
  descriptionBefore?: ReactNode;
  descriptionHint?: ReactNode;
  descriptionFields?: ReactNode;
  metadataFields?: ReactNode;
  children: ReactNode;
}) {
  const titleInput = useRef<HTMLInputElement>(null);
  const actions = (
    <div className="flex flex-wrap items-center gap-2">{children}</div>
  );
  return (
    <form onSubmit={onSubmit} className="my-6" aria-label="Create discussion">
      {recovering && (
        <Alert className="mb-4 bg-muted/30">
          <AlertIcon aria-hidden="true" />
          <AlertTitle>Submission outcome unknown</AlertTitle>
          <AlertDescription className="wrap-anywhere">
            {error ?? "Retry sends the original submission."}
            <div className="mt-2">{actions}</div>
          </AlertDescription>
        </Alert>
      )}
      <div className="discussion-create-layout">
        <div className="min-w-0">
          <FieldGroup>
            <Field>
              <div className="flex min-w-0 items-center gap-3">
                <FieldLabel
                  htmlFor="discussion-title"
                  className="font-semibold"
                >
                  <span>
                    Title
                    <span className="field-required" aria-hidden="true">
                      *
                    </span>
                  </span>
                </FieldLabel>
                {suggestedTitle && !title && !disabled && (
                  <Button
                    variant="link"
                    size="xs"
                    className="min-w-0 shrink px-0 text-info-foreground"
                    onClick={() => {
                      onTitle(suggestedTitle);
                      titleInput.current?.focus();
                    }}
                  >
                    <span className="truncate">
                      Use title “{suggestedTitle}”
                    </span>
                  </Button>
                )}
              </div>
              <Input
                ref={titleInput}
                id="discussion-title"
                autoFocus
                required
                maxLength={256}
                value={title}
                onChange={(event) => onTitle(event.target.value)}
                disabled={disabled}
                placeholder="Title"
              />
            </Field>
            {descriptionBefore}
            {descriptionFields ?? (
              <Field>
                <Editor
                  id="discussion-description"
                  label="Description"
                  value={body}
                  onChange={onBody}
                  attachmentDraft={attachmentDraft}
                  disabled={disabled}
                  hint={descriptionHint}
                />
              </Field>
            )}
          </FieldGroup>
        </div>
        <CreationMetadata
          repo={repo}
          value={metadata}
          onChange={onMetadata}
          disabled={disabled}
        >
          {metadataFields}
        </CreationMetadata>
        {!recovering && (
          <div className="discussion-create-actions flex flex-col gap-3">
            {error && (
              <Alert variant="destructive">
                <AlertDescription>
                  <p>{error}</p>
                  {rejected && (
                    <>
                      <p>
                        This submission was rejected. Review your selections
                        before creating a new submission.
                      </p>
                      <Button variant="outline" onClick={onReview}>
                        Review inputs
                      </Button>
                    </>
                  )}
                </AlertDescription>
              </Alert>
            )}
            <div className="flex justify-end">{actions}</div>
          </div>
        )}
      </div>
    </form>
  );
}
