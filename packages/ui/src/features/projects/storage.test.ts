import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  checkpointDraft,
  clearDraft,
  draftKey,
  listDrafts,
  readDraft,
  type DraftScope,
} from "./draft-storage";
import {
  readProjectIntent,
  removeProjectIntent,
  saveProjectIntent,
  type ProjectIntent,
} from "./journal";

const account = "01900000-0000-7000-8000-000000000501";
const otherAccount = "01900000-0000-7000-8000-000000000502";
const organization = "01900000-0000-7000-8000-000000000010";
const project = "01900000-0000-7000-8000-000000000020";
const request = "01900000-0000-7000-8000-000000000030";
const scope: DraftScope = { target: { organization }, project: null };
const draft = {
  kind: "create" as const,
  name: "Unfinished project",
  template: "team-planning",
  sourceVersion: 7,
};
const intent: ProjectIntent = {
  account,
  target: { organization },
  body: {
    request_id: request,
    command: {
      kind: "copy",
      id: project,
      source: organization,
      version: 7,
      name: "Copy",
    },
  },
};

class MemoryStorage implements Storage {
  private entries = new Map<string, string>();
  get length() {
    return this.entries.size;
  }
  clear() {
    this.entries.clear();
  }
  getItem(key: string) {
    return this.entries.get(key) ?? null;
  }
  key(index: number) {
    return [...this.entries.keys()][index] ?? null;
  }
  removeItem(key: string) {
    this.entries.delete(key);
  }
  setItem(key: string, value: string) {
    this.entries.set(key, value);
  }
}

beforeEach(() => {
  vi.stubGlobal("sessionStorage", new MemoryStorage());
  vi.stubGlobal("window", new EventTarget());
});
afterEach(() => vi.unstubAllGlobals());

describe("account-owned project recovery", () => {
  it("restores the exact target, request and revision under the account UUID", () => {
    const checkpoint = checkpointDraft(account, scope, draft);
    const captured = { ...intent, draft: checkpoint };
    saveProjectIntent(captured);
    expect(readProjectIntent(account)).toEqual(captured);
  });

  it("keeps another account and local installation authority independent", () => {
    checkpointDraft(account, scope, draft);
    saveProjectIntent(intent);
    expect(
      [otherAccount, "local"].map((owner) => ({
        intent: readProjectIntent(owner),
        draft: readDraft(owner, scope, "create"),
        drafts: listDrafts(owner, scope),
      })),
    ).toEqual([
      { intent: null, draft: null, drafts: [] },
      { intent: null, draft: null, drafts: [] },
    ]);
  });

  it("does not clear a replacement draft when an older submission is acknowledged", () => {
    const checkpoint = checkpointDraft(account, scope, draft);
    const replacement = { ...draft, name: "Newer local edit" };
    checkpointDraft(account, scope, replacement);
    clearDraft(checkpoint);
    expect(readDraft(account, scope, "create")).toEqual(replacement);
  });

  it("removes only the captured account submission and leaves another account intact", () => {
    saveProjectIntent(intent);
    const other = { ...intent, account: otherAccount };
    saveProjectIntent(other);
    removeProjectIntent(intent);
    expect({
      original: readProjectIntent(account),
      other: readProjectIntent(otherAccount),
    }).toEqual({ original: null, other });
  });

  it("retains provider-key records without adopting their ownership", () => {
    const oldAccount = JSON.stringify(["https://identity.test", "alice"]);
    const oldIntentKey = `crab.projects.submission.v1:${oldAccount}`;
    const oldDraftKey = `crab.projects.draft.v1:${encodeURIComponent(oldAccount)}:organization:${organization}:new:create:new`;
    const oldIntent = JSON.stringify({
      format: 1,
      intent: { ...intent, account: oldAccount },
    });
    const oldDraft = JSON.stringify({
      format: 1,
      account: oldAccount,
      project: null,
      item: "new",
      data: draft,
    });
    sessionStorage.setItem(oldIntentKey, oldIntent);
    sessionStorage.setItem(oldDraftKey, oldDraft);
    expect({
      intent: readProjectIntent(account),
      draft: readDraft(account, scope, "create"),
      drafts: listDrafts(account, scope),
      retainedIntent: sessionStorage.getItem(oldIntentKey),
      retainedDraft: sessionStorage.getItem(oldDraftKey),
    }).toEqual({
      intent: null,
      draft: null,
      drafts: [],
      retainedIntent: oldIntent,
      retainedDraft: oldDraft,
    });
  });

  it("refuses an older record copied into the UUID namespace without deleting it", () => {
    const key = `crab.projects.submission.v2:${account}`;
    const raw = JSON.stringify({ format: 1, intent });
    sessionStorage.setItem(key, raw);
    expect(() => readProjectIntent(account)).toThrow(
      "recovery record has been retained",
    );
    expect(sessionStorage.getItem(key)).toBe(raw);
  });

  it("refuses a saved submission with another account's draft checkpoint", () => {
    const checkpoint = checkpointDraft(otherAccount, scope, draft);
    const key = `crab.projects.submission.v2:${account}`;
    sessionStorage.setItem(
      key,
      JSON.stringify({ format: 2, intent: { ...intent, draft: checkpoint } }),
    );
    expect(() => readProjectIntent(account)).toThrow(
      "does not match this account",
    );
    expect(readDraft(otherAccount, scope, "create")).toEqual(draft);
  });

  it("keeps different project targets separate even when their display names match", () => {
    checkpointDraft(account, scope, draft);
    const repositoryScope: DraftScope = {
      target: {
        repo: {
          id: organization,
          owner: "team",
          name: "project",
          archived: false,
        },
      },
      project: null,
    };
    expect({
      keyMatches:
        draftKey(account, repositoryScope, "create") ===
        draftKey(account, scope, "create"),
      draft: readDraft(account, repositoryScope, "create"),
    }).toEqual({ keyMatches: false, draft: null });
  });
});
