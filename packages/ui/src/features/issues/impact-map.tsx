import { useId, useLayoutEffect, useRef, useState } from "react";
import { ArrowRight, Route } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { cn } from "@/lib/utils";
import { workHref, type Work } from "@/features/projects/model";
import { analyzeImpact, type Impact } from "./impact";

export function DependencyImpact({
  repo,
  issue,
  visit,
}: {
  repo: Repository;
  issue: number;
  visit: (work: Work) => void;
}) {
  const [active, setActive] = useState(false);
  const snapshot = useRequest<Impact>(
    active ? endpoint(repo, "issues/" + issue + "/dependency-impact") : null,
    repo.id,
  );
  return (
    <section aria-label="Dependency impact" className="min-w-0 border-t pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Button
          variant="outline"
          size="sm"
          aria-expanded={active}
          onClick={() => setActive(!active)}
        >
          <Route />
          {active ? "Hide impact" : "Analyze impact"}
        </Button>
        {active && (
          <Button
            variant="ghost"
            size="xs"
            disabled={snapshot.loading}
            onClick={snapshot.retry}
          >
            Refresh analysis
          </Button>
        )}
      </div>
      {active && (
        <Result state={snapshot} timingLabel="Dependency impact">
          {(data) => (
            <ImpactGraph data={data} root={issue} repo={repo} visit={visit} />
          )}
        </Result>
      )}
    </section>
  );
}

function ImpactGraph({
  data,
  root,
  repo,
  visit,
}: {
  data: Impact;
  root: number;
  repo: Repository;
  visit: (work: Work) => void;
}) {
  const graph = analyzeImpact(root, data.edges);
  const nodes = new Map(data.nodes.map((work) => [work.subject.number, work]));
  const [focus, setFocus] = useState(root);
  const selected = nodes.get(focus) ?? nodes.get(root)!;
  const id = selected.subject.number;
  const viewport = useRef<HTMLDivElement>(null);
  const marker = useId();
  const levels = [...graph.levels.values()];
  const min = Math.min(...levels);
  const columns = new Map<number, number[]>();
  for (const [number, level] of graph.levels) {
    if (!columns.has(level)) columns.set(level, []);
    columns.get(level)!.push(number);
  }
  const width = (Math.max(...levels) - min + 1) * 198;
  const height =
    Math.max(...Array.from(columns.values(), (col) => col.length)) * 90;
  const positions = new Map<number, { x: number; y: number }>();
  for (const [level, column] of columns) {
    column.forEach((number, index) =>
      positions.set(number, {
        x: 22 + (level - min) * 198,
        y: (height - column.length * 90) / 2 + index * 90 + 10,
      }),
    );
  }
  const point = positions.get(id)!;
  useLayoutEffect(() => {
    const view = viewport.current;
    if (view) {
      view.scrollLeft = point.x + 77 - view.clientWidth / 2;
      view.scrollTop = point.y + 35 - view.clientHeight / 2;
    }
  }, [point.x, point.y]);
  if (selected.state !== "open")
    return (
      <p className="mt-3 text-sm">
        Closed issues have no active blocking paths.
      </p>
    );
  if (!data.edges.length)
    return <p className="mt-3 text-sm">No open dependencies for #{root}.</p>;
  function chips(ids: number[], arrows = false) {
    return ids.map((number, index) => (
      <span key={number} className="inline-flex items-center gap-1">
        {arrows && index > 0 && <ArrowRight aria-hidden className="size-3" />}
        <Button
          size="xs"
          variant={number === id ? "secondary" : "outline"}
          title={nodes.get(number)?.title}
          onClick={() => setFocus(number)}
        >
          #{number}
        </Button>
      </span>
    ));
  }
  return (
    <div className="mt-3 grid min-w-0 gap-3 text-sm">
      {data.partial && (
        <p role="status" className="rounded-md border p-2">
          Partial graph. Counts and the longest chain cover loaded paths only.
          Refocus on a boundary issue to continue.
        </p>
      )}
      <div className="flex flex-wrap gap-x-5 gap-y-1">
        <span>
          <strong>{graph.upstream}</strong> upstream
        </span>
        <span>
          <strong>{graph.downstream}</strong> downstream
        </span>
        <span>
          <strong>{data.ready.length}</strong> ready after closing #{root}
        </span>
      </div>
      {data.ready.length > 0 && (
        <div className="flex flex-wrap items-center gap-1">
          Immediately unblocked {chips(data.ready)}
        </div>
      )}
      <div className="flex flex-wrap items-center gap-1">
        <strong className="mr-1">
          Longest open chain · {graph.chain.length} issues
        </strong>
        {chips(graph.chain, true)}
      </div>
      <p className="text-xs text-muted-foreground">
        Arrows point from blocker to dependent. The highlighted chain counts
        issues, without estimating duration.
      </p>
      <div
        ref={viewport}
        role="region"
        aria-label="Open dependency graph"
        className="max-h-80 min-w-0 overflow-auto rounded-lg border bg-muted/30"
      >
        <div className="relative" style={{ width, height }}>
          <svg
            width={width}
            height={height}
            aria-hidden="true"
            className="absolute inset-0"
          >
            <defs>
              <marker
                id={marker}
                markerWidth="6"
                markerHeight="6"
                refX="5"
                refY="3"
                orient="auto"
              >
                <path d="M0 0 L6 3 L0 6Z" fill="currentColor" />
              </marker>
            </defs>
            {data.edges.map(({ blocker, blocked }) => {
              const a = positions.get(blocker)!,
                b = positions.get(blocked)!;
              const critical =
                graph.chain.includes(blocker) &&
                graph.chain[graph.chain.indexOf(blocker) + 1] === blocked;
              const direct = blocker === id || blocked === id;
              return (
                <path
                  key={blocker + "-" + blocked}
                  d={`M ${a.x + 154} ${a.y + 35} C ${a.x + 180} ${a.y + 35}, ${b.x - 26} ${b.y + 35}, ${b.x - 2} ${b.y + 35}`}
                  fill="none"
                  strokeWidth={critical ? 2.5 : 1.5}
                  stroke="currentColor"
                  markerEnd={"url(#" + marker + ")"}
                  className={
                    critical
                      ? "text-info-foreground"
                      : direct
                        ? "text-foreground"
                        : "text-muted-foreground/50"
                  }
                />
              );
            })}
          </svg>
          {Array.from(positions, ([number, { x, y }]) => {
            const work = nodes.get(number)!;
            return (
              <button
                type="button"
                key={number}
                style={{ left: x, top: y, width: 154, height: 70 }}
                aria-pressed={number === id}
                title={work.title}
                onClick={() => setFocus(number)}
                className={cn(
                  "absolute cursor-pointer rounded-lg border bg-background px-2 text-left text-xs shadow-xs hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring",
                  graph.chain.includes(number) && "border-info",
                  number === id && "ring-2 ring-primary",
                )}
              >
                <strong>
                  #{number}
                  {number === root
                    ? " · Current"
                    : data.ready.includes(number)
                      ? " · Ready next"
                      : ""}
                </strong>
                <span className="line-clamp-2 [overflow-wrap:anywhere]">
                  {work.title}
                </span>
              </button>
            );
          })}
        </div>
      </div>
      <div aria-live="polite" className="grid gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Link
            href={workHref(repo, selected.subject)}
            className="font-semibold break-words hover:underline"
          >
            #{id} {selected.title}
          </Link>
          {id !== root && (
            <Button size="xs" variant="outline" onClick={() => visit(selected)}>
              Refocus map on #{id}
            </Button>
          )}
        </div>
        {graph.before.has(id) && (
          <div className="flex flex-wrap items-center gap-1">
            Blocked by in this graph {chips(graph.before.get(id)!)}
          </div>
        )}
        {graph.after.has(id) && (
          <div className="flex flex-wrap items-center gap-1">
            Blocks in this graph {chips(graph.after.get(id)!)}
          </div>
        )}
      </div>
    </div>
  );
}
