import { useContext, useState } from "react";
import { AlarmClock, AlarmClockOff, Pin } from "lucide-react";
import { Button } from "@/components/ui/button";
import { RequestIdentity } from "@/lib/request-lifetime";
import type { WorkItem } from "./results";

const queues = ["Active", "Pinned", "Snoozed"] as const;
type Queue = (typeof queues)[number];
type Mark = "pinned" | number;
type Marks = Record<string, Mark>;

function readMarks(key: string): Marks {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? "{}");
    return Object.fromEntries(
      Object.entries(value).filter(
        ([, mark]) => mark === "pinned" || typeof mark === "number",
      ),
    ) as Marks;
  } catch {
    return {};
  }
}

function itemKey(item: WorkItem) {
  return item.repository.id + "/" + item.number;
}

export function useReviewQueue(items: WorkItem[], oldest: boolean) {
  const identity = useContext(RequestIdentity);
  const key = JSON.stringify(["crab-review-queue", identity]);
  const [marks, setMarks] = useState(() => readMarks(key));
  const [queue, setQueue] = useState<Queue>("Active");
  const [temporary, setTemporary] = useState(false);
  function update(item: WorkItem, mark?: Mark) {
    const next = { ...marks };
    if (mark === undefined) delete next[itemKey(item)];
    else next[itemKey(item)] = mark;
    setMarks(next);
    try {
      localStorage.setItem(key, JSON.stringify(next));
      setTemporary(false);
    } catch {
      setTemporary(true);
    }
  }
  const pinned = (item: WorkItem) => marks[itemKey(item)] === "pinned";
  // A refreshed request comes back automatically as soon as the PR changes.
  const snoozed = (item: WorkItem) => marks[itemKey(item)] === item.updated_at;
  const groups = {
    Active: items.filter((item) => !snoozed(item)),
    Pinned: items.filter(pinned),
    Snoozed: items.filter(snoozed),
  };
  const visible = groups[queue].sort(
    (a, b) =>
      Number(pinned(b)) - Number(pinned(a)) ||
      (oldest ? a.updated_at - b.updated_at : b.updated_at - a.updated_at),
  );
  const controls = (
    <div className="flex flex-wrap items-center gap-2">
      <div
        className="flex flex-wrap gap-1"
        role="group"
        aria-label="Review queues"
      >
        {queues.map((name) => (
          <Button
            key={name}
            size="sm"
            aria-pressed={queue === name}
            variant={queue === name ? "secondary" : "ghost"}
            onClick={() => setQueue(name)}
          >
            {name} <span className="pull-tab-count">{groups[name].length}</span>
          </Button>
        ))}
      </div>
      <span className="text-xs text-muted-foreground" role="status">
        {temporary
          ? "Storage unavailable. Changes last until you leave this page."
          : "Saved in this browser. Snoozed requests return when the PR updates."}
      </span>
    </div>
  );
  function actions(item: WorkItem) {
    const later = snoozed(item);
    const first = pinned(item);
    const pin = first ? "Unpin" : "Pin";
    const snooze = later ? "Restore" : "Snooze until updated";
    return (
      <div className="flex gap-1">
        {!later && (
          <Button
            variant={first ? "secondary" : "ghost"}
            size="icon-sm"
            title={pin}
            aria-label={pin + " " + item.title}
            onClick={() => update(item, first ? undefined : "pinned")}
          >
            <Pin className={first ? "fill-current" : undefined} />
          </Button>
        )}
        <Button
          variant="ghost"
          size={later ? "sm" : "icon-sm"}
          title={snooze}
          aria-label={snooze + " " + item.title}
          onClick={() => update(item, later ? undefined : item.updated_at)}
        >
          {later ? (
            <>
              <AlarmClockOff />
              Restore
            </>
          ) : (
            <AlarmClock />
          )}
        </Button>
      </div>
    );
  }
  return { controls, actions, visible, queue };
}
