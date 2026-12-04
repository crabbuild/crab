import { startTransition, useEffect, useLayoutEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { useMutation } from "@/components/discussion/mutations";
import {
  ForkCommandsProvider,
  useForkCommands,
} from "@/features/repository/fork-commands";
import type { Repository } from "@/lib/api";
import { RequestIdentity } from "@/lib/request-lifetime";

export function mount(
  kind: "mutation" | "fork",
  scope: "route" | "account",
  status: 200 | 401,
) {
  const state = {
    ready: false,
    sent: false,
    finished: false,
    passiveDisposed: false,
    releasedBeforePassive: false,
    expired: 0,
    callbacks: 0,
  };
  const repo: Repository = {
    id: "00000000-0000-4000-8000-000000000010",
    owner: "transition",
    name: "fork",
    description: "",
    access: "write",
    can_admin: false,
    archive_version: 0,
    archived: false,
    protection_version: 0,
    protected_branches: [],
  };
  const body = {
    branch: "refs/heads/main",
    fork_oid: null,
    upstream_repository_id: "00000000-0000-4000-8000-000000000012",
    upstream_oid: "a".repeat(40),
  } as const;
  const original = window.fetch;
  let release: (response: Response) => void = () => {
    throw new Error("Send the old request before switching owners");
  };
  window.fetch = (input, init) => {
    const url =
      typeof input === "string"
        ? input
        : input instanceof URL
          ? input.href
          : input.url;
    if (
      url === "/__lifecycle-write" ||
      (url.startsWith("/api/repos/transition/fork/fork-sync") &&
        init?.method === "POST")
    ) {
      state.sent = true;
      return new Promise<Response>((resolve) => {
        release = resolve;
      });
    }
    return original.call(window, input, init);
  };
  const expired = () => {
    state.expired += 1;
  };
  window.addEventListener("crab-session-expired", expired);
  function OldOwner() {
    const mutation = useMutation("csrf", null);
    const commands = useForkCommands();
    useEffect(() => {
      state.ready = true;
      return () => {
        state.passiveDisposed = true;
      };
    }, []);
    return (
      <button
        onClick={() =>
          void (async () => {
            const result =
              kind === "mutation"
                ? await mutation.run("/__lifecycle-write", "POST", {})
                : await commands.submit(repo, body);
            if (result) state.callbacks += 1;
            state.finished = true;
          })()
        }
      >
        Send old request
      </button>
    );
  }
  function NewOwner() {
    useLayoutEffect(() => {
      // Transition commits defer passive disposal. Resolve in the new owner's
      // layout microtask to exercise the actual gap before that disposal runs.
      queueMicrotask(() => {
        state.releasedBeforePassive = !state.passiveDisposed;
        const value =
          status === 200
            ? { branch: body.branch, commit: body.upstream_oid }
            : { error: { message: "Old owner expired" } };
        release(
          Object.assign(new Response(JSON.stringify(value), { status }), {
            json: () => Promise.resolve(value),
          }),
        );
      });
    }, []);
    return <p>New owner committed</p>;
  }
  function Harness() {
    const [owner, setOwner] = useState(0);
    const account = `transition-owner-${scope === "account" ? owner : 0}`;
    return (
      <RequestIdentity value={account}>
        <ForkCommandsProvider key={account} account={account} csrf="csrf">
          <button onClick={() => startTransition(() => setOwner(1))}>
            Switch owner
          </button>
          {owner === 0 ? <OldOwner /> : <NewOwner />}
        </ForkCommandsProvider>
      </RequestIdentity>
    );
  }
  const element = document.createElement("section");
  element.setAttribute("aria-label", "Transition lifecycle harness");
  document.body.append(element);
  const root = createRoot(element);
  root.render(<Harness />);
  return {
    read: () => ({ ...state }),
    dispose: () => {
      root.unmount();
      element.remove();
      window.fetch = original;
      window.removeEventListener("crab-session-expired", expired);
    },
  };
}
