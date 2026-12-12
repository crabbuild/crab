import { parseArgs } from "node:util";
import { checkDiscovery, runCli } from "./onboarding";
import { deploymentUrls } from "./settings";

void runCli(async () => {
  const { values } = parseArgs({ options: {
    hostname: { type: "string" },
    provider: { type: "string" },
    issuer: { type: "string" },
  } });
  const { hostname, provider, issuer } = values;
  if (provider !== "github" && provider !== "oidc") {
    throw new Error("Choose --provider github or --provider oidc.");
  }
  if ((provider === "oidc") !== Boolean(issuer)) {
    throw new Error("Supply --issuer for OIDC registration.");
  }
  const urls = deploymentUrls(hostname);
  if (issuer) await checkDiscovery(issuer);

  console.log(JSON.stringify({
    homepageUrl: urls.origin,
    callbackUrl: urls.callback,
    ...(issuer ? {
      issuer,
      responseType: "code",
      pkce: "S256",
      backchannelLogoutUrl: urls.backchannelLogout,
      backchannelLogoutSessionRequired: false,
      scimBaseUrl: urls.scim,
      scimExternalId: "sub",
    } : {}),
  }, null, 2));
});
