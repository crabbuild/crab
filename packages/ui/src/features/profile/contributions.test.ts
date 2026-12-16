import { describe, expect, it } from "vitest";
import {
  buildContributionCalendar,
  groupContributionActivity,
} from "./contributions";

describe("buildContributionCalendar", () => {
  it("builds a 53-week calendar grid with zero total when empty", () => {
    const now = Date.UTC(2026, 11, 15, 12, 0, 0);
    const calendar = buildContributionCalendar([], now);
    expect(calendar.weeks).toHaveLength(53);
    for (const week of calendar.weeks) {
      expect(week).toHaveLength(7);
    }
    expect(calendar.total).toBe(0);
    expect(calendar.months.length).toBeGreaterThanOrEqual(11);
  });

  it("aggregates events inside the rolling 365-day window and scales levels", () => {
    const now = Date.UTC(2026, 11, 15, 12, 0, 0);
    const day = Date.UTC(2026, 11, 14, 15, 0, 0);
    const earlier = Date.UTC(2026, 5, 1, 9, 0, 0);
    const outOfWindow = Date.UTC(2025, 10, 1, 9, 0, 0);

    const calendar = buildContributionCalendar(
      [
        { timestampMs: day },
        { timestampMs: day },
        { timestampMs: day },
        { timestampMs: day },
        { timestampMs: earlier },
        { timestampMs: outOfWindow },
      ],
      now,
    );

    expect(calendar.total).toBe(5);
    const allDays = calendar.weeks.flat();
    expect(allDays.find((d) => d.date === "2026-12-14")).toMatchObject({
      count: 4,
      level: 4,
      inWindow: true,
    });
    expect(allDays.find((d) => d.date === "2026-06-01")).toMatchObject({
      count: 1,
      level: 1,
      inWindow: true,
    });
  });
});

describe("groupContributionActivity", () => {
  it("groups pull requests, issues, and repositories by descending month", () => {
    const groups = groupContributionActivity(
      [
        {
          repository: { id: "r1", owner: "forhappy", name: "crab" },
          kind: "pull",
          number: 12,
          title: "Add handle lookup",
          state: "merged",
          draft: false,
          created_at: Date.UTC(2026, 11, 10),
          updated_at: Date.UTC(2026, 11, 11),
          sort_value: 1,
        },
        {
          repository: { id: "r1", owner: "forhappy", name: "crab" },
          kind: "issue",
          number: 8,
          title: "Profile UX",
          state: "open",
          draft: false,
          created_at: Date.UTC(2026, 10, 2),
          updated_at: Date.UTC(2026, 10, 3),
          sort_value: 2,
        },
      ],
      [
        {
          id: "r1",
          owner: "forhappy",
          name: "crab",
          description: "Serverless Git",
          archived: false,
          visibility: "public",
          created_at_ms: Date.UTC(2026, 11, 1),
        },
      ],
    );

    expect(groups).toHaveLength(2);
    expect(groups[0]).toMatchObject({
      key: "2026-12",
      label: "December 2026",
      pullRequests: {
        total: 1,
        repositories: [
          { owner: "forhappy", name: "crab", count: 1, merged: 1 },
        ],
      },
      repositories: [{ id: "r1", owner: "forhappy", name: "crab" }],
    });
    expect(groups[1]).toMatchObject({
      key: "2026-11",
      label: "November 2026",
      issues: {
        total: 1,
        repositories: [{ owner: "forhappy", name: "crab", count: 1, open: 1 }],
      },
    });
  });
});
