import { request, RequestFailure } from "@/lib/api";

// Only repeat metadata GETs. Keep the original session and route guards on
// every attempt so a handoff cannot resume a read under a different account.
export async function readTableMetadata<T>(
  ...args: Parameters<typeof request<T>>
) {
  const [, signal] = args;
  for (let attempt = 0; ; attempt++) {
    try {
      return await request<T>(...args);
    } catch (error) {
      const transient =
        error instanceof RequestFailure
          ? [502, 503, 504].includes(error.status)
          : error instanceof TypeError;
      if (!transient || attempt === 3 || signal.aborted) throw error;
      await new Promise<void>((resolve) => {
        const timer = window.setTimeout(done, 500 * 2 ** attempt);
        function done() {
          window.clearTimeout(timer);
          signal.removeEventListener("abort", done);
          resolve();
        }
        signal.addEventListener("abort", done, { once: true });
      });
      signal.throwIfAborted();
    }
  }
}
