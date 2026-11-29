const noStore = [{ key: "Cache-Control", value: "private, no-store" }];
const resource = /^\/downloads\/(?:cached|stream)\/[0-9a-f-]{36}\/(?:0|[1-9][0-9]*)\/[0-9a-f]{40}\/(?:[0-9a-f]{2})+$/;

function denied(status, description) {
  return {
    status: String(status),
    statusDescription: description,
    headers: { "cache-control": noStore },
  };
}

// Viewer authorization runs before cache lookup. Origin-request authorization
// alone would expose warm private bodies after logout or membership removal.
export function createHandler(origin, probe = (url) => fetch(url, {
  method: "HEAD", redirect: "manual", cache: "no-store",
  headers: { "cache-control": "no-store" }, signal: AbortSignal.timeout(3500),
})) {
  const authority = new URL(origin);
  if (authority.protocol !== "https:" || authority.port || authority.pathname !== "/" || authority.search || authority.hash || authority.username || authority.password) {
    throw new Error("Download origin must be a bare HTTPS origin on port 443");
  }
  return async function handler(event) {
    const cf = event.Records[0].cf;
    if (cf.config.eventType === "origin-response") {
      const response = cf.response;
      // Only complete representations seed the cache: native ranges prove
      // selected chunks, while complete reads also prove the whole-file hash.
      // CloudFront checks framing as the reader withholds its final bytes.
      if (cf.request.uri.startsWith("/downloads/cached/") && response.status === "200" && response.headers["x-crab-download-authorized"]?.[0]?.value === "1") {
        response.headers["cache-control"] = [{ key: "Cache-Control", value: "public, max-age=0, s-maxage=86400" }];
      } else {
        response.headers["cache-control"] = noStore;
      }
      return response;
    }
    if (cf.config.eventType === "viewer-response") {
      const response = cf.response;
      response.headers["cache-control"] = noStore;
      delete response.headers["x-crab-download-authorized"];
      return response;
    }
    if (cf.config.eventType !== "viewer-request") return denied(403, "Forbidden");
    const request = cf.request;
    if (!["GET", "HEAD"].includes(request.method) || !resource.test(request.uri)) return denied(403, "Forbidden");
    const query = new URLSearchParams(request.querystring);
    const tickets = query.getAll("ticket");
    if (tickets.length !== 1 || [...query.keys()].some((key) => key !== "ticket") || !/^[A-Za-z0-9_-]{1,8192}$/.test(tickets[0])) return denied(403, "Forbidden");
    const url = new URL(request.uri, authority);
    url.searchParams.set("ticket", tickets[0]);
    try {
      const checked = await probe(url);
      if (checked.status !== 200 || checked.headers.get("x-crab-download-authorized") !== "1") return denied(403, "Forbidden");
      // A real authorization response identifies the ticket's representation.
      // Reject an incomplete proxy response before it can admit a warm hit.
      if (!checked.headers.get("etag") || !/^(0|[1-9][0-9]*)$/.test(checked.headers.get("content-length") ?? "")) return denied(503, "Service Unavailable");
      // Apply the origin's strong-validator rule before cache lookup too.
      // A mismatching resume validator must receive the complete file.
      const conditional = request.headers["if-range"];
      if (request.headers.range && conditional && (conditional.length !== 1 || conditional[0].value !== checked.headers.get("etag"))) {
        delete request.headers.range;
        delete request.headers["if-range"];
      }
    } catch {
      return denied(503, "Service Unavailable");
    }
    // No ambient browser credentials reach the data origin or its cache key.
    delete request.headers.cookie;
    delete request.headers.authorization;
    delete request.headers["accept-encoding"];
    return request;
  };
}
