import { useEffect, useRef, useState } from "react";
import { PlayIcon, RefreshCwIcon } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { evaluate, measureQuality, type Profile } from "./table-quality-query";
import type { TableSource } from "./table-rows";

type Props = {
  source: TableSource;
  id: string;
  column: string;
  unique: boolean;
  minRows: number;
  maxNullPercent: number;
  valid: boolean;
  refresh: () => void;
};

export function RuleTest(props: Props) {
  const { source, id, column, unique, valid } = props;
  const active = useRef<AbortController | null>(null);
  const [running, setRunning] = useState(false);
  const [stats, setStats] = useState<Profile>();
  const [error, setError] = useState<string>();
  function cancel() {
    active.current?.abort();
    active.current = null;
    setRunning(false);
  }
  const capture = useRequestLifetime({
    route: true,
    reset: () => {
      cancel();
      setStats(undefined);
      setError(undefined);
    },
  });
  useEffect(() => () => active.current?.abort(), []);
  async function test() {
    if (active.current) return;
    const task = new AbortController();
    active.current = task;
    const lifetime = capture(() => !task.signal.aborted);
    setRunning(true);
    setStats(undefined);
    setError(undefined);
    try {
      const result = await measureQuality(
        source,
        column,
        unique,
        task.signal,
        lifetime,
        id,
      );
      if (lifetime.current()) setStats(result);
    } catch (e) {
      if (lifetime.current())
        setError(e instanceof Error ? e.message : "Unable to test this rule.");
    } finally {
      if (lifetime.current()) {
        setRunning(false);
        active.current = null;
      }
    }
  }
  return (
    <section
      aria-label="Rule preview"
      className="rounded-lg border bg-muted/30 p-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1 text-xs">
          <span className="font-medium">
            Preview ·{" "}
            <code title={source.commit}>{source.commit.slice(0, 8)}</code>
          </span>
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            aria-label="Refresh branch"
            title="Refresh branch"
            onClick={props.refresh}
          >
            <RefreshCwIcon />
          </Button>
        </div>
        {running ? (
          <Button type="button" variant="outline" size="sm" onClick={cancel}>
            Cancel test
          </Button>
        ) : (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={!valid}
            onClick={() => void test()}
          >
            <PlayIcon />
            {stats ? "Run again" : "Test rule"}
          </Button>
        )}
      </div>
      {!stats && !running && (
        <p className="pt-1 text-xs text-muted-foreground">
          One full scan. No schedule changes.
        </p>
      )}
      <div role="status" className="text-xs tabular-nums wrap-anywhere">
        {running && (
          <p className="mt-2 flex items-center gap-2">
            <Spinner />
            Checking {column}…
          </p>
        )}
        {stats && valid && (
          <div className="mt-3 space-y-2 border-t pt-2">
            {evaluate(props, stats).map(({ name, value, pass }) => (
              <div className="flex items-center gap-2" key={name}>
                <span className="mr-auto">{name}</span>
                <strong className="font-medium">{value}</strong>
                <Badge variant={pass ? "success" : "warning"}>
                  {pass ? "Pass" : "Fail"}
                </Badge>
              </div>
            ))}
          </div>
        )}
      </div>
      {error && (
        <p role="alert" className="mt-2 wrap-anywhere text-destructive">
          {error}
        </p>
      )}
    </section>
  );
}
