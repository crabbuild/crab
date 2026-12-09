import { describe, expect, it } from "vitest";
import {
  buildIntegrationSnippets,
  normalizeDockerInstruction,
  packagesHref,
  parsePackagesRouteState,
  shortDigest,
  summarizeXetLayers,
  type InspectLayerView,
} from "./api";
import type { Organization } from "@/lib/contracts";

const acmeOrg: Organization = {
  id: "org-1",
  version: 1,
  handle: "acme",
  name: "Acme Corp",
  description: "",
  created_at_ms: 1_700_000_000_000,
  updated_at_ms: 1_700_000_000_000,
};

describe("packages helpers", () => {
  it("builds and parses organization package deep links", () => {
    const href = packagesHref(acmeOrg, {
      registry: "containers",
      image: "backend/api",
      ref: "v1.4.2",
      subtab: "versions",
    });
    expect(href).toBe(
      "/acme?tab=packages&registry=containers&image=backend%2Fapi&ref=v1.4.2&subtab=versions",
    );
    const parsed = parsePackagesRouteState(new URL(href, "https://crab.build"));
    expect(parsed).toEqual({
      registry: "containers",
      image: "backend/api",
      ref: "v1.4.2",
      view: "catalog",
      subtab: "versions",
    });
  });

  it("formats short digests cleanly", () => {
    expect(
      shortDigest(
        "sha256:abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
      ),
    ).toBe("sha256:abcdef012345");
  });

  it("normalizes Dockerfile build history instructions", () => {
    expect(
      normalizeDockerInstruction("/bin/sh -c #(nop) ENV NODE_ENV=production"),
    ).toEqual({
      kind: "ENV",
      command: "ENV NODE_ENV=production",
    });
    expect(
      normalizeDockerInstruction(
        "/bin/sh -c apt-get update && apt-get install",
      ),
    ).toEqual({
      kind: "RUN",
      command: "RUN apt-get update && apt-get install",
    });
    expect(normalizeDockerInstruction("COPY dist /srv/www")).toEqual({
      kind: "COPY",
      command: "COPY dist /srv/www",
    });
  });

  it("summarizes Xet chunked and whole layers", () => {
    const layers: InspectLayerView[] = [
      {
        index: 0,
        digest: "sha256:1111",
        diff_id: null,
        media_type: "application/vnd.oci.image.layer.v1.tar+gzip",
        size: 100_000_000,
        annotations: {},
        storage_kind: "xet",
        xet_recipe: {
          version: 1,
          total_bytes: 100_000_000,
          chunk_count: 1500,
          term_count: 12,
          unique_xorbs: 2,
          packed_bytes: 60_000_000,
        },
        created_by: "COPY model.safetensors /model.safetensors",
        comment: null,
        created: null,
      },
      {
        index: 1,
        digest: "sha256:2222",
        diff_id: null,
        media_type: "application/vnd.oci.image.layer.v1.tar+gzip",
        size: 512_000,
        annotations: {},
        storage_kind: "whole",
        xet_recipe: null,
        created_by: "RUN chmod +x /run.sh",
        comment: null,
        created: null,
      },
    ];
    expect(summarizeXetLayers(layers)).toEqual({
      totalBytes: 100_512_000,
      xetLayers: 1,
      wholeLayers: 1,
      totalChunks: 1500,
      uniqueXorbs: 2,
      totalPackedBytes: 60_000_000,
      dedupRatioLabel: "40% compressed via Xet XORBs",
    });
  });

  it("generates digest-pinned and tag-pinned integration snippets", () => {
    const tagSnippets = buildIntegrationSnippets({
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "containers",
      image: "ml/inference",
      reference: "v2",
    });
    expect(tagSnippets.imageRef).toBe(
      "localhost:8788/acme/containers/ml/inference:v2",
    );
    expect(tagSnippets.dockerLogin).toContain("docker login localhost:8788");
    expect(tagSnippets.githubActions).toContain("docker/build-push-action@v6");

    const digestSnippets = buildIntegrationSnippets({
      host: "registry.crab.build",
      owner: "acme",
      registrySlug: "containers",
      image: "api",
      reference: "sha256:deadbeef",
    });
    expect(digestSnippets.imageRef).toBe(
      "registry.crab.build/acme/containers/api@sha256:deadbeef",
    );
  });
});
