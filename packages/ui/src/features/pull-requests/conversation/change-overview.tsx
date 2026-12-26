import { useMemo, useState } from "react";
import { ArrowRight, Files } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import type { usePullComparison } from "@/features/repository/diff";
import { changePanelId } from "@/features/repository/diff/model";
import type { Change } from "@/lib/api";

const areas = [
  [
    "Automation",
    "bg-violet-500",
    /(^|\/)(\.github\/workflows|\.crab\/workflows|\.circleci)\/|(^|\/)(Jenkinsfile|\.gitlab-ci\.yml)$/i,
  ],
  [
    "Dependencies",
    "bg-cyan-500",
    /(^|\/)(package(-lock)?\.json|yarn\.lock|pnpm-lock\.yaml|Cargo\.(toml|lock)|requirements[^/]*\.txt|pyproject\.toml|go\.(mod|sum)|Gemfile(\.lock)?)$/i,
  ],
  [
    "Tests",
    "bg-emerald-500",
    /(^|\/)(__tests__|tests?|specs?|e2e)\/|[._-](tests?|spec|e2e)\.|(^|\/)test_/i,
  ],
  [
    "Documentation",
    "bg-amber-500",
    /(^|\/)(docs?|documentation)\/|\.(mdx?|rst|adoc)$/i,
  ],
  [
    "Configuration",
    "bg-pink-500",
    /\.(toml|ini|ya?ml|json|conf)$|(^|\/)(Dockerfile|CODEOWNERS)$/i,
  ],
  [
    "Source",
    "bg-blue-500",
    /\.(rs|[jt]sx?|py|go|java|rb|c|cpp|cs|h|hpp|swift|kt|php|scala|sql|sh|vue|svelte|css|scss|html)$/i,
  ],
  ["Other files", "bg-slate-400", /.*/],
] as const;

function ChangeBreakdown({
  changes,
  href,
}: {
  changes: Change[];
  href: string;
}) {
  const [selected, setSelected] = useState("All");
  const [limit, setLimit] = useState(8);
  const groups = useMemo(() => {
    const buckets = areas.map(([name, color]) => ({
      name,
      color,
      files: [] as Change[],
    }));
    for (const file of changes) {
      const index = areas.findIndex(([, , pattern]) => pattern.test(file.path));
      buckets[index].files.push(file);
    }
    return buckets.filter((group) => group.files.length);
  }, [changes]);
  const visible =
    groups.find((group) => group.name === selected)?.files ?? changes;
  if (!changes.length)
    return <p className="px-4 pb-3 text-muted-foreground">No files changed.</p>;
  const added = changes.filter((file) => !file.old).length;
  const removed = changes.filter((file) => !file.new).length;
  return (
    <div className="grid min-w-0 gap-3 border-t p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <Badge variant="success">{added} added</Badge>
          <Badge variant="info">
            {changes.length - added - removed} modified
          </Badge>
          <Badge variant="secondary">{removed} deleted</Badge>
        </div>
        <Button asChild variant="outline" size="sm">
          <Link href={href}>
            Review all files <ArrowRight aria-hidden="true" />
          </Link>
        </Button>
      </div>
      <div
        className="flex h-2 gap-0.5 overflow-hidden rounded-full"
        aria-hidden="true"
      >
        {groups.map(({ name, color, files }) => (
          <span key={name} className={color} style={{ flex: files.length }} />
        ))}
      </div>
      <div
        className="flex flex-wrap gap-1"
        role="group"
        aria-label="Filter files by path category"
      >
        {[{ name: "All", color: "", files: changes }, ...groups].map(
          ({ name, files, color }) => (
            <Button
              key={name}
              size="sm"
              variant={selected === name ? "secondary" : "ghost"}
              aria-pressed={selected === name}
              onClick={() => {
                setSelected(name);
                setLimit(8);
              }}
            >
              {color && (
                <span
                  className={`size-2 rounded-full ${color}`}
                  aria-hidden="true"
                />
              )}
              {name} {files.length}
            </Button>
          ),
        )}
      </div>
      <ul className="m-0 max-h-72 list-none divide-y overflow-auto rounded-md border p-0">
        {visible.slice(0, limit).map((file) => (
          <li key={file.path_hex}>
            <Link
              href={href + "#" + changePanelId(file.path_hex)}
              className="flex items-center justify-between gap-3 px-3 py-2 hover:bg-muted focus-visible:underline"
            >
              <code className="min-w-0 break-all">{file.path}</code>
              <span className="shrink-0 text-xs text-muted-foreground">
                {file.kind}
              </span>
            </Link>
          </li>
        ))}
      </ul>
      {visible.length > limit && (
        <Button
          variant="outline"
          size="sm"
          onClick={() => setLimit(limit + 32)}
        >
          Show more files ({visible.length - limit} remaining)
        </Button>
      )}
    </div>
  );
}

export function ChangeOverview({
  state,
  href,
  onOpenChange,
}: {
  state: ReturnType<typeof usePullComparison>;
  href: string;
  onOpenChange: (open: boolean) => void;
}) {
  const count = state.data?.changes.length;
  return (
    <Disclosure
      className="mb-5 min-w-0 rounded-lg border text-sm"
      summaryLabel="Change overview"
      summaryClassName="w-full px-3 py-3 hover:bg-muted/50"
      onOpenChange={onOpenChange}
      summary={
        <>
          <Files className="size-4" aria-hidden="true" />
          <strong>Change overview</strong>
          <span className="ml-auto text-xs text-muted-foreground">
            {count === undefined
              ? "Explore files"
              : count + (count === 1 ? " file" : " files")}
          </span>
        </>
      }
    >
      <Result state={state}>
        {(data) => (
          <ChangeBreakdown
            key={data.base + data.commit}
            href={href}
            changes={data.changes}
          />
        )}
      </Result>
    </Disclosure>
  );
}
