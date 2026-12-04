import { settingsCheckpointEvent, writeSettingsCheckpoint } from "./checkpoint";
import { useContext, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { RequestIdentity } from "@/lib/request-lifetime";
import { memberDraftPrefix, parseMemberDraft } from "./member-draft";
import {
  parseProtectionDraft,
  protectionDraftPrefix,
} from "./protection-draft";

import {
  parseTeamAccessDraft,
  teamAccessDraftPrefix,
} from "./team-access-draft";

const proposalKinds = [
  {
    title: "Saved membership proposals",
    filename: "crab-membership.json",
    prefix: memberDraftPrefix,
    parse: parseMemberDraft,
  },
  {
    title: "Saved branch protection proposals",
    filename: "crab-branch-protection.json",
    prefix: protectionDraftPrefix,
    parse: parseProtectionDraft,
  },
  {
    title: "Saved team access proposals",
    filename: "crab-team-access.json",
    prefix: teamAccessDraftPrefix,
    parse: parseTeamAccessDraft,
  },
];

function readProposals(account: string, kind: (typeof proposalKinds)[number]) {
  try {
    return Object.keys(sessionStorage)
      .filter((key) => key.startsWith(kind.prefix(account)))
      .flatMap((key) => {
        const raw = sessionStorage.getItem(key);
        if (raw === null) return [];
        try {
          const { repository } = kind.parse(key, raw, account);
          return [
            { key, raw, label: `${repository.owner}/${repository.name}` },
          ];
        } catch {
          return [{ key, raw, label: "Unreadable settings proposal" }];
        }
      });
  } catch {
    return [];
  }
}

export function SettingsRecovery() {
  const account = useContext(RequestIdentity);
  return account
    ? proposalKinds.map((kind) => (
        <ProposalRecovery key={kind.title} account={account} kind={kind} />
      ))
    : null;
}

function ProposalRecovery({
  account,
  kind,
}: {
  account: string;
  kind: (typeof proposalKinds)[number];
}) {
  const [proposals, setProposals] = useState(() =>
    readProposals(account, kind),
  );
  const [confirming, setConfirming] = useState<{ key: string; raw: string }>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    const refresh = () => setProposals(readProposals(account, kind));
    refresh();
    window.addEventListener(settingsCheckpointEvent, refresh);
    return () => window.removeEventListener(settingsCheckpointEvent, refresh);
  }, [account, kind]);
  if (proposals.length === 0) return null;
  return (
    <section
      aria-label={kind.title}
      className="notice mx-auto max-w-6xl space-y-2"
    >
      <h2>{kind.title}</h2>
      {error && <p role="alert">{error}</p>}
      {proposals.map(({ key, raw, label }) => (
        <div key={key} className="flex flex-wrap items-center gap-2">
          <span>{label}</span>
          <Button variant="outline" size="sm" asChild>
            <a
              download={kind.filename}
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
                    writeSettingsCheckpoint(key, confirming.raw, null);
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
