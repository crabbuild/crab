import { validAttachment, type AttachmentIntent } from "../attachment-draft";
import type { Repository } from "@/lib/api";
import type { MetadataDraft } from "./metadata";
import type { IssueTemplate } from "@/features/issues/templates";
import type { Answer } from "@/features/issues/template-fields";
import type { IssueSettings } from "@/features/issues/creation-settings";
import type { HeadFork } from "@/features/pull-requests/head-fork-picker";
import type { Input } from "./submission";

export type Kind = "issues" | "pulls";
type Target = Pick<Repository, "id" | "owner" | "name">;
/** The comparison that an opened link names, in the link's own words. */
export interface ComparisonLink {
  /** Fork whose page was opened. */
  source?: string;
  base?: string;
  head?: string;
}
export interface Draft {
  title: string;
  body: string;
  metadata: MetadataDraft;
  issue?: {
    template: IssueTemplate | null;
    answers: Answer[];
    settings: IssueSettings;
  };
  pull?: {
    link?: ComparisonLink;
    sourceRepository: string;
    origin?: Target;
    expected?: { base_oid: string; head_oid: string };
    base: string;
    fork: HeadFork | null;
    heads: Record<string, string>;
    description: string | null;
    draft: boolean;
  };
}
export interface CreationRecord {
  format: 1;
  account: string;
  repo: Target;
  kind: Kind;
  draft: Draft;
  attachments?: AttachmentIntent[];
  attempt?: Input & { request_id: string };
  prepared?: string;
  completed?: {
    number: number;
    issue_type_version?: number;
    transferred?: boolean;
  };
}
export const changed = "crab-discussion-recovery-changed";
const prefix = (account: string) =>
  `crab.discussions.creation.v1:${encodeURIComponent(account)}:`;
// Each comparison link has a record of its own. With one for all of them, a
// draft for one comparison would replace the branches that another link names.
export function recordKey(
  account: string,
  repo: string,
  kind: Kind,
  link?: ComparisonLink,
) {
  const names = link ? [link.source, link.base, link.head] : [];
  return [
    `${prefix(account)}${repo}`,
    kind,
    ...names.map((name = "") => encodeURIComponent(name)),
  ].join(":");
}
function object(value: unknown): value is { [key: string]: unknown } {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
const text = (value: unknown): value is string => typeof value === "string";
const optionalText = (value: unknown) =>
  value === undefined || value === null || text(value);
const integer = (value: unknown): value is number =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
const texts = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every(text);
function metadata(value: unknown): value is MetadataDraft {
  return (
    object(value) &&
    Array.isArray(value.labels) &&
    value.labels.every(
      (label) =>
        object(label) &&
        integer(label.id) &&
        text(label.name) &&
        text(label.color) &&
        (label.description === null || text(label.description)),
    ) &&
    Array.isArray(value.assignees) &&
    value.assignees.every(
      (person) =>
        object(person) &&
        text(person.id) &&
        text(person.name) &&
        (person.profile === null ||
          (object(person.profile) &&
            text(person.profile.id) &&
            text(person.profile.name) &&
            text(person.profile.handle))),
    ) &&
    (value.milestone === null ||
      (object(value.milestone) &&
        integer(value.milestone.number) &&
        text(value.milestone.title) &&
        ["open", "closed"].includes(String(value.milestone.state))))
  );
}
function template(value: unknown): boolean {
  if (value === null) return true;
  if (
    !object(value) ||
    !text(value.file) ||
    !text(value.name) ||
    !text(value.title) ||
    !object(value.content) ||
    (value.grant !== null &&
      value.grant !== undefined &&
      (!object(value.grant) ||
        !integer(value.grant.expires_at_ms) ||
        !text(value.grant.proof)))
  )
    return false;
  if (value.content.format === "markdown") return text(value.content.body);
  return (
    value.content.format === "form" &&
    Array.isArray(value.content.fields) &&
    value.content.fields.every((field) => {
      if (!object(field) || !object(field.attributes)) return false;
      if (field.type === "markdown") return text(field.attributes.value);
      if (
        !object(field.validations) ||
        typeof field.validations.required !== "boolean" ||
        !text(field.attributes.label) ||
        !optionalText(field.attributes.description)
      )
        return false;
      if (field.type === "input" || field.type === "textarea")
        return (
          optionalText(field.attributes.value) &&
          optionalText(field.attributes.render) &&
          optionalText(field.attributes.placeholder)
        );
      if (field.type === "dropdown")
        return (
          texts(field.attributes.options) &&
          (field.attributes.default === null ||
            integer(field.attributes.default)) &&
          typeof field.attributes.multiple === "boolean"
        );
      return (
        field.type === "checkboxes" &&
        Array.isArray(field.attributes.options) &&
        field.attributes.options.every(
          (option) =>
            object(option) &&
            text(option.label) &&
            typeof option.required === "boolean",
        )
      );
    })
  );
}
function draft(value: unknown, kind: Kind): value is Draft {
  if (
    !object(value) ||
    !text(value.title) ||
    !text(value.body) ||
    !metadata(value.metadata)
  )
    return false;
  if (kind === "pulls") {
    const pull = value.pull;
    return (
      object(pull) &&
      (pull.link === undefined ||
        (object(pull.link) &&
          [pull.link.source, pull.link.base, pull.link.head].every(
            optionalText,
          ))) &&
      text(pull.sourceRepository) &&
      (pull.origin === undefined ||
        (object(pull.origin) &&
          text(pull.origin.id) &&
          text(pull.origin.owner) &&
          text(pull.origin.name))) &&
      (pull.expected === undefined ||
        (object(pull.expected) &&
          text(pull.expected.base_oid) &&
          text(pull.expected.head_oid))) &&
      text(pull.base) &&
      (pull.fork === null ||
        (object(pull.fork) &&
          text(pull.fork.id) &&
          text(pull.fork.owner) &&
          text(pull.fork.name) &&
          typeof pull.fork.owned === "boolean")) &&
      object(pull.heads) &&
      Object.values(pull.heads).every(text) &&
      (pull.description === null || text(pull.description)) &&
      typeof pull.draft === "boolean"
    );
  }
  const issue = value.issue;
  if (
    object(issue) &&
    object(issue.template) &&
    object(issue.template.content) &&
    issue.template.content.format === "form"
  ) {
    const fields = issue.template.content.fields;
    if (
      !Array.isArray(fields) ||
      !Array.isArray(issue.answers) ||
      issue.answers.length !== fields.length
    )
      return false;
    if (
      !fields.every((field, index) => {
        if (!object(field) || !object(field.attributes)) return false;
        const answer: unknown = (issue.answers as unknown[])[index];
        if (field.type === "markdown")
          return Array.isArray(answer) && answer.length === 0;
        if (field.type === "input" || field.type === "textarea")
          return text(answer);
        const options = field.attributes.options;
        return (
          Array.isArray(answer) &&
          Array.isArray(options) &&
          answer.every((value) => integer(value) && value < options.length)
        );
      })
    )
      return false;
  }
  return (
    object(issue) &&
    template(issue.template) &&
    Array.isArray(issue.answers) &&
    issue.answers.every(
      (answer) =>
        text(answer) || (Array.isArray(answer) && answer.every(integer)),
    ) &&
    object(issue.settings) &&
    (issue.settings.type === null ||
      (object(issue.settings.type) &&
        text(issue.settings.type.id) &&
        text(issue.settings.type.title) &&
        text(issue.settings.type.description))) &&
    Array.isArray(issue.settings.projects) &&
    issue.settings.projects.every(
      (project) =>
        object(project) &&
        text(project.id) &&
        typeof project.archived === "boolean" &&
        object(project.definition) &&
        text(project.definition.name) &&
        text(project.definition.description) &&
        texts(project.definition.statuses) &&
        project.definition.statuses.length > 0,
    )
  );
}
function validInput(value: unknown): value is Input & { request_id: string } {
  if (
    !object(value) ||
    !text(value.request_id) ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value.request_id) ||
    !text(value.title) ||
    !text(value.body) ||
    !object(value.metadata)
  )
    return false;
  const selection = value.metadata;
  return (
    Array.isArray(selection.label_ids) &&
    selection.label_ids.every(integer) &&
    texts(selection.assignee_ids) &&
    (selection.milestone === null || integer(selection.milestone)) &&
    (value.expected === undefined ||
      (object(value.expected) &&
        text(value.expected.base_oid) &&
        text(value.expected.head_oid))) &&
    (value.template_grant === undefined ||
      (object(value.template_grant) &&
        integer(value.template_grant.expires_at_ms) &&
        text(value.template_grant.proof) &&
        (value.template_grant.source === undefined ||
          text(value.template_grant.source)))) &&
    [value.base_ref, value.head_ref, value.head_repository].every(
      (item) => item === undefined || text(item),
    ) &&
    (value.draft === undefined || typeof value.draft === "boolean")
  );
}
function preparedMatches(value: unknown, attempt: unknown): boolean {
  if (!text(value) || !validInput(attempt)) return false;
  const parsed: unknown = JSON.parse(value);
  // Reference binding can change the Markdown body only. Every other command
  // field remains the exact frozen creation intent under this request ID.
  return (
    validInput(parsed) &&
    JSON.stringify({ ...parsed, body: attempt.body }) ===
      JSON.stringify(attempt)
  );
}
function decodeRecord(
  raw: string,
  key: string,
  account: string,
): CreationRecord {
  const value: unknown = JSON.parse(raw);
  const repoId =
    object(value) && object(value.repo) ? value.repo.id : undefined;
  if (
    !object(value) ||
    value.format !== 1 ||
    value.account !== account ||
    !object(value.repo) ||
    !text(repoId) ||
    !text(value.repo.owner) ||
    !text(value.repo.name) ||
    (value.kind !== "issues" && value.kind !== "pulls") ||
    !draft(value.draft, value.kind) ||
    key !== recordKey(account, repoId, value.kind, value.draft.pull?.link) ||
    (value.attachments !== undefined &&
      (!Array.isArray(value.attachments) ||
        value.attachments.length > 20 ||
        !value.attachments.every((item) => validAttachment(item, repoId)) ||
        new Set(value.attachments.map((item) => item.id)).size !==
          value.attachments.length)) ||
    (value.attempt !== undefined && !validInput(value.attempt)) ||
    (value.prepared !== undefined &&
      !preparedMatches(value.prepared, value.attempt)) ||
    (value.completed !== undefined &&
      (!object(value.completed) ||
        !integer(value.completed.number) ||
        value.completed.number === 0 ||
        (value.completed.issue_type_version !== undefined &&
          !integer(value.completed.issue_type_version)) ||
        (value.completed.transferred !== undefined &&
          typeof value.completed.transferred !== "boolean")))
  )
    throw new Error(
      "The saved discussion draft could not be read. Its recovery record has been retained; export it before discarding it.",
    );
  return value as unknown as CreationRecord;
}
export function readRecord(
  key: string,
  account: string,
): CreationRecord | null {
  const raw = sessionStorage.getItem(key);
  return raw === null ? null : decodeRecord(raw, key, account);
}
export function writeRecord(value: CreationRecord, previous: string | null) {
  const key = recordKey(
    value.account,
    value.repo.id,
    value.kind,
    value.draft.pull?.link,
  );
  if (sessionStorage.getItem(key) !== previous)
    throw new Error(
      "The saved discussion draft changed. Reload before making more changes.",
    );
  readRecord(key, value.account);
  const content = JSON.stringify(value);
  decodeRecord(content, key, value.account);
  sessionStorage.setItem(key, content);
  window.dispatchEvent(new Event(changed));
  return content;
}
export function removeRecord(key: string, content: string) {
  if (sessionStorage.getItem(key) !== content)
    throw new Error(
      "The saved discussion draft changed. Reload before clearing it.",
    );
  sessionStorage.removeItem(key);
  window.dispatchEvent(new Event(changed));
}
export function listRecords(account: string) {
  return Array.from({ length: sessionStorage.length }, (_, index) =>
    sessionStorage.key(index),
  ).filter(
    (key): key is string => key !== null && key.startsWith(prefix(account)),
  );
}
