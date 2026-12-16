import { useEffect, useState } from "react";
import { KeyRoundIcon, ShieldAlertIcon, Trash2Icon } from "lucide-react";
import { Result } from "@/components/request/result";
import { RelativeTime } from "@/components/discussion/time";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { useRequest } from "@/lib/api";
import { date } from "@/lib/format";
import {
  ecosystemEndpointDisplay,
  mutatePackage,
  registryHostFromLocation,
  visibilityLabel,
  type CreatedRegistryToken,
  type RegistryRecord,
  type RegistryVisibility,
  type TokenScope,
  type TokensResponse,
} from "./api";
import { CopyButton } from "./copy-button";
import { ecosystemProfile } from "./ecosystem-meta";
import { RetentionSettings } from "./retention-settings";

const SCOPE_LABELS: { scope: TokenScope; label: string }[] = [
  { scope: "read", label: "Read" },
  { scope: "write", label: "Write" },
  { scope: "admin", label: "Admin" },
];

const EXPIRY_OPTIONS: { value: string; label: string; days?: number }[] = [
  { value: "30", label: "30 days", days: 30 },
  { value: "90", label: "90 days", days: 90 },
  { value: "365", label: "1 year", days: 365 },
  { value: "never", label: "No expiry" },
];

export function RegistrySettings({
  registry,
  csrf,
  owner,
  section = "all",
  onUpdated,
  onRetired,
}: {
  registry: RegistryRecord;
  csrf: string;
  owner: boolean;
  section?: "tokens" | "settings" | "all";
  onUpdated: () => void;
  onRetired: () => void;
}) {
  const profile = ecosystemProfile(registry.ecosystem);
  const showTokens = section === "all" || section === "tokens";
  const showSettings = section === "all" || section === "settings";
  const [tokenRev, setTokenRev] = useState(0);
  const tokensState = useRequest<TokensResponse>(
    `/api/package-registries/${encodeURIComponent(registry.id)}/tokens`,
    undefined,
    undefined,
    { revision: tokenRev },
  );

  const [tokenName, setTokenName] = useState("");
  const [tokenScope, setTokenScope] = useState<TokenScope>("write");
  const [expiryPreset, setExpiryPreset] = useState("90");
  const [createdSecret, setCreatedSecret] =
    useState<CreatedRegistryToken | null>(null);
  const [tokenBusy, setTokenBusy] = useState(false);
  const [tokenError, setTokenError] = useState<string>();

  const [displayName, setDisplayName] = useState(registry.display_name);
  const [description, setDescription] = useState(registry.description);
  const [visibility, setVisibility] = useState<RegistryVisibility>(
    registry.visibility,
  );
  const [policyBusy, setPolicyBusy] = useState(false);
  const [policyError, setPolicyError] = useState<string>();
  const [policySaved, setPolicySaved] = useState(false);

  const [confirmRetire, setConfirmRetire] = useState(false);
  const [retireError, setRetireError] = useState<string>();
  const [retireBusy, setRetireBusy] = useState(false);

  useEffect(() => {
    setDisplayName(registry.display_name);
    setDescription(registry.description);
    setVisibility(registry.visibility);
    setPolicySaved(false);
    setPolicyError(undefined);
    setCreatedSecret(null);
  }, [
    registry.id,
    registry.policy_revision,
    registry.display_name,
    registry.description,
    registry.visibility,
  ]);

  const host = registryHostFromLocation();
  const origin =
    host.startsWith("localhost") || host.startsWith("127.0.0.1")
      ? `http://${host}`
      : `https://${host}`;

  async function createToken(event: React.FormEvent) {
    event.preventDefault();
    const trimmed = tokenName.trim();
    if (!trimmed) return;
    setTokenBusy(true);
    setTokenError(undefined);
    try {
      const preset = EXPIRY_OPTIONS.find((item) => item.value === expiryPreset);
      const expires_at_ms = preset?.days
        ? Date.now() + preset.days * 86_400_000
        : undefined;
      const created = await mutatePackage<CreatedRegistryToken>(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/tokens`,
        "POST",
        {
          name: trimmed,
          scope: tokenScope,
          ...(expires_at_ms !== undefined ? { expires_at_ms } : {}),
        },
      );
      if (created) {
        setCreatedSecret(created);
        setTokenName("");
        setTokenRev((v) => v + 1);
      }
    } catch (error) {
      setTokenError(
        error instanceof Error ? error.message : "Failed to create token",
      );
    } finally {
      setTokenBusy(false);
    }
  }

  async function revokeToken(tokenId: string) {
    setTokenBusy(true);
    setTokenError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/tokens/${encodeURIComponent(tokenId)}`,
        "DELETE",
      );
      setTokenRev((v) => v + 1);
    } catch (error) {
      setTokenError(
        error instanceof Error ? error.message : "Failed to revoke token",
      );
    } finally {
      setTokenBusy(false);
    }
  }

  async function savePolicy(event: React.FormEvent) {
    event.preventDefault();
    setPolicyBusy(true);
    setPolicyError(undefined);
    setPolicySaved(false);
    try {
      await mutatePackage<RegistryRecord>(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}`,
        "PATCH",
        {
          expected_policy_revision: registry.policy_revision,
          display_name: displayName.trim() || registry.slug,
          description: description.trim(),
          visibility,
        },
      );
      setPolicySaved(true);
      onUpdated();
    } catch (error) {
      setPolicyError(
        error instanceof Error ? error.message : "Failed to update policy",
      );
    } finally {
      setPolicyBusy(false);
    }
  }

  async function retireRegistry() {
    setRetireBusy(true);
    setRetireError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}`,
        "DELETE",
      );
      setConfirmRetire(false);
      onRetired();
    } catch (error) {
      setRetireError(
        error instanceof Error ? error.message : "Failed to retire registry",
      );
    } finally {
      setRetireBusy(false);
    }
  }

  const endpointUrl = ecosystemEndpointDisplay(
    registry.ecosystem,
    host,
    registry.owner,
    registry.slug,
  );

  return (
    <div className="grid gap-6">
      {showTokens && (
        <Card>
          <CardHeader className="border-b">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <CardTitle className="flex items-center gap-2 text-base">
                  <KeyRoundIcon className="size-4 text-muted-foreground" />
                  <span>{profile.shortLabel} Registry Access Tokens</span>
                </CardTitle>
                <CardDescription>
                  Mint scoped <code className="text-xs">crab_pkg_</code> tokens
                  for {profile.name} CLI, CI/CD, and automated workflows.
                </CardDescription>
              </div>
            </div>
          </CardHeader>

          <CardContent className="grid gap-5">
            {createdSecret &&
              (() => {
                const base = `${origin}/pkg/${registry.owner}/${registry.slug}/${registry.ecosystem}`;
                const quickCmd =
                  registry.ecosystem === "oci"
                    ? `echo "${createdSecret.secret}" | docker login ${host} -u crab --password-stdin`
                    : registry.ecosystem === "cargo"
                      ? `cargo login --registry crab-${registry.slug} "${createdSecret.secret}"`
                      : registry.ecosystem === "pypi"
                        ? `twine upload --repository-url ${base}/ -u crab -p "${createdSecret.secret}" dist/*`
                        : registry.ecosystem === "npm"
                          ? `npm config set //${host}/pkg/${registry.owner}/${registry.slug}/npm/:_authToken "${createdSecret.secret}"`
                          : registry.ecosystem === "maven"
                            ? `curl -fsSL -u crab:${createdSecret.secret} --upload-file artifact.jar "${base}/com/acme/lib/1.0.0/lib-1.0.0.jar"`
                            : registry.ecosystem === "nuget"
                              ? `dotnet nuget push My.Package.1.0.0.nupkg --source ${base}/v3/index.json --api-key ${createdSecret.secret}`
                              : registry.ecosystem === "rubygems"
                                ? `GEM_HOST_API_KEY=${createdSecret.secret} gem push --host ${base} my_gem-1.0.0.gem`
                                : `curl -fsSL -H "Authorization: Bearer ${createdSecret.secret}" "${base}/<pkg>/<version>/<file>"`;
                return (
                  <div
                    role="status"
                    className="grid gap-3 rounded-lg border border-success/40 bg-success/10 p-4"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="text-sm font-semibold text-foreground">
                        Token “{createdSecret.summary.name}” created — copy it
                        now
                      </div>
                      <Button
                        type="button"
                        size="xs"
                        variant="ghost"
                        onClick={() => setCreatedSecret(null)}
                      >
                        Dismiss
                      </Button>
                    </div>
                    <p className="m-0 text-xs text-muted-foreground">
                      This secret is shown once and never stored in plaintext.
                    </p>
                    <div className="flex flex-wrap items-center gap-2 rounded-md border bg-background px-3 py-2 font-mono text-xs">
                      <span className="min-w-0 flex-1 break-all select-all">
                        {createdSecret.secret}
                      </span>
                      <CopyButton
                        value={createdSecret.secret}
                        label="Copy secret"
                        size="xs"
                      />
                    </div>
                    <div className="flex flex-wrap items-center gap-2 rounded-md border bg-background px-3 py-2 font-mono text-xs">
                      <span className="min-w-0 flex-1 break-all">
                        {quickCmd}
                      </span>
                      <CopyButton
                        value={quickCmd}
                        label="Copy command"
                        size="xs"
                      />
                    </div>
                  </div>
                );
              })()}

            {tokenError && (
              <p
                role="alert"
                className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
              >
                {tokenError}
              </p>
            )}

            {owner && (
              <form
                onSubmit={createToken}
                className="grid gap-4 rounded-lg border bg-muted/20 p-4"
              >
                <div className="grid gap-4 md:grid-cols-[minmax(0,1fr)_auto]">
                  <div className="grid gap-1.5">
                    <Label htmlFor="pkg-token-name">Token name</Label>
                    <Input
                      id="pkg-token-name"
                      placeholder={profile.tokenPlaceholder}
                      value={tokenName}
                      onChange={(e) => setTokenName(e.target.value)}
                      disabled={tokenBusy}
                    />
                  </div>
                  <div className="grid gap-1.5">
                    <Label>Expiration</Label>
                    <div className="flex flex-wrap gap-1.5">
                      {EXPIRY_OPTIONS.map((opt) => (
                        <Button
                          key={opt.value}
                          type="button"
                          size="sm"
                          variant={
                            expiryPreset === opt.value ? "secondary" : "outline"
                          }
                          onClick={() => setExpiryPreset(opt.value)}
                        >
                          {opt.label}
                        </Button>
                      ))}
                    </div>
                  </div>
                </div>

                <div className="grid gap-2 sm:grid-cols-3">
                  {SCOPE_LABELS.map((item) => (
                    <button
                      key={item.scope}
                      type="button"
                      onClick={() => setTokenScope(item.scope)}
                      className={`rounded-lg border p-3 text-left transition-colors ${
                        tokenScope === item.scope
                          ? "border-foreground bg-background shadow-xs"
                          : "border-border bg-card/50 hover:bg-muted/40"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-sm font-semibold">
                          {item.label}
                        </span>
                        <Badge
                          variant={
                            tokenScope === item.scope ? "default" : "outline"
                          }
                        >
                          {item.scope}
                        </Badge>
                      </div>
                      <p className="mt-1 mb-0 text-xs text-muted-foreground">
                        {profile.tokenScopes[item.scope]}
                      </p>
                    </button>
                  ))}
                </div>

                <div className="flex justify-end">
                  <Button
                    type="submit"
                    disabled={tokenBusy || tokenName.trim().length === 0}
                  >
                    {tokenBusy ? "Minting..." : "Create Package Token"}
                  </Button>
                </div>
              </form>
            )}

            <Result state={tokensState} timingLabel="Registry tokens">
              {({ tokens }) =>
                tokens.length === 0 ? (
                  <p className="m-0 rounded-lg border p-6 text-center text-sm text-muted-foreground">
                    No access tokens have been minted for this registry yet.
                  </p>
                ) : (
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Name</TableHead>
                        <TableHead>Scope</TableHead>
                        <TableHead>Created</TableHead>
                        <TableHead>Expires</TableHead>
                        <TableHead>Status</TableHead>
                        {owner && (
                          <TableHead className="text-right">Action</TableHead>
                        )}
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {tokens.map((tok) => (
                        <TableRow key={tok.token_id}>
                          <TableCell className="font-medium">
                            <div>{tok.name}</div>
                            <div className="font-mono text-xs text-muted-foreground">
                              {tok.token_id.slice(0, 8)}
                            </div>
                          </TableCell>
                          <TableCell>
                            <Badge
                              variant={
                                tok.scope === "admin"
                                  ? "destructive"
                                  : tok.scope === "write"
                                    ? "info"
                                    : "outline"
                              }
                            >
                              {tok.scope}
                            </Badge>
                          </TableCell>
                          <TableCell className="text-xs text-muted-foreground">
                            <RelativeTime value={tok.created_at_ms} />
                          </TableCell>
                          <TableCell className="text-xs text-muted-foreground">
                            {tok.expires_at_ms
                              ? date(Math.floor(tok.expires_at_ms / 1000))
                              : "Never"}
                          </TableCell>
                          <TableCell>
                            {tok.revoked_at_ms ? (
                              <Badge variant="outline">Revoked</Badge>
                            ) : (
                              <Badge variant="success">Active</Badge>
                            )}
                          </TableCell>
                          {owner && (
                            <TableCell className="text-right">
                              {!tok.revoked_at_ms && (
                                <Button
                                  type="button"
                                  size="xs"
                                  variant="outline"
                                  disabled={tokenBusy}
                                  onClick={() => revokeToken(tok.token_id)}
                                >
                                  <Trash2Icon />
                                  Revoke
                                </Button>
                              )}
                            </TableCell>
                          )}
                        </TableRow>
                      ))}
                    </TableBody>
                  </Table>
                )
              }
            </Result>
          </CardContent>
        </Card>
      )}

      {showSettings && (
        <>
          <Card>
            <CardHeader className="border-b">
              <CardTitle className="text-base">
                {profile.shortLabel} Protocol & Capabilities
              </CardTitle>
              <CardDescription>
                Endpoint: <code className="text-xs">{endpointUrl}</code>
              </CardDescription>
            </CardHeader>
            <CardContent className="grid gap-3 pt-4">
              <div className="flex flex-wrap items-center gap-2">
                <Badge
                  variant="outline"
                  className={`font-mono text-xs ${profile.accentBadgeClass}`}
                >
                  {profile.protocolBadge}
                </Badge>
                <Badge variant="secondary" className="font-mono text-xs">
                  Storage gen #{registry.storage_generation}
                </Badge>
              </div>
              <ul className="m-0 grid list-disc gap-1 pl-4 text-xs text-muted-foreground">
                {profile.highlights.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            </CardContent>
          </Card>

          <Card>
            <CardHeader className="border-b">
              <CardTitle className="text-base">
                Registry Policy & Visibility
              </CardTitle>
              <CardDescription>
                Policy revision #{registry.policy_revision} · Current
                visibility:{" "}
                <strong>{visibilityLabel(registry.visibility)}</strong>
              </CardDescription>
            </CardHeader>
            <CardContent>
              <form onSubmit={savePolicy} className="grid gap-4">
                {policyError && (
                  <p
                    role="alert"
                    className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
                  >
                    {policyError}
                  </p>
                )}
                {policySaved && (
                  <p
                    role="status"
                    className="m-0 rounded-lg border border-success/40 bg-success/10 px-3 py-2 text-sm text-foreground"
                  >
                    Registry policy saved.
                  </p>
                )}
                <div className="grid gap-4 sm:grid-cols-2">
                  <div className="grid gap-1.5">
                    <Label htmlFor="pkg-display-name">Display name</Label>
                    <Input
                      id="pkg-display-name"
                      value={displayName}
                      onChange={(e) => setDisplayName(e.target.value)}
                      disabled={!owner || policyBusy}
                    />
                  </div>
                  <div className="grid gap-1.5">
                    <Label htmlFor="pkg-description">Description</Label>
                    <Input
                      id="pkg-description"
                      value={description}
                      onChange={(e) => setDescription(e.target.value)}
                      disabled={!owner || policyBusy}
                    />
                  </div>
                </div>

                <div className="grid gap-2 sm:grid-cols-3">
                  {(
                    ["private", "internal", "public"] as RegistryVisibility[]
                  ).map((vis) => (
                    <button
                      key={vis}
                      type="button"
                      disabled={!owner || policyBusy}
                      onClick={() => setVisibility(vis)}
                      className={`rounded-lg border p-3 text-left transition-colors disabled:opacity-60 ${
                        visibility === vis
                          ? "border-foreground bg-muted/40"
                          : "border-border bg-card hover:bg-muted/30"
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-sm font-semibold">
                          {visibilityLabel(vis)}
                        </span>
                        <Badge
                          variant={visibility === vis ? "default" : "outline"}
                        >
                          {vis}
                        </Badge>
                      </div>
                      <p className="mt-1 mb-0 text-xs text-muted-foreground">
                        {profile.visibilityDetails[vis]}
                      </p>
                    </button>
                  ))}
                </div>

                {owner && (
                  <div className="flex justify-end">
                    <Button type="submit" disabled={policyBusy}>
                      {policyBusy ? "Saving..." : "Save Policy"}
                    </Button>
                  </div>
                )}
              </form>
            </CardContent>
          </Card>

          {registry.ecosystem !== "oci" && (
            <RetentionSettings
              registry={registry}
              csrf={csrf}
              owner={owner}
              onUpdated={onUpdated}
            />
          )}

          {owner && (
            <Card className="border-destructive-border">
              <CardHeader>
                <CardTitle className="flex items-center gap-2 text-base text-destructive-muted-foreground">
                  <ShieldAlertIcon className="size-4" />
                  <span>Retire Registry</span>
                </CardTitle>
                <CardDescription>
                  Retiring{" "}
                  <code className="text-xs">
                    {registry.owner}/{registry.slug}
                  </code>{" "}
                  immediately disables all {profile.shortLabel} endpoints and
                  access tokens for this registry.
                </CardDescription>
              </CardHeader>
              <CardContent>
                {retireError && (
                  <p
                    role="alert"
                    className="mb-3 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
                  >
                    {retireError}
                  </p>
                )}
                <Button
                  type="button"
                  variant="destructive"
                  onClick={() => setConfirmRetire(true)}
                >
                  Retire Registry
                </Button>
              </CardContent>
            </Card>
          )}
        </>
      )}

      <Dialog open={confirmRetire} onOpenChange={setConfirmRetire}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              Retire “{registry.display_name || registry.slug}”?
            </DialogTitle>
            <DialogDescription>
              All {profile.shortLabel} protocol endpoints and tokens for{" "}
              <code className="text-xs">
                {registry.owner}/{registry.slug}
              </code>{" "}
              will stop accepting requests immediately.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter showCloseButton>
            <Button
              type="button"
              variant="destructive"
              disabled={retireBusy}
              onClick={retireRegistry}
            >
              {retireBusy ? "Retiring..." : "Confirm Retire"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
