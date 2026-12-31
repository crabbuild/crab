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
export function createHandler(origin, probe = (url, request) => fetch(url, {
  method: "HEAD", redirect: "manual", cache: "no-store",
  headers: {
    "cache-control": "no-store", "x-crab-download-probe": "1",
    ...(request.method === "GET" && request.headers.range?.length === 1 ? { range: request.headers.range[0].value } : {}),
    ...(request.method === "GET" && request.headers["if-range"] ? { "if-range": request.headers["if-range"].map((header) => header.value).join(",") } : {}),
  }, signal: AbortSignal.timeout(3500),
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
      const length = response.headers["content-length"]?.[0]?.value;
      const framed = /^(0|[1-9][0-9]*)$/.test(length ?? "") && BigInt(length) <= 50000000000n;
      if (cf.request.method === "GET" && cf.request.uri.startsWith("/downloads/cached/") && response.status === "200" && response.headers["x-crab-download-authorized"]?.[0]?.value === "1" && response.headers.etag?.length === 1 && response.headers.etag[0].value && framed && !response.headers["content-range"] && !response.headers["content-encoding"]) {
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
      delete response.headers["x-crab-download-range"];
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
      const checked = await probe(url, request);
      // Preserve retryable origin overload/failure without admitting cached
      // bytes or misreporting a temporary outage as lost authorization.
      if (checked.status === 429 || checked.status >= 500) return denied(503, "Service Unavailable");
      if (checked.headers.get("x-crab-download-authorized") !== "1") return denied(403, "Forbidden");
      if (checked.status === 416) {
        const range = checked.headers.get("content-range");
        if (!/^bytes \*\/(0|[1-9][0-9]*)$/.test(range ?? "")) return denied(503, "Service Unavailable");
        const response = denied(416, "Range Not Satisfiable");
        response.headers["accept-ranges"] = [{ key: "Accept-Ranges", value: "bytes" }];
        response.headers["content-range"] = [{ key: "Content-Range", value: range }];
        return response;
      }
      if (checked.status !== 200) return denied(403, "Forbidden");
      // The existing Rust parser normalizes the range in the authenticated
      // HEAD probe, so warm hits cannot substitute CloudFront's own rules.
      if (!checked.headers.get("etag") || !/^(0|[1-9][0-9]*)$/.test(checked.headers.get("content-length") ?? "")) return denied(503, "Service Unavailable");
      const range = checked.headers.get("x-crab-download-range");
      if (range !== "full" && !/^bytes=[0-9]+-[0-9]+$/.test(range ?? "")) return denied(503, "Service Unavailable");
      if (request.method === "GET" && range !== "full") request.headers.range = [{ key: "Range", value: range }];
      else {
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
