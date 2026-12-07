import { useRef, useState } from "react";

export function proposalHref(record: unknown) {
  return `data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(record))}`;
}

// A mounted editor may only write or clear the exact record it last observed.
function writeSettingsCheckpoint(
  key: string,
  previous: string | null,
  value: string | null,
) {
  if (sessionStorage.getItem(key) !== previous)
    throw new Error(
      "The saved settings proposal changed. Reload before replacing it.",
    );
  if (value === null) sessionStorage.removeItem(key);
  else sessionStorage.setItem(key, value);
}

export function useSettingsCheckpoint<T>(
  account: string | null,
  key: string | null,
  parse: (key: string, raw: string, account: string) => T,
) {
  const [initial] = useState(() => {
    try {
      const raw = key ? sessionStorage.getItem(key) : null;
      const record =
        key && account && raw !== null ? parse(key, raw, account) : undefined;
      return { raw, record };
    } catch (cause) {
      return {
        raw: undefined,
        error:
          cause instanceof Error
            ? cause.message
            : "Could not read the saved proposal.",
      };
    }
  });
  const checkpoint = useRef(initial.raw);
  const [record, setRecord] = useState(initial.record);
  const [storageError, setStorageError] = useState(initial.error);

  function persist(next: T | undefined) {
    if (next !== undefined) setRecord(next);
    try {
      if (!key || !account || checkpoint.current === undefined)
        throw new Error(
          "Browser storage must be available before sending settings changes.",
        );
      const raw = next === undefined ? null : JSON.stringify(next);
      if (raw !== null) parse(key, raw, account);
      writeSettingsCheckpoint(key, checkpoint.current, raw);
      checkpoint.current = raw;
      if (next === undefined) setRecord(undefined);
      setStorageError(undefined);
      return true;
    } catch (cause) {
      setStorageError(
        cause instanceof Error ? cause.message : "Could not save the proposal.",
      );
      return false;
    }
  }
  return { checkpoint, record, setRecord, storageError, persist };
}
