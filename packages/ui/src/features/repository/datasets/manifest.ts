import { request, RequestFailure } from "@/lib/api";
import type { DatasetManifest } from "./model";
export async function loadManifest(
  ...args: Parameters<typeof request<DatasetManifest>>
) {
  const start = performance.now();
  try {
    const { data, timing } = await request<DatasetManifest>(...args);
    const revision = new URLSearchParams(args[0].split("?")[1]).get("rev");
    if (data.commit !== revision)
      throw new Error(
        "The split list changed revisions. Try loading it again.",
      );
    return { data, timing };
  } catch (error) {
    if (error instanceof RequestFailure && error.status === 404)
      return {
        data: null,
        timing: {
          url: args[0],
          roundtrip: performance.now() - start,
          server: null,
        },
      };
    throw error;
  }
}
