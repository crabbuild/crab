import { httpsUrl } from "./settings";

export async function checkDiscovery(issuer: string) {
  const endpoint = `${httpsUrl(issuer, "OIDC issuer").replace(/\/$/, "")}/.well-known/openid-configuration`;
  const result = await fetch(endpoint, { redirect: "error", signal: AbortSignal.timeout(10_000) });
  if (!result.ok) throw new Error(`OIDC discovery returned HTTP ${result.status}.`);
  const metadata = await result.json() as Record<string, unknown> | null;
  if (!metadata || metadata.issuer !== issuer) {
    throw new Error("The discovery issuer must exactly match identity.issuer, including any trailing slash.");
  }
  for (const key of ["authorization_endpoint", "token_endpoint", "jwks_uri"]) {
    httpsUrl(metadata[key], `OIDC discovery ${key}`, true);
  }
  if (Array.isArray(metadata.code_challenge_methods_supported) && !metadata.code_challenge_methods_supported.includes("S256")) {
    throw new Error("The OIDC provider must support S256 PKCE.");
  }
}

export async function runCli(run: () => Promise<void>) {
  try {
    await run();
  } catch (error) {
    console.error(error instanceof Error ? error.message : "Crab deployment command failed.");
    process.exitCode = 1;
  }
}
