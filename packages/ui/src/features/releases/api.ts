import type {
  ReleaseAssetFile,
  ReleaseAssetIntent,
  ReleaseRepository,
} from "./recovery-storage";
import type { RequestLifetime } from "@/lib/request-lifetime";
import { endpoint, useRequest, type Ref, type Repository } from "@/lib/api";

export interface ReleasePolicy {
  mirror?: boolean;
  version: number;
  lock_future_releases: boolean;
}

export function useReleasePolicy(repo: Repository, enabled = true) {
  return useRequest<ReleasePolicy>(
    enabled ? endpoint(repo, "settings/releases") : null,
    repo.id,
  );
}

export interface ReleaseCreate {
  policy_version?: number;
  request_id: string;
  tag_name: string;
  target_oid: string;
  title: string;
  body: string;
  prerelease: boolean;
  draft: boolean;
}

export interface Release {
  immutable: boolean;
  locked_at_ms: number | null;
  number: number;
  tag_name: string;
  tag_oid: string | null;
  target_oid: string;
  title: string;
  body: string;
  prerelease: boolean;
  draft: boolean;
  version: number;
  author: string;
  created_at: number;
  published_at: number | null;
  updated_at: number;
  assets: ReleaseAsset[];
  pending_assets?:
    | { id: string; name: string; expected_version: number }[]
    | null;
}

export interface ReleaseAsset {
  id: string;
  name: string;
  content_type: string;
  size: number;
  digest: string;
  uploader: string;
  created_at: number;
}

export interface ReleasePage {
  items: Release[];
  next: number | null;
}

export const refName = (ref: Ref) =>
  ref.name.replace(/^refs\/(?:heads|tags)\//, "");

export async function mutateRelease<T>(
  repo: Repository,
  csrf: string,
  release: Release,
  method: "PATCH" | "DELETE",
  body: object,
  lifetime: RequestLifetime,
) {
  const response = await lifetime.fetch(
    endpoint(repo, `releases/${release.number}`),
    {
      method,
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: JSON.stringify(body),
    },
  );
  if (response.status === 204) return undefined;
  const result = (await lifetime.read(() => response.json())) as T & {
    error?: { message?: string };
  };
  if (!response.ok)
    throw new Error(
      result.error?.message ?? `Request failed (${response.status})`,
    );
  return result;
}

export async function uploadReleaseAsset(
  repo: ReleaseRepository,
  csrf: string,
  intent: ReleaseAssetIntent,
  declaration: ReleaseAssetFile,
  file: File,
  lifetime: RequestLifetime,
) {
  const params = new URLSearchParams({
    request_id: declaration.request_id,
    name: declaration.name,
    version: String(declaration.version),
    size: String(declaration.size),
    sha256: declaration.sha256,
  });
  const response = await lifetime.fetch(
    `${endpoint(repo, `releases/${intent.release}/assets`)}${params}`,
    {
      method: "POST",
      headers: {
        Accept: "application/json",
        "Content-Type": declaration.content_type,
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: file,
    },
  );
  const result = (await lifetime.read(() => response.json())) as Release & {
    error?: { message?: string };
  };
  if (!response.ok)
    throw new Error(
      result.error?.message ?? `Request failed (${response.status})`,
    );
  return result;
}

export async function removeReleaseAsset(
  repo: ReleaseRepository,
  csrf: string,
  release: Release,
  assetId: string,
  lifetime: RequestLifetime,
) {
  const response = await lifetime.fetch(
    endpoint(
      repo,
      `releases/${release.number}/assets/${encodeURIComponent(assetId)}`,
    ),
    {
      method: "DELETE",
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: JSON.stringify({ version: release.version }),
    },
  );
  const result = (await lifetime.read(() => response.json())) as Release & {
    error?: { message?: string };
  };
  if (!response.ok)
    throw new Error(
      result.error?.message ?? `Request failed (${response.status})`,
    );
  return result;
}
