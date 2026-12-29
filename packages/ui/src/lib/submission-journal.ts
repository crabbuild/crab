interface Submission {
  account: string;
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function submissionJournal<T extends Submission>(
  kind:
    | "table"
    | "project"
    | "team"
    | "fork"
    | "release"
    | "file"
    | "personal-token"
    | "s3-key",
  parse: (value: Record<string, unknown>, account: string) => T,
) {
  const key = (account: string) => `crab.${kind}s.submission.v1:${account}`;
  function read(account: string): T | null {
    let raw: string | null;
    try {
      raw = sessionStorage.getItem(key(account));
    } catch (cause) {
      throw new Error(
        "Browser session storage is unavailable. Allow storage for this site, then retry recovery.",
        { cause },
      );
    }
    if (raw === null) return null;
    let saved: unknown;
    try {
      saved = JSON.parse(raw);
    } catch (cause) {
      throw new Error(
        "The saved submission could not be decoded. Its recovery record has been retained.",
        { cause },
      );
    }
    if (!object(saved) || saved.format !== 1 || !object(saved.intent))
      throw new Error(
        `The saved ${kind} submission could not be read. Its recovery record has been retained.`,
      );
    return parse(saved.intent, account);
  }
  function save(intent: T) {
    // Checkpoint before HTTP effects, and never replace an unresolved writer.
    const previous = read(intent.account);
    if (previous && JSON.stringify(previous) !== JSON.stringify(intent))
      throw new Error(
        `Another saved ${kind} submission needs recovery before new changes can be sent.`,
      );
    try {
      sessionStorage.setItem(
        key(intent.account),
        JSON.stringify({ format: 1, intent }),
      );
    } catch (cause) {
      throw new Error(
        "The browser could not save the recovery record. Free site storage or allow storage, then retry. No new changes were sent.",
        { cause },
      );
    }
  }
  function remove(intent: T) {
    const saved = read(intent.account);
    if (!saved) return;
    if (
      JSON.stringify(saved) !== JSON.stringify(intent) ||
      sessionStorage.getItem(key(intent.account)) !==
        JSON.stringify({ format: 1, intent })
    )
      throw new Error(
        "The saved submission changed. Reload to recover it before making more changes.",
      );
    try {
      sessionStorage.removeItem(key(intent.account));
    } catch (cause) {
      throw new Error(
        "The result was received, but its recovery record could not be cleared. Retry this submission to confirm the saved result.",
        { cause },
      );
    }
  }
  function discardRaw(account: string, content: string) {
    // An unreadable checkpoint still belongs to its original writer. Explicit
    // discard may remove only the exported/displayed bytes, never a newer record.
    if (sessionStorage.getItem(key(account)) !== content)
      throw new Error(
        "The saved submission changed. Reload and export its latest record before discarding.",
      );
    sessionStorage.removeItem(key(account));
  }
  return {
    discardRaw,
    read,
    save,
    remove,
    raw: (account: string) => sessionStorage.getItem(key(account)),
  };
}
