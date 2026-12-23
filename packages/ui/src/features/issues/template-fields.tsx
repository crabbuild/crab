import { Checkbox } from "@/components/ui/checkbox";
import { FieldSelect } from "@/components/ui/field-select";
import { useId } from "react";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { Editor } from "@/components/discussion/editor";
import type { AttachmentDraft } from "@/components/discussion/attachment-draft";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

type Prompt = { label: string; description: string | null };
type Text = Prompt & {
  placeholder: string | null;
  value: string | null;
  render: string | null;
};
type Field<T extends string, A> = {
  type: T;
  attributes: A;
  validations: { required: boolean };
};
export type FormField =
  | { type: "markdown"; attributes: { value: string } }
  | Field<"input" | "textarea", Text>
  | Field<
      "dropdown",
      Prompt & { options: string[]; default: number | null; multiple: boolean }
    >
  | Field<
      "checkboxes",
      Prompt & { options: Array<{ label: string; required: boolean }> }
    >;
export type Answer = string | number[];

export function initialAnswers(fields: FormField[]): Answer[] {
  return fields.map((field) => {
    if (field.type === "input" || field.type === "textarea")
      return field.attributes.value ?? "";
    if (field.type === "dropdown" && field.attributes.default !== null)
      return [field.attributes.default];
    return [];
  });
}

function fieldComplete(field: FormField, answer: Answer) {
  if (field.type === "markdown") return true;
  if (typeof answer === "string")
    return !field.validations.required || Boolean(answer.trim());
  if (
    field.type === "checkboxes" &&
    !field.attributes.options.every(
      (option, index) => !option.required || answer.includes(index),
    )
  )
    return false;
  return !field.validations.required || answer.length > 0;
}

export function completeForm(fields: FormField[], answers: Answer[]) {
  return missingFields(fields, answers).length === 0;
}

/** Labels of fields that still block submission, in form order. */
export function missingFields(fields: FormField[], answers: Answer[]) {
  return fields.flatMap((field, i) =>
    field.type === "markdown" || fieldComplete(field, answers[i])
      ? []
      : [field.attributes.label],
  );
}

function markdownText(value: string) {
  return value.replace(/[\\`*_\[\]<>#&]/g, "\\$&");
}

export function formMarkdown(fields: FormField[], answers: Answer[]) {
  return fields
    .flatMap((field, i) => {
      if (field.type === "markdown") return [];
      const answer = answers[i];
      let value = "";
      if (field.type === "checkboxes" && Array.isArray(answer)) {
        value = field.attributes.options
          .map(
            (option, index) =>
              `- [${answer.includes(index) ? "x" : " "}] ${option.label}`,
          )
          .join("\n");
      } else if (field.type === "dropdown" && Array.isArray(answer)) {
        value = answer
          .map((index) => markdownText(field.attributes.options[index]))
          .join(", ");
      } else if (
        (field.type === "input" || field.type === "textarea") &&
        typeof answer === "string"
      ) {
        const text = answer.trim();
        if (text && field.attributes.render) {
          const longest = Math.max(
            2,
            ...Array.from(text.matchAll(/`+/g), (match) => match[0].length),
          );
          const fence = "`".repeat(longest + 1);
          value = `${fence}${field.attributes.render}\n${text}\n${fence}`;
        } else value = text;
      }
      return [
        `### ${markdownText(field.attributes.label)}\n\n${value || "_No response_"}`,
      ];
    })
    .join("\n\n");
}

function RequiredMark() {
  return (
    <>
      <span className="field-required" aria-hidden="true">
        *
      </span>
      <span className="sr-only"> (required)</span>
    </>
  );
}

export function TemplateFields({
  fields,
  answers,
  onAnswer,
  attachmentDraft,
  disabled,
}: {
  fields: FormField[];
  answers: Answer[];
  onAnswer: (index: number, value: Answer) => void;
  attachmentDraft: (index: number) => AttachmentDraft;
  disabled: boolean;
}) {
  const prefix = useId();
  return (
    <div className="issue-form">
      {fields.map((field, index) => {
        const id = `${prefix}-${index}`;
        if (field.type === "markdown")
          return (
            <div className="issue-form-note" key={id}>
              <DiscussionMarkdown>{field.attributes.value}</DiscussionMarkdown>
            </div>
          );
        const attributes = field.attributes;
        const answer = answers[index];
        const required = field.validations.required;
        const description = attributes.description
          ? `${id}-description`
          : undefined;
        const help = description && (
          <div className="issue-form-help" id={description}>
            <DiscussionMarkdown>{attributes.description!}</DiscussionMarkdown>
          </div>
        );
        const label = (
          <>
            {attributes.label}
            {required && <RequiredMark />}
          </>
        );
        if (
          field.type === "checkboxes" ||
          (field.type === "dropdown" && field.attributes.multiple)
        ) {
          const checks =
            field.type === "checkboxes"
              ? field.attributes.options
              : field.attributes.options.map((value) => ({
                  label: value,
                  required: false,
                }));
          const selected = Array.isArray(answer) ? answer : [];
          return (
            <fieldset
              key={id}
              disabled={disabled}
              aria-describedby={description}
              className="issue-form-field"
            >
              <legend className="issue-form-label">{label}</legend>
              {help}
              <div className="issue-form-options">
                {checks.map((option, optionIndex) => (
                  <div key={optionIndex} className="issue-form-option">
                    <Checkbox
                      id={`${id}-${optionIndex}`}
                      checked={selected.includes(optionIndex)}
                      required={option.required}
                      onCheckedChange={(checked) =>
                        onAnswer(
                          index,
                          checked === true
                            ? [...selected, optionIndex].sort((a, b) => a - b)
                            : selected.filter((value) => value !== optionIndex),
                        )
                      }
                    />
                    <label htmlFor={`${id}-${optionIndex}`}>
                      <DiscussionMarkdown>{option.label}</DiscussionMarkdown>
                      {option.required && (
                        <span className="issue-form-option-required">
                          {" "}
                          Required
                        </span>
                      )}
                    </label>
                  </div>
                ))}
              </div>
            </fieldset>
          );
        }
        const text = typeof answer === "string" ? answer : "";
        const placeholder =
          field.type === "dropdown"
            ? undefined
            : (field.attributes.placeholder ?? undefined);
        const render =
          field.type === "textarea" ? field.attributes.render : null;
        const renderHint = render ? `${id}-render` : undefined;
        let control;
        if (field.type === "dropdown") {
          const selected = Array.isArray(answer) ? answer[0] : undefined;
          control = (
            <FieldSelect
              id={id}
              disabled={disabled}
              required={required}
              aria-describedby={description}
              value={selected === undefined ? "" : String(selected)}
              onValueChange={(nextValue) =>
                onAnswer(index, nextValue === "" ? [] : [Number(nextValue)])
              }
              options={[
                { value: "", label: "Choose an option" },
                ...field.attributes.options.map((option, index) => ({
                  value: String(index),
                  label: option,
                })),
              ]}
            />
          );
        } else if (field.type === "textarea" && !render) {
          // Free-form answers are Markdown, so each one gets the full editor.
          // Its uploads share the draft's manifest but write to this answer.
          control = (
            <Editor
              id={id}
              label={`${attributes.label}${required ? " (required)" : ""}`}
              value={text}
              onChange={(value) => onAnswer(index, value)}
              attachmentDraft={attachmentDraft(index)}
              disabled={disabled}
              required={required}
              describedBy={description}
              rows={5}
              compact
              placeholder={placeholder ?? ""}
            />
          );
        } else {
          const props = {
            id,
            disabled,
            required,
            value: text,
            maxLength: 65536,
            placeholder,
            "aria-describedby":
              [description, renderHint].filter(Boolean).join(" ") || undefined,
            onChange: (
              event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>,
            ) => onAnswer(index, event.target.value),
          };
          control =
            field.type === "textarea" ? (
              <div className="issue-form-code">
                <Textarea {...props} rows={6} spellCheck={false} />
                <p id={renderHint} className="issue-form-code-hint">
                  Posted as a <code>{render}</code> code block, so Markdown is
                  shown as typed.
                </p>
              </div>
            ) : (
              <Input {...props} />
            );
        }
        return (
          <div className="issue-form-field" key={id}>
            <label htmlFor={id} className="issue-form-label">
              {label}
            </label>
            {help}
            {control}
          </div>
        );
      })}
    </div>
  );
}
