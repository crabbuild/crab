import { useContext, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { RequestIdentity } from "@/lib/request-lifetime";
import {
  parseProtectionDraft,
  protectionDraftEvent,
  protectionDraftPrefix,
  writeProtectionDraft,
} from "./protection-draft";

function readProposals(account: string | null) {
  if (!account) return [];
  try {
    return Object.keys(sessionStorage)
      .filter((key) => key.startsWith(protectionDraftPrefix(account)))
      .flatMap((key) => {
        const raw = sessionStorage.getItem(key);
        if (raw === null) return [];
        try {
          const { repository } = parseProtectionDraft(key, raw, account);
          return [
            { key, raw, label: `${repository.owner}/${repository.name}` },
          ];
        } catch {
          return [{ key, raw, label: "Unreadable branch protection proposal" }];
        }
      });
  } catch {
    return [];
  }
}

export function ProtectionRecovery() {
  const account = useContext(RequestIdentity);
  const [proposals, setProposals] = useState(() => readProposals(account));
  const [confirming, setConfirming] = useState<{ key: string; raw: string }>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    const refresh = () => setProposals(readProposals(account));
    refresh();
    window.addEventListener(protectionDraftEvent, refresh);
    return () => window.removeEventListener(protectionDraftEvent, refresh);
  }, [account]);
  if (!account || proposals.length === 0) return null;
  return (
    <section
      aria-label="Saved branch protection proposals"
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>Saved branch protection proposals</h2>
      {error && <p role="alert">{error}</p>}
      {proposals.map(({ key, raw, label }) => (
        <div key={key} className="flex flex-wrap items-center gap-2">
          <span>{label}</span>
          <Button variant="outline" size="sm" asChild>
            <a
              download="crab-branch-protection.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(raw)}`}
            >
              Export proposal
            </a>
          </Button>
          {confirming?.key === key ? (
            <>
              <Button
                size="sm"
                variant="outline"
                onClick={() => setConfirming(undefined)}
              >
                Keep proposal
              </Button>
              <Button
                size="sm"
                variant="destructive"
                onClick={() => {
                  try {
                    writeProtectionDraft(key, confirming.raw, null);
                    setConfirming(undefined);
                    setError(undefined);
                  } catch (cause) {
                    setError(
                      cause instanceof Error
                        ? cause.message
                        : "The proposal could not be removed.",
                    );
                  }
                }}
              >
                Remove local proposal
              </Button>
            </>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setConfirming({ key, raw })}
            >
              Discard proposal
            </Button>
          )}
        </div>
      ))}
    </section>
  );
}
