// PTY reads arrive in small bursts. Keep the synchronous disk operation off
// the per-chunk path, without building an unbounded queue behind a slow disk.
export function bufferTerminalLogs(append: (sessionId: string, data: string) => void) {
  const pending = new Map<string, string>();
  let timer: ReturnType<typeof setTimeout> | undefined;

  function flush() {
    clearTimeout(timer);
    timer = undefined;
    for (const [id, data] of pending) append(id, data);
    pending.clear();
  }

  function write(id: string, chunk: string) {
    const data = (pending.get(id) ?? "") + chunk;
    if (data.length >= 64 * 1024) {
      pending.delete(id);
      append(id, data);
      return;
    }
    pending.set(id, data);
    timer ??= setTimeout(flush, 32);
  }

  return { write, flush, discard: (id: string) => pending.delete(id) };
}
