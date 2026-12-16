import type { WorkItem } from "@/features/personal-work/results";
import type { Repository } from "@/lib/api";

export interface ContributionEvent {
  timestampMs: number;
}

export interface ContributionDay {
  date: string;
  count: number;
  level: 0 | 1 | 2 | 3 | 4;
  inWindow: boolean;
}

export interface ContributionMonthLabel {
  weekIndex: number;
  label: string;
}

export interface ContributionCalendar {
  weeks: ContributionDay[][];
  months: ContributionMonthLabel[];
  total: number;
}

export interface ActivityRepoCount {
  owner: string;
  name: string;
  count: number;
  merged?: number;
  open?: number;
  closed?: number;
}

export interface ActivityMonthGroup {
  key: string;
  label: string;
  pullRequests: { total: number; repositories: ActivityRepoCount[] };
  issues: { total: number; repositories: ActivityRepoCount[] };
  repositories: Pick<Repository, "id" | "owner" | "name">[];
}

export type PersonalRepoSummary = Pick<
  Repository,
  | "id"
  | "owner"
  | "name"
  | "description"
  | "archived"
  | "visibility"
  | "topics"
  | "license"
> & {
  fork?: boolean;
  created_at_ms?: number;
  metadata_updated_at_ms?: number;
};

const DAY_MS = 86_400_000;
const MONTH_NAMES = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];
const FULL_MONTH_NAMES = [
  "January",
  "February",
  "March",
  "April",
  "May",
  "June",
  "July",
  "August",
  "September",
  "October",
  "November",
  "December",
];

function utcDateKey(ms: number): string {
  return new Date(ms).toISOString().slice(0, 10);
}

function levelForCount(count: number, maxCount: number): 0 | 1 | 2 | 3 | 4 {
  if (count <= 0) return 0;
  if (maxCount <= 1) return 4;
  const ratio = count / maxCount;
  if (ratio <= 0.25) return 1;
  if (ratio <= 0.5) return 2;
  if (ratio <= 0.75) return 3;
  return 4;
}

export function buildContributionCalendar(
  events: readonly ContributionEvent[],
  nowMs = Date.now(),
): ContributionCalendar {
  const endDate = new Date(nowMs);
  const endUtcDay = Date.UTC(
    endDate.getUTCFullYear(),
    endDate.getUTCMonth(),
    endDate.getUTCDate(),
  );
  // Start 52 weeks before the Sunday of the current week (53 columns total).
  const endWeekday = new Date(endUtcDay).getUTCDay();
  const currentWeekSunday = endUtcDay - endWeekday * DAY_MS;
  const startUtcDay = currentWeekSunday - 52 * 7 * DAY_MS;
  const windowStart = endUtcDay - 364 * DAY_MS;

  const counts = new Map<string, number>();
  for (const event of events) {
    if (!Number.isFinite(event.timestampMs) || event.timestampMs <= 0) continue;
    const key = utcDateKey(event.timestampMs);
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }

  const weeks: ContributionDay[][] = [];
  const months: ContributionMonthLabel[] = [];
  let lastMonth = -1;
  let total = 0;
  let maxCount = 0;

  for (let week = 0; week < 53; week++) {
    const column: ContributionDay[] = [];
    for (let day = 0; day < 7; day++) {
      const cellMs = startUtcDay + (week * 7 + day) * DAY_MS;
      const inWindow = cellMs >= windowStart && cellMs <= endUtcDay;
      const key = utcDateKey(cellMs);
      const count = inWindow ? (counts.get(key) ?? 0) : 0;
      if (inWindow) {
        total += count;
        if (count > maxCount) maxCount = count;
      }
      column.push({ date: key, count, level: 0, inWindow });
    }
    const firstInWindow = column.find((d) => d.inWindow) ?? column[0];
    const month = new Date(`${firstInWindow.date}T00:00:00Z`).getUTCMonth();
    if (month !== lastMonth) {
      // Avoid overlapping adjacent month headers when a month starts on the last week.
      if (
        months.length === 0 ||
        week - months[months.length - 1].weekIndex >= 2
      ) {
        months.push({ weekIndex: week, label: MONTH_NAMES[month] });
      }
      lastMonth = month;
    }
    weeks.push(column);
  }

  for (const column of weeks) {
    for (const day of column) {
      day.level = day.inWindow ? levelForCount(day.count, maxCount) : 0;
    }
  }

  return { weeks, months, total };
}

function monthKeyFromMs(ms: number): { key: string; label: string } {
  const date = new Date(ms);
  const year = date.getUTCFullYear();
  const month = date.getUTCMonth();
  return {
    key: `${year}-${String(month + 1).padStart(2, "0")}`,
    label: `${FULL_MONTH_NAMES[month]} ${year}`,
  };
}

export function groupContributionActivity(
  items: readonly WorkItem[],
  repositories: readonly PersonalRepoSummary[],
): ActivityMonthGroup[] {
  const groups = new Map<
    string,
    {
      label: string;
      pulls: Map<string, ActivityRepoCount>;
      pullTotal: number;
      issues: Map<string, ActivityRepoCount>;
      issueTotal: number;
      repos: Map<string, Pick<Repository, "id" | "owner" | "name">>;
    }
  >();

  function ensureGroup(ms: number) {
    const { key, label } = monthKeyFromMs(ms);
    let entry = groups.get(key);
    if (!entry) {
      entry = {
        label,
        pulls: new Map(),
        pullTotal: 0,
        issues: new Map(),
        issueTotal: 0,
        repos: new Map(),
      };
      groups.set(key, entry);
    }
    return entry;
  }

  for (const item of items) {
    if (!Number.isFinite(item.created_at) || item.created_at <= 0) continue;
    const group = ensureGroup(item.created_at);
    const repoKey = `${item.repository.owner}/${item.repository.name}`;
    const targetMap = item.kind === "pull" ? group.pulls : group.issues;
    if (item.kind === "pull") group.pullTotal += 1;
    else group.issueTotal += 1;
    const current = targetMap.get(repoKey) ?? {
      owner: item.repository.owner,
      name: item.repository.name,
      count: 0,
      merged: 0,
      open: 0,
      closed: 0,
    };
    current.count += 1;
    if (item.state === "merged") current.merged = (current.merged ?? 0) + 1;
    else if (item.state === "open") current.open = (current.open ?? 0) + 1;
    else current.closed = (current.closed ?? 0) + 1;
    targetMap.set(repoKey, current);
  }

  for (const repo of repositories) {
    const timestamp = repo.created_at_ms ?? repo.metadata_updated_at_ms;
    if (!timestamp || !Number.isFinite(timestamp) || timestamp <= 0) continue;
    const group = ensureGroup(timestamp);
    group.repos.set(repo.id, {
      id: repo.id,
      owner: repo.owner,
      name: repo.name,
    });
  }

  return Array.from(groups.entries())
    .sort(([a], [b]) => b.localeCompare(a))
    .map(([key, group]) => ({
      key,
      label: group.label,
      pullRequests: {
        total: group.pullTotal,
        repositories: Array.from(group.pulls.values()).sort(
          (a, b) => b.count - a.count,
        ),
      },
      issues: {
        total: group.issueTotal,
        repositories: Array.from(group.issues.values()).sort(
          (a, b) => b.count - a.count,
        ),
      },
      repositories: Array.from(group.repos.values()),
    }));
}
