import { resolveCaa, resolveNs } from "node:dns/promises";

export async function checkAmazonCaa(hostname: string, lookup = resolveCaa) {
  const labels = hostname.split(".");
  const allowed = new Set(["amazon.com", "amazontrust.com", "awstrust.com", "amazonaws.com"]);
  for (let index = 0; index < labels.length; index++) {
    const name = labels.slice(index).join(".");
    const records = await lookup(name).catch((error: NodeJS.ErrnoException) => {
      if (error.code === "ENODATA" || error.code === "ENOTFOUND") return [];
      throw new Error(`Could not check the public CAA record for ${name}.`);
    });
    if (!records.length) continue;
    const issuers = records.flatMap((record) => record.issue === undefined ? [] : [record.issue.split(";")[0].trim().toLowerCase()]);
    if (issuers.length && !issuers.some((issuer) => allowed.has(issuer))) {
      throw new Error(`CAA records at ${name} must authorize Amazon before ACM can issue the certificate.`);
    }
    return;
  }
}

export async function checkMailZone(domain: string, zone: string, lookup = resolveNs) {
  const owner = `_domainkey.${domain}`;
  if (owner !== zone && !owner.endsWith(`.${zone}`)) {
    throw new Error(`The SES sender domain ${domain} is outside the Route 53 zone ${zone}.`);
  }
  // A delegated child shadows records placed in its parent, even when the suffix matches.
  for (let name = owner; name !== zone; name = name.slice(name.indexOf(".") + 1)) {
    const servers = await lookup(name).catch((error: NodeJS.ErrnoException) => {
      if (error.code === "ENODATA" || error.code === "ENOTFOUND") return [];
      throw new Error(`Could not check DNS delegation for ${name}.`);
    });
    if (servers.length) throw new Error(`DKIM records belong in the delegated zone ${name}. Check identity.ses.hostedZoneId.`);
  }
}
