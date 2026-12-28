import { KeyRoundIcon, TerminalIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import {
  type RegistryVisibility,
  buildEcosystemSnippets,
  buildIntegrationSnippets,
  ecosystemInfo,
  registryHostFromLocation,
} from "./api";
import { CopyButton } from "./copy-button";

export function CommandBlock({
  title,
  description,
  code,
}: {
  title: string;
  description?: string;
  code: string;
}) {
  return (
    <div className="min-w-0 rounded-lg border bg-card">
      <div className="flex items-center justify-between gap-2 border-b bg-muted/40 px-3 py-2">
        <div className="min-w-0">
          <div className="text-xs font-semibold text-foreground">{title}</div>
          {description && (
            <div className="text-xs text-muted-foreground">{description}</div>
          )}
        </div>
        <CopyButton value={code} label="Copy" size="xs" />
      </div>
      <pre className="m-0 overflow-x-auto p-3 font-mono text-xs leading-relaxed whitespace-pre-wrap wrap-anywhere text-foreground">
        <code>{code}</code>
      </pre>
    </div>
  );
}

export function IntegrationDialog({
  open,
  onOpenChange,
  ecosystem = "oci",
  owner,
  registrySlug,
  image,
  reference = "latest",
  packageName,
  filename,
  visibility,
  version = "1.0.0",
  helmChart = false,
  onManageTokens,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  ecosystem?: string;
  owner: string;
  registrySlug: string;
  image?: string;
  reference?: string;
  packageName?: string;
  filename?: string;
  visibility?: RegistryVisibility;
  version?: string;
  /** Opens on the Helm commands for a chart rather than Docker's. */
  helmChart?: boolean;
  onManageTokens?: () => void;
}) {
  const host = registryHostFromLocation();
  const eco = ecosystemInfo(ecosystem);

  if (ecosystem !== "oci") {
    const ecoSnippets = buildEcosystemSnippets({
      ecosystem,
      host,
      owner,
      registrySlug,
      packageName,
      filename,
      visibility,
      version,
    });
    const firstTab = ecoSnippets.tabs[0]?.key ?? "cli";
    return (
      <Dialog open={open} onOpenChange={onOpenChange}>
        <DialogContent className="max-h-[88vh] grid-cols-1 overflow-y-auto wrap-anywhere sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2 text-base">
              <TerminalIcon className="size-4 text-muted-foreground" />
              <span>
                Integrate {eco.shortLabel}: {owner}/{registrySlug}
              </span>
            </DialogTitle>
            <DialogDescription>
              Endpoint:{" "}
              <code className="rounded bg-muted px-1 py-0.5 text-xs">
                {ecoSnippets.endpointUrl}
              </code>
              . Set <code>CRAB_PKG_TOKEN</code> in your environment. Use a read
              token to install or a write token to publish.
            </DialogDescription>
          </DialogHeader>

          <Tabs defaultValue={firstTab} className="min-w-0">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <TabsList className="max-w-full flex-wrap group-data-[orientation=horizontal]/tabs:h-auto [&>button]:h-7">
                {ecoSnippets.tabs.map((tab) => (
                  <TabsTrigger key={tab.key} value={tab.key}>
                    {tab.label}
                  </TabsTrigger>
                ))}
              </TabsList>
              {onManageTokens && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    onOpenChange(false);
                    onManageTokens();
                  }}
                >
                  <KeyRoundIcon />
                  Manage Tokens
                </Button>
              )}
            </div>

            {ecoSnippets.tabs.map((tab) => (
              <TabsContent
                key={tab.key}
                value={tab.key}
                className="mt-3 grid gap-3"
              >
                {tab.blocks.map((block) => (
                  <CommandBlock
                    key={block.title}
                    title={block.title}
                    description={block.description}
                    code={block.code}
                  />
                ))}
              </TabsContent>
            ))}
          </Tabs>
        </DialogContent>
      </Dialog>
    );
  }

  const snippets = buildIntegrationSnippets({
    host,
    owner,
    registrySlug,
    image,
    reference,
  });

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[88vh] grid-cols-1 overflow-y-auto wrap-anywhere sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-base">
            <TerminalIcon className="size-4 text-muted-foreground" />
            <span>Integrate {snippets.repoPath}</span>
          </DialogTitle>
          <DialogDescription>
            OCI registry for images, Helm charts and artifacts. Authenticate
            with username{" "}
            <code className="rounded bg-muted px-1 py-0.5 text-xs">crab</code>{" "}
            and set <code>CRAB_PKG_TOKEN</code> to a scoped token.
          </DialogDescription>
        </DialogHeader>

        <Tabs defaultValue={helmChart ? "helm" : "docker"} className="min-w-0">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <TabsList className="max-w-full flex-wrap group-data-[orientation=horizontal]/tabs:h-auto [&>button]:h-7">
              <TabsTrigger value="docker">Docker CLI</TabsTrigger>
              <TabsTrigger value="helm">Helm</TabsTrigger>
              <TabsTrigger value="gha">GitHub Actions</TabsTrigger>
              <TabsTrigger value="k8s">Kubernetes</TabsTrigger>
              <TabsTrigger value="tools">Skopeo / ORAS</TabsTrigger>
            </TabsList>
            {onManageTokens && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => {
                  onOpenChange(false);
                  onManageTokens();
                }}
              >
                <KeyRoundIcon />
                Manage Tokens
              </Button>
            )}
          </div>

          <TabsContent value="docker" className="mt-3 grid gap-3">
            <CommandBlock
              title="1. Authenticate Docker CLI"
              description="Requires read token for pull, or write token for push."
              code={snippets.dockerLogin}
            />
            <CommandBlock
              title="2. Build & Push"
              description="Push the image to this registry using a write token."
              code={snippets.dockerBuildPush}
            />
            <CommandBlock title="3. Pull Image" code={snippets.dockerPull} />
          </TabsContent>

          <TabsContent value="helm" className="mt-3 grid gap-3">
            <CommandBlock
              title="1. Authenticate Helm"
              description="Requires read token for pull and install, or write token for push."
              code={snippets.helmLogin}
            />
            <CommandBlock
              title="2. Package & Push a Chart"
              description="Charts may depend on other oci:// charts in this registry."
              code={snippets.helmPush}
            />
            <CommandBlock
              title="3. Install the Chart"
              code={snippets.helmInstall}
            />
          </TabsContent>

          <TabsContent value="gha" className="mt-3 grid gap-3">
            <CommandBlock
              title="GitHub Actions Workflow"
              description="Store a write-scoped crab_pkg_ token in repository secret CRAB_REGISTRY_TOKEN."
              code={snippets.githubActions}
            />
          </TabsContent>

          <TabsContent value="k8s" className="mt-3 grid gap-3">
            <CommandBlock
              title="1. Create imagePullSecret"
              description="Use a dedicated read-only crab_pkg_ token for cluster workloads."
              code={snippets.kubernetesSecret}
            />
            <CommandBlock
              title="2. Reference Image in Deployment"
              code={snippets.kubernetesPod}
            />
          </TabsContent>

          <TabsContent value="tools" className="mt-3 grid gap-3">
            <CommandBlock
              title="Inspect Remote Manifest with Skopeo"
              description="Inspect multi-arch platforms and config without pulling blobs."
              code={snippets.skopeoInspect}
            />
            <CommandBlock
              title="Attach SBOM / Signature via OCI 1.1 Referrers (ORAS)"
              description="Attached artifacts appear under the Referrers tab in the inspector."
              code={snippets.orasAttach}
            />
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  );
}
