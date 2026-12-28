import { describe, expect, it, vi } from "vitest";
import {
  buildEcosystemSnippets,
  buildInstallCommand,
  buildIntegrationSnippets,
  ecosystemEndpointDisplay,
  ecosystemInfo,
  isHelmChart,
  mutatePackage,
  registryPageUrl,
  normalizeDockerInstruction,
  packagesHref,
  parsePackagesRouteState,
  retentionRules,
  shortDigest,
  summarizeXetLayers,
  type InspectLayerView,
  type ManifestRecord,
} from "./api";
import { ecosystemProfile } from "./ecosystem-meta";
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
      ecosystem: undefined,
      registry: "containers",
      image: "backend/api",
      ref: "v1.4.2",
      pkg: undefined,
      ver: undefined,
      view: "catalog",
      subtab: "versions",
    });

    const ecoHref = packagesHref(acmeOrg, {
      ecosystem: "cargo",
      view: "tokens",
    });
    expect(ecoHref).toBe("/acme?tab=packages&ecosystem=cargo&view=tokens");
    expect(
      parsePackagesRouteState(new URL(ecoHref, "https://crab.build")),
    ).toEqual({
      ecosystem: "cargo",
      registry: undefined,
      image: undefined,
      ref: undefined,
      pkg: undefined,
      ver: undefined,
      view: "tokens",
      subtab: undefined,
    });

    const pypiHref = packagesHref(acmeOrg, {
      ecosystem: "pypi",
      registry: "python",
      pkg: "acme-sdk",
      ver: "1.2.3",
      subtab: "assets",
    });
    expect(
      parsePackagesRouteState(new URL(pypiHref, "https://crab.build")),
    ).toEqual({
      ecosystem: "pypi",
      registry: "python",
      image: undefined,
      ref: undefined,
      pkg: "acme-sdk",
      ver: "1.2.3",
      view: "catalog",
      subtab: "assets",
    });
  });

  it("formats ecosystem endpoints and differentiated management profiles", () => {
    expect(
      ecosystemEndpointDisplay("oci", "localhost:8788", "acme", "containers"),
    ).toBe("localhost:8788/acme/containers");
    expect(
      ecosystemEndpointDisplay("cargo", "localhost:8788", "acme", "crates"),
    ).toBe("sparse+http://localhost:8788/pkg/acme/crates/cargo/index/");
    expect(
      ecosystemEndpointDisplay("pypi", "registry.crab.build", "acme", "python"),
    ).toBe("https://registry.crab.build/pkg/acme/python/pypi/simple/");

    expect(ecosystemProfile("oci").itemLabelPlural).toBe("Images");
    expect(ecosystemProfile("cargo").itemLabelPlural).toBe("Crates");
    expect(ecosystemProfile("pypi").protocolBadge).toBe("PEP 503 / PEP 691");
    expect(ecosystemProfile("generic").supportsBrowserUpload).toBe(true);
    expect(ecosystemProfile("npm").supportsBrowserUpload).toBe(false);
  });

  it("formats ecosystem install commands and integration snippets", () => {
    expect(ecosystemInfo("pypi").shortLabel).toBe("PyPI");
    expect(
      buildInstallCommand({
        ecosystem: "pypi",
        host: "localhost:8788",
        owner: "acme",
        registrySlug: "python",
        packageName: "acme-sdk",
        version: "0.4.2",
      }),
    ).toBe(
      "pip install --index-url http://localhost:8788/pkg/acme/python/pypi/simple/ acme-sdk==0.4.2",
    );
    expect(
      buildInstallCommand({
        ecosystem: "npm",
        host: "registry.crab.build",
        owner: "acme",
        registrySlug: "npm",
        packageName: "@acme/sdk",
        version: "1.2.0",
      }),
    ).toBe(
      "npm install @acme/sdk@1.2.0 --registry=https://registry.crab.build/pkg/acme/npm/npm",
    );
    const cargo = buildEcosystemSnippets({
      ecosystem: "cargo",
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "crates",
      packageName: "acme-core",
      version: "0.1.0",
    });
    expect(cargo.endpointUrl).toBe(
      "sparse+http://localhost:8788/pkg/acme/crates/cargo/index/",
    );
  });

  it("puts PyPI credentials in an index URL on the endpoint's scheme", () => {
    const pypi = buildEcosystemSnippets({
      ecosystem: "pypi",
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "wheels",
      packageName: "acme-sdk",
      version: "1.0.0",
    });
    expect(pypi.tabs[0].blocks[0].code).toBe(
      "pip install --index-url http://crab:$CRAB_PKG_TOKEN@localhost:8788/pkg/acme/wheels/pypi/simple/ acme-sdk==1.0.0",
    );
  });

  it.each(["pypi", "rubygems"])(
    "omits credentials from public %s install URLs",
    (ecosystem) => {
      const { tabs } = buildEcosystemSnippets({
        ecosystem,
        host: "crab.example",
        owner: "acme",
        registrySlug: "open",
        visibility: "public",
      });
      const code =
        ecosystem === "pypi" ? tabs[0].blocks[0].code : tabs[1].blocks[1].code;
      expect(code).toContain(
        `https://crab.example/pkg/acme/open/${ecosystem}/`,
      );
    },
  );

  it("configures the Cargo credential provider private registries need", () => {
    const cargo = buildEcosystemSnippets({
      ecosystem: "cargo",
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "crates",
      packageName: "acme-core",
      version: "0.1.0",
    });
    expect(cargo.tabs[0].blocks[0].code).toBe(
      '[registries.crab-crates]\nindex = "sparse+http://localhost:8788/pkg/acme/crates/cargo/index/"\ncredential-provider = "cargo:token"',
    );
  });

  it("shows Maven consumers the repository and dependency to declare", () => {
    const maven = buildEcosystemSnippets({
      ecosystem: "maven",
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "java",
      packageName: "com.acme:sdk-core",
      version: "1.2.0",
    });
    expect(maven.tabs[1].blocks[1].code).toBe(
      "<repositories>\n  <repository>\n    <id>crab-java</id>\n    <url>http://localhost:8788/pkg/acme/java/maven</url>\n  </repository>\n</repositories>\n\n<dependencies>\n  <dependency>\n    <groupId>com.acme</groupId>\n    <artifactId>sdk-core</artifactId>\n    <version>1.2.0</version>\n  </dependency>\n</dependencies>",
    );
  });

  it("installs NuGet packages by their own id rather than the registry key", () => {
    expect(
      buildInstallCommand({
        ecosystem: "nuget",
        host: "crab.example",
        owner: "acme",
        registrySlug: "nupkgs",
        packageName: "crab.lib",
        displayName: "Crab.Lib",
        version: "1.0.0",
      }),
    ).toBe(
      "dotnet add package Crab.Lib --version 1.0.0 --source https://crab.example/pkg/acme/nupkgs/nuget/v3/index.json",
    );
  });

  it("allows plain HTTP only for local NuGet sources", () => {
    const add = (host: string) =>
      buildEcosystemSnippets({
        ecosystem: "nuget",
        host,
        owner: "acme",
        registrySlug: "nupkgs",
        packageName: "Acme.Sdk",
      }).tabs[0].blocks[0].code;
    expect([add("localhost:8788"), add("crab.example")]).toEqual([
      "dotnet nuget add source http://localhost:8788/pkg/acme/nupkgs/nuget/v3/index.json --name crab-nupkgs --username crab --password $CRAB_PKG_TOKEN --store-password-in-clear-text --allow-insecure-connections",
      "dotnet nuget add source https://crab.example/pkg/acme/nupkgs/nuget/v3/index.json --name crab-nupkgs --username crab --password $CRAB_PKG_TOKEN --store-password-in-clear-text",
    ]);
  });

  it("installs a platform gem by its gem version alone", () => {
    expect(
      buildInstallCommand({
        ecosystem: "rubygems",
        host: "localhost:8788",
        owner: "acme",
        registrySlug: "gems",
        packageName: "crab_native",
        version: "1.0.0-x86_64-linux",
      }),
    ).toBe(
      "gem install crab_native -v 1.0.0 --source http://localhost:8788/pkg/acme/gems/rubygems/",
    );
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

  it("gives Helm charts commands on the repository above the chart", () => {
    const snippets = buildIntegrationSnippets({
      host: "registry.crab.build",
      owner: "acme",
      registrySlug: "charts",
      image: "platform/crab-app",
      reference: "0.3.0_build.7",
    });
    expect([snippets.helmPush, snippets.helmInstall]).toEqual([
      "helm package ./crab-app\nhelm push crab-app-0.3.0+build.7.tgz oci://registry.crab.build/acme/charts/platform",
      "helm install crab-app oci://registry.crab.build/acme/charts/platform/crab-app --version 0.3.0+build.7",
    ]);
  });

  it("pulls local charts by digest over plain HTTP", () => {
    const snippets = buildIntegrationSnippets({
      host: "localhost:8788",
      owner: "acme",
      registrySlug: "charts",
      image: "crab-app",
      reference: "sha256:deadbeef",
    });
    expect(snippets.helmPull).toBe(
      "helm pull oci://localhost:8788/acme/charts/crab-app@sha256:deadbeef --plain-http",
    );
  });

  it("recognizes Helm charts by their config media type", () => {
    const manifest = (artifact_type: string | null) =>
      ({ artifact_type }) as ManifestRecord;
    expect([
      isHelmChart(manifest("application/vnd.cncf.helm.config.v1+json")),
      isHelmChart(manifest(null)),
      isHelmChart(null),
    ]).toEqual([true, false, false]);
  });

  it("accepts only whole retention values the server accepts", () => {
    expect(
      [
        ["0", "1"],
        ["3650", "1000"],
        ["3651", "5"],
        ["30", "0"],
        ["1.5", "5"],
        ["", "5"],
      ].map(([days, keep]) => retentionRules(days, keep)),
    ).toEqual([
      { delete_after_days: 0, keep_latest: 1 },
      { delete_after_days: 3650, keep_latest: 1000 },
      null,
      null,
      null,
      null,
    ]);
  });
});

describe("registry pages", () => {
  it("keeps the ecosystem and prefix when following the server cursor", () => {
    const root = "/api/owners/acme/package-registries";
    expect([
      registryPageUrl(root),
      registryPageUrl(root, "npm", "app_", "app_web"),
    ]).toEqual([
      root + "?limit=12&include_usage=false",
      root +
        "?limit=12&include_usage=false&ecosystem=npm&prefix=app_&after=app_web",
    ]);
  });
});

describe("registry setup and recovery", () => {
  const coordinates = {
    host: "localhost.example",
    owner: "acme",
    registrySlug: "builds",
    ecosystem: "generic",
    packageName: "tool #1",
    version: "1.0+test",
    filename: "build $(date).bin",
  };

  it("quotes the selected asset and references a token only for authenticated downloads", () => {
    const url =
      '"https://localhost.example/pkg/acme/builds/generic/tool%20%231/1.0%2Btest/build%20%24(date).bin"';
    expect(buildInstallCommand(coordinates)).toBe(
      `curl -fsS -H "Authorization: Bearer $CRAB_PKG_TOKEN" -O ${url}`,
    );
    expect(
      buildEcosystemSnippets({ ...coordinates, visibility: "public" }).tabs[0]
        .blocks[0].code,
    ).toBe(`curl -fsS -O ${url}`);
    expect(
      buildInstallCommand({ ...coordinates, filename: undefined }),
    ).toBeNull();
  });

  it("configures an unscoped npm package without redirecting other packages", () => {
    const { tabs } = buildEcosystemSnippets({
      ...coordinates,
      ecosystem: "npm",
      packageName: "tool",
    });
    expect(tabs[0].blocks[0].code).toBe(
      "//localhost.example/pkg/acme/builds/npm/:_authToken=${CRAB_PKG_TOKEN}",
    );
    expect(tabs[0].blocks[1].code).toContain(
      "npm install tool@1.0+test --registry=https://localhost.example/pkg/acme/builds/npm/",
    );
  });

  it("links directly to the recovery window", () => {
    const url = new URL(
      packagesHref(acmeOrg, { registry: "builds", view: "deleted" }),
      "https://crab.build",
    );
    expect(parsePackagesRouteState(url)).toMatchObject({
      registry: "builds",
      view: "deleted",
    });
  });

  it("distinguishes a sign-in page from a mutation acknowledgment", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValueOnce(new Response("<html>Sign in</html>"))
        .mockResolvedValueOnce(new Response(null, { status: 204 })),
    );
    try {
      await expect(mutatePackage("csrf", "/test", "POST")).rejects.toThrow(
        "did not confirm",
      );
      await expect(
        mutatePackage("csrf", "/test", "DELETE"),
      ).resolves.toBeUndefined();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
