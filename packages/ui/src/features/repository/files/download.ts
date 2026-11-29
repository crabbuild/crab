import { endpoint, type Repository } from "@/lib/api";

export function downloadHref(
  repo: Repository,
  commit: string,
  path: string,
  classification: string,
) {
  const route =
    classification === "LfsPointer"
      ? "lfs-content"
      : classification === "CrabPointer"
        ? "crab-content"
        : "blob";
  return endpoint(repo, route, {
    rev: commit,
    path_hex: path,
    ...(route !== "blob" ? { download: "true" } : {}),
  });
}
