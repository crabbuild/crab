import { useContext, useEffect, useEffectEvent, useRef, useState } from "react";
import { AlarmClock, AlarmClockOff, Pin } from "lucide-react";
import { Button } from "@/components/ui/button";
import { endpoint, useRequest } from "@/lib/api";
import { RequestIdentity } from "@/lib/request-lifetime";
import type { WorkItem } from "./results";

const queues = ["Active", "Pinned", "Snoozed"] as const;
type Queue = (typeof queues)[number];
type Snooze = { updated: number; head: string | null };
type Mark = "pinned" | Snooze;
type Marks = Record<string, Mark>;

function readMarks(key: string): Marks {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? "{}");
    return Object.fromEntries(
      Object.entries(value).filter(
        ([, mark]) =>
          mark === "pinned" ||
          (mark &&
            typeof mark === "object" &&
            "updated" in mark &&
            typeof mark.updated === "number" &&
            "head" in mark &&
            (typeof mark.head === "string" || mark.head === null)),
      ),
    ) as Marks;
  } catch {
    return {};
  }
}

function itemKey(item: WorkItem) {
  return item.repository.id + "/" + item.number;
}

// PR metadata timestamps can stay unchanged across pushes. Only snoozed
// requests on the current page need a live head, never the entire inbox.
function SnoozeCheck({
  item,
  onResult,
}: {
  item: WorkItem;
  onResult: (head: string | null | undefined) => void;
}) {
  const { data, error } = useRequest<{ head_oid: string | null }>(
    endpoint(item.repository, `pulls/${item.number}/reviews`, { limit: "1" }),
    item.repository.id,
  );
  const report = useEffectEvent(onResult);
  useEffect(() => {
    if (data || error) report(data?.head_oid);
  }, [data, error]);
  return null;
}

export function useReviewQueue(
  items: WorkItem[],
  oldest: boolean,
  page?: WorkItem[],
) {
  const identity = useContext(RequestIdentity);
  const key = JSON.stringify(["crab-review-queue", identity]);
  const [marks, setMarks] = useState(() => readMarks(key));
  const [queue, setQueue] = useState<Queue>("Active");
  const [temporary, setTemporary] = useState(false);
  const [pending, setPending] = useState<WorkItem>();
  const [failure, setFailure] = useState<string>();
  const saved = useRef(marks);
  useEffect(() => {
    if (marks === saved.current) return;
    try {
      localStorage.setItem(key, JSON.stringify(marks));
      saved.current = marks;
      setTemporary(false);
    } catch {
      setTemporary(true);
    }
  }, [key, marks]);
  function update(item: WorkItem, mark?: Mark) {
    setMarks((previous) => {
      const next = { ...previous };
      if (mark === undefined) delete next[itemKey(item)];
      else next[itemKey(item)] = mark;
      return next;
    });
  }
  const pinned = (item: WorkItem) => marks[itemKey(item)] === "pinned";
  function snoozed(item: WorkItem) {
    const mark = marks[itemKey(item)];
    return typeof mark === "object" && mark.updated === item.updated_at;
  }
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
      {page?.map((item) => {
        const id = itemKey(item);
        const saving = pending === item;
        if (!saving && !snoozed(item)) return null;
        return (
          <SnoozeCheck
            key={id}
            item={item}
            onResult={(head) => {
              if (saving) setPending(undefined);
              if (head === undefined) {
                setFailure(
                  `Could not check ${item.repository.owner}/${item.repository.name}#${item.number}. The request is active.`,
                );
                if (!saving) update(item);
                return;
              }
              const mark = marks[id];
              if (saving) update(item, { updated: item.updated_at, head });
              else if (typeof mark === "object" && mark.head !== head)
                update(item);
            }}
          />
        );
      })}
      {failure && <span role="alert">{failure}</span>}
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
          : "Saved in this browser. Snoozed requests return on refresh after a push or PR update."}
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
            disabled={pending === item}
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
          disabled={!later && !!pending && page?.includes(pending)}
          onClick={() => {
            setFailure(undefined);
            if (later) update(item);
            else setPending(item);
          }}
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
