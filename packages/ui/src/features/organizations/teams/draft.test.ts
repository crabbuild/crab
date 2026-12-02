import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { clearTeamDraft, listTeamDrafts, teamDraftPrefix } from "./draft";

const account = JSON.stringify(["https://identity.example", "alice"]);
const organization = "01900000-0000-7000-8000-000000000010";
const team = "01900000-0000-7000-8000-000000000011";
const key = `${teamDraftPrefix(account)}${organization}:${team}`;
let records: Map<string, string>;
beforeEach(() => {
  records = new Map();
  vi.stubGlobal("window", { dispatchEvent: vi.fn() });
  vi.stubGlobal("sessionStorage", {
    get length() {
      return records.size;
    },
    key: (index: number) => [...records.keys()][index] ?? null,
    getItem: (name: string) => records.get(name) ?? null,
    setItem: (name: string, value: string) => records.set(name, value),
    removeItem: (name: string) => records.delete(name),
  });
});
afterEach(() => vi.unstubAllGlobals());

it("discovers identity drafts after access loss and clears only their confirmed original bytes", () => {
  const native = JSON.stringify({
    format: 1,
    account,
    organization,
    team,
    data: {
      draft: {
        name: "Unsent name",
        description: "",
        visibility: "closed",
        version: 3,
      },
      parent: null,
    },
  });
  const content = JSON.stringify({
    format: 1,
    account,
    organization,
    team,
    data: { group: team, enrollment: "enroll_members", version: 3 },
  });
  records.set(key, native);
  records.set(`${key}:identity-group`, content);
  expect(listTeamDrafts(account).map((draft) => draft.location?.data)).toEqual([
    {
      draft: {
        name: "Unsent name",
        description: "",
        visibility: "closed",
        version: 3,
      },
      parent: null,
    },
    { group: team, enrollment: "enroll_members", version: 3 },
  ]);
  expect(clearTeamDraft({ key: `${key}:identity-group`, content })).toBe(true);
  expect(records.get(key)).toBe(native);
  records.set(`${key}:identity-group`, "newer local draft");
  expect(clearTeamDraft({ key: `${key}:identity-group`, content })).toBe(false);
});

it("exports unreadable identity drafts without granting them a route or modifying them", () => {
  const content = JSON.stringify({
    format: 1,
    account,
    organization,
    team,
    data: { group: team, enrollment: "unknown", version: 3 },
  });
  records.set(`${key}:identity-group`, content);
  expect(listTeamDrafts(account)).toEqual([
    { key: `${key}:identity-group`, content, location: undefined },
  ]);
  expect(listTeamDrafts("another account")).toEqual([]);
  expect(records.get(`${key}:identity-group`)).toBe(content);
});
