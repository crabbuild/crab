import { FitAddon, Terminal as GhosttyTerminal, init } from "@aurigax-ai/ghostty-web";
import { Button } from "@/components/ui/button";
/**
 * LogViewer — read-only Ghostty replay of saved ANSI session logs.
 *
 * Renders a saved terminal session log into a read-only Ghostty instance,
 * allowing users to browse past sessions and scroll through replayed content.
 */

import clsx from "clsx";
import { FileText, RefreshCcw, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useEffectiveTheme } from "../hooks/useEffectiveTheme";
import { getStoredSchemeId, resolveTheme } from "../lib/terminal-themes";

interface LogEntry {
  sessionId: string;
  path: string;
  sizeBytes: number;
  mtimeMs: number;
}

interface Props {
  onClose: () => void;
}

export function LogViewer({ onClose }: Props) {
  const [logs, setLogs] = useState<LogEntry[]>([]);
  const [selectedLog, setSelectedLog] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);
  const terminalRef = useRef<GhosttyTerminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const theme = useEffectiveTheme();

  // Load available logs on mount
  useEffect(() => {
    void loadLogs();
  }, []);

  async function loadLogs() {
    try {
      const entries = await (window.crab as any).termLogList();
      setLogs(entries ?? []);
    } catch {
      setLogs([]);
    }
  }

  // Clean up vt on unmount
  useEffect(() => {
    return () => {
      terminalRef.current?.dispose();
      terminalRef.current = null;
      fitRef.current = null;
    };
  }, []);

  const loadLog = useCallback(async (sessionId: string) => {
    setSelectedLog(sessionId);
    setLoading(true);

    try {
      const result = await (window.crab as any).termLogRead(sessionId);
      if (!result || !result.content) {
        setLoading(false);
        return;
      }

      // Dispose previous instance
      if (terminalRef.current) {
        terminalRef.current.dispose();
        terminalRef.current = null;
        fitRef.current = null;
      }

      // Wait for container to be available
      await new Promise((r) => setTimeout(r, 50));

      if (!containerRef.current) {
        setLoading(false);
        return;
      }

      await init();
      if (!containerRef.current) return;
      const vt = new GhosttyTerminal({
        cursorBlink: false,
        fontSize: 13,
        fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, monospace",
        scrollback: 100000,
        disableStdin: true,
        theme: resolveTheme(getStoredSchemeId(), theme),
      });

      const fit = new FitAddon();
      vt.loadAddon(fit);

      // Clear container and mount
      containerRef.current.innerHTML = "";
      vt.open(containerRef.current);

      // Write the log content
      vt.write(result.content);

      // Fit to container
      requestAnimationFrame(() => {
        fit.fit();
      });

      terminalRef.current = vt;
      fitRef.current = fit;
    } catch {
      // Failed to load log
    } finally {
      setLoading(false);
    }
  }, [theme]);

  useEffect(() => {
    if (terminalRef.current) terminalRef.current.options.theme = resolveTheme(getStoredSchemeId(), theme);
  }, [theme]);

  // Resize handler
  useEffect(() => {
    const observer = new ResizeObserver(() => {
      if (fitRef.current && terminalRef.current) {
        fitRef.current.fit();
      }
    });
    if (containerRef.current) {
      observer.observe(containerRef.current);
    }
    return () => observer.disconnect();
  }, [selectedLog]);

  function formatDate(mtimeMs: number): string {
    const d = new Date(mtimeMs);
    return d.toLocaleDateString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function formatSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  return (
    <div className="flex flex-col h-full bg-background text-foreground">
      {/* Header */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-secondary">
        <div className="flex items-center gap-2 text-sm font-medium">
          <FileText size={14} className="text-muted-foreground" />
          Session Logs
        </div>
        <div className="flex items-center gap-1">
          <Button
            variant="ghost"
            size="compact"
            onClick={() => void loadLogs()}
            className="p-1 rounded hover:bg-secondary text-muted-foreground hover:text-foreground"
            title="Refresh"
          >
            <RefreshCcw size={14} />
          </Button>
          <Button
            variant="ghost"
            size="compact"
            onClick={onClose}
            className="p-1 rounded hover:bg-secondary text-muted-foreground hover:text-foreground"
            title="Close"
          >
            <X size={14} />
          </Button>
        </div>
      </div>

      <div className="flex flex-1 min-h-0">
        {/* Sidebar: log list */}
        <div className="w-56 border-r border-secondary overflow-y-auto flex-shrink-0">
          {logs.length === 0 ? (
            <div className="p-3 text-xs text-muted-foreground">
              No session logs found.
            </div>
          ) : (
            logs.map((log) => (
              <Button
                variant="ghost"
                size="compact"
                key={log.sessionId}
                onClick={() => void loadLog(log.sessionId)}
                className={clsx(
                  "w-full text-left px-3 py-2 text-xs border-b border-card hover:bg-card transition-colors",
                  selectedLog === log.sessionId && "bg-card border-l-2 border-l-primary",
                )}
              >
                <div className="font-mono text-foreground truncate">
                  {log.sessionId}
                </div>
                <div className="flex justify-between mt-0.5 text-muted-foreground">
                  <span>{formatDate(log.mtimeMs)}</span>
                  <span>{formatSize(log.sizeBytes)}</span>
                </div>
              </Button>
            ))
          )}
        </div>

        {/* Main: vt replay area */}
        <div className="flex-1 min-w-0 relative">
          {!selectedLog && (
            <div className="absolute inset-0 flex items-center justify-center text-sm text-muted-foreground">
              Select a session log to view
            </div>
          )}
          {loading && (
            <div className="absolute inset-0 flex items-center justify-center text-sm text-muted-foreground z-10">
              Loading...
            </div>
          )}
          <div
            ref={containerRef}
            className={clsx("h-full w-full", !selectedLog && "hidden")}
          />
        </div>
      </div>
    </div>
  );
}
