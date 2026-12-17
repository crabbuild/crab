import { useCallback, useEffect, useRef, useState } from "react";
import { request } from "@/lib/api";
import { isStaleRequest, useRequestLifetime } from "@/lib/request-lifetime";

/** A list read a page at a time from `url`. `next` addresses the page after
 * the entries shown and `page` takes a reply's entries; both must keep their
 * identity across renders, or every render reads the list again. A refresh
 * reads back as many pages as were shown, so acting on an entry keeps the
 * list in place. */
export function usePagedList<Entry, Reply>(
  url: string,
  revision: number,
  next: (url: string, shown: Entry[]) => string,
  page: (reply: Reply) => { entries: Entry[]; more: boolean },
) {
  const [list, setList] = useState<{
    url: string;
    entries: Entry[];
    more: boolean;
    reply: Reply;
  }>();
  const [pending, setPending] = useState(true);
  const [error, setError] = useState<string>();
  const shown = useRef({ url, pages: 1 });
  const active = useRef<AbortController>(null);
  // A new account or session starts a new lifetime, which reads the list again.
  const capture = useRequestLifetime({ scope: url });

  const read = useCallback(
    async (from: Entry[], pages: number) => {
      active.current?.abort();
      const controller = new AbortController();
      active.current = controller;
      const operation = capture(() => !controller.signal.aborted);
      setPending(true);
      setError(undefined);
      try {
        let entries = from;
        let more = true;
        let reply: Reply | undefined;
        for (let count = 0; count < pages && more; count += 1) {
          const { data } = await request<Reply>(
            next(url, entries),
            controller.signal,
            undefined,
            undefined,
            undefined,
            operation.current,
          );
          operation.check();
          const read = page(data);
          entries = [...entries, ...read.entries];
          more = read.more;
          reply = data;
        }
        if (reply !== undefined) setList({ url, entries, more, reply });
      } catch (failure) {
        if (!isStaleRequest(failure) && operation.current())
          setError(
            failure instanceof Error
              ? failure.message
              : "Could not load the list",
          );
      } finally {
        if (active.current === controller) {
          active.current = null;
          setPending(false);
        }
      }
    },
    [capture, next, page, url],
  );

  useEffect(() => {
    if (shown.current.url !== url) shown.current = { url, pages: 1 };
    void read([], shown.current.pages);
    return () => active.current?.abort();
  }, [read, revision, url]);

  const current = list?.url === url ? list : undefined;
  return {
    entries: current?.entries ?? [],
    more: current?.more ?? false,
    /** The last page read, for counts the list's replies carry. */
    reply: current?.reply,
    pending,
    error,
    showMore() {
      if (!current || active.current) return;
      shown.current.pages += 1;
      void read(current.entries, 1);
    },
  };
}

export function ListError({ message }: { message: string }) {
  return (
    <p
      role="alert"
      className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
    >
      {message}
    </p>
  );
}
