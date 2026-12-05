import { resolveCaa } from "node:dns/promises";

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
