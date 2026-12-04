export interface AttachmentIntent {
  id: string;
  name: string;
  content_type: string;
  size: number;
  sha256: string;
  placeholder: string;
}
export interface AttachmentDraft {
  owner: { current: () => boolean };
  items: AttachmentIntent[];
  save: (body: string, items: AttachmentIntent[]) => void;
}
export function escapeAttachmentName(name: string) {
  return name.replace(/[\r\n]/g, " ").replace(/[\\[\]]/g, "\\$&");
}
export function attachmentPlaceholder(repo: string, id: string, name: string) {
  return `[Uploading ${escapeAttachmentName(name)}](/api/discussion-attachments/${repo}/${id}?uploading)`;
}
export function validAttachment(
  value: unknown,
  repository: string,
): value is AttachmentIntent {
  if (typeof value !== "object" || value === null || Array.isArray(value))
    return false;
  const item = value as Record<string, unknown>;
  return (
    typeof item.id === "string" &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(item.id) &&
    !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(item.id) &&
    typeof item.name === "string" &&
    item.name.trim().length > 0 &&
    new TextEncoder().encode(item.name).length <= 255 &&
    !/[\x00-\x1f\x7f/\\]/.test(item.name) &&
    ![".", ".."].includes(item.name.trim()) &&
    typeof item.content_type === "string" &&
    item.content_type.length > 0 &&
    item.content_type.length <= 255 &&
    !/[\x00-\x1f\x7f]/.test(item.content_type) &&
    typeof item.size === "number" &&
    Number.isSafeInteger(item.size) &&
    item.size >= 0 &&
    item.size <= 25 * 1024 * 1024 &&
    typeof item.sha256 === "string" &&
    /^[0-9a-f]{64}$/.test(item.sha256) &&
    item.placeholder ===
      attachmentPlaceholder(repository, item.id, item.name) &&
    Object.keys(item).every((key) =>
      ["id", "name", "content_type", "size", "sha256", "placeholder"].includes(
        key,
      ),
    )
  );
}
