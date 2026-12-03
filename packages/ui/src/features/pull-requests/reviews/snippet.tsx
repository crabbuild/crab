import { code } from "@/components/discussion/code-highlighter";
import { codeThemeChoices } from "@/lib/code-theme";
import { endpoint, useRequest, type Diff, type Repository } from "@/lib/api";
import { parseDiffFromFile } from "@pierre/diffs";
import { useEffect, useMemo, useState, type CSSProperties } from "react";
import type { HighlightResult } from "streamdown";

export interface SnippetLine {
  kind: "context" | "addition" | "deletion";
  oldLine: number | null;
  newLine: number | null;
  text: string;
  anchored: boolean;
}

const LANGUAGE_BY_EXTENSION: Record<string, string> = {
  bash: "bash",
  c: "c",
  cc: "cpp",
  cpp: "cpp",
  cs: "csharp",
  css: "css",
  go: "go",
  h: "c",
  hpp: "cpp",
  html: "html",
  java: "java",
  js: "javascript",
  json: "json",
  jsx: "jsx",
  kt: "kotlin",
  md: "markdown",
  markdown: "markdown",
  mjs: "javascript",
  py: "python",
  rb: "ruby",
  rs: "rust",
  scss: "scss",
  sh: "bash",
  sql: "sql",
  swift: "swift",
  toml: "toml",
  ts: "typescript",
  tsx: "tsx",
  xml: "xml",
  yaml: "yaml",
  yml: "yaml",
  zsh: "bash",
};

function languageForPath(path: string): string | undefined {
  const name = path.split("/").pop()?.toLowerCase() ?? "";
  if (name === "dockerfile") return "dockerfile";
  const ext = name.includes(".") ? name.split(".").pop() : undefined;
  return ext ? LANGUAGE_BY_EXTENSION[ext] : undefined;
}

function stripLineEnding(line: string): string {
  return line.replace(/\r?\n$/, "");
}

function splitLines(text: string): string[] {
  return text ? text.split(/\r?\n/) : [];
}

export function extractDiffSnippet(
  diff: Diff,
  side: "old" | "new",
  startLine: number,
  endLine: number,
  contextBefore = 3,
  maxLines = 16,
): SnippetLine[] {
  const lo = Math.min(startLine, endLine);
  const hi = Math.max(startLine, endLine);
  if (lo <= 0) return [];
  const hasOld = diff.old?.text !== null && diff.old?.text !== undefined;
  const hasNew = diff.new?.text !== null && diff.new?.text !== undefined;
  if (!hasOld && !hasNew) return [];

  const oldFile = hasOld
    ? {
        name: diff.path,
        contents: diff.old?.text ?? "",
        cacheKey: diff.old?.oid,
      }
    : null;
  const newFile = hasNew
    ? {
        name: diff.path,
        contents: diff.new?.text ?? "",
        cacheKey: diff.new?.oid,
      }
    : null;

  const parsed = parseDiffFromFile(oldFile, newFile);
  for (const hunk of parsed.hunks) {
    const rows: SnippetLine[] = [];
    for (const part of hunk.hunkContent) {
      if (part.type === "context") {
        for (let i = 0; i < part.lines; i += 1) {
          const oldLine = part.deletionLineIndex + i + 1;
          const newLine = part.additionLineIndex + i + 1;
          const targetLine = side === "old" ? oldLine : newLine;
          const raw =
            parsed.additionLines[part.additionLineIndex + i] ??
            parsed.deletionLines[part.deletionLineIndex + i] ??
            "";
          rows.push({
            kind: "context",
            oldLine,
            newLine,
            text: stripLineEnding(raw),
            anchored: targetLine >= lo && targetLine <= hi,
          });
        }
      } else {
        for (let i = 0; i < part.deletions; i += 1) {
          const oldLine = part.deletionLineIndex + i + 1;
          const raw = parsed.deletionLines[part.deletionLineIndex + i] ?? "";
          rows.push({
            kind: "deletion",
            oldLine,
            newLine: null,
            text: stripLineEnding(raw),
            anchored: side === "old" && oldLine >= lo && oldLine <= hi,
          });
        }
        for (let i = 0; i < part.additions; i += 1) {
          const newLine = part.additionLineIndex + i + 1;
          const raw = parsed.additionLines[part.additionLineIndex + i] ?? "";
          rows.push({
            kind: "addition",
            oldLine: null,
            newLine,
            text: stripLineEnding(raw),
            anchored: side === "new" && newLine >= lo && newLine <= hi,
          });
        }
      }
    }

    const firstAnchored = rows.findIndex((row) => row.anchored);
    if (firstAnchored !== -1) {
      let lastAnchored = firstAnchored;
      for (let i = rows.length - 1; i >= firstAnchored; i -= 1) {
        if (rows[i].anchored) {
          lastAnchored = i;
          break;
        }
      }
      const start = Math.max(0, firstAnchored - contextBefore);
      const end = lastAnchored + 1;
      if (end - start <= maxLines) return rows.slice(start, end);
      // Keep the entire anchored range prioritized when the hunk context grows large.
      const anchoredCount = end - firstAnchored;
      if (anchoredCount >= maxLines) {
        return rows.slice(firstAnchored, firstAnchored + maxLines);
      }
      return rows.slice(Math.max(start, end - maxLines), end);
    }
  }

  // Fallback for unchanged lines outside diff hunks or single-side content.
  const sourceText = side === "old" ? diff.old?.text : diff.new?.text;
  if (!sourceText) return [];
  const all = splitLines(sourceText);
  const end = Math.min(all.length, hi);
  const start = Math.max(1, lo - contextBefore);
  const trimmedStart = Math.max(start, end - maxLines + 1);
  const kind: SnippetLine["kind"] = !hasOld
    ? "addition"
    : !hasNew
      ? "deletion"
      : "context";
  const result: SnippetLine[] = [];
  for (let line = trimmedStart; line <= end; line += 1) {
    result.push({
      kind,
      oldLine: side === "old" ? line : kind === "context" ? line : null,
      newLine: side === "new" ? line : kind === "context" ? line : null,
      text: all[line - 1] ?? "",
      anchored: line >= lo && line <= hi,
    });
  }
  return result;
}

function useHighlightedLines(path: string, lines: SnippetLine[]) {
  const [result, setResult] = useState<{
    key: string;
    tokens: HighlightResult["tokens"];
  }>();
  const lang = languageForPath(path);
  const joined = useMemo(
    () => lines.map((line) => line.text).join("\n"),
    [lines],
  );
  const requestKey = `${lang ?? "plain"}:${joined}`;

  useEffect(() => {
    if (!lang || !lines.length) return;
    let active = true;
    const themes = codeThemeChoices.github.themes;
    const ready = code.highlight(
      {
        code: joined,
        language: lang,
        themes: [themes.light, themes.dark],
      },
      (highlighted) => {
        if (active && highlighted.tokens) {
          setResult({ key: requestKey, tokens: highlighted.tokens });
        }
      },
    );
    if (ready?.tokens) {
      setResult({ key: requestKey, tokens: ready.tokens });
    }
    return () => {
      active = false;
    };
  }, [joined, lang, lines.length, requestKey]);

  return result?.key === requestKey ? result.tokens : undefined;
}

export function ReviewThreadSnippet({
  repo,
  baseOid,
  headOid,
  path,
  pathHex,
  side,
  startLine,
  endLine,
  fileAction,
  contextBefore = 3,
}: {
  repo: Pick<Repository, "id" | "owner" | "name">;
  baseOid: string;
  headOid: string;
  path: string;
  pathHex: string;
  side: "old" | "new";
  startLine: number;
  endLine: number;
  fileAction?: string;
  contextBefore?: number;
}) {
  const url =
    !pathHex || (!fileAction && !headOid)
      ? null
      : fileAction
        ? endpoint(repo, fileAction, { path_hex: pathHex })
        : endpoint(repo, "diff", {
            rev: headOid,
            base: baseOid || undefined,
            path_hex: pathHex,
          });
  const state = useRequest<Diff>(url, repo.id);
  const lines = useMemo(
    () =>
      state.data
        ? extractDiffSnippet(
            state.data,
            side,
            startLine,
            endLine,
            contextBefore,
          )
        : [],
    [contextBefore, endLine, side, startLine, state.data],
  );
  const tokens = useHighlightedLines(path, lines);

  if (!lines.length) return null;

  return (
    <div
      className="review-code-snippet"
      role="region"
      aria-label={`Code context for ${path}`}
    >
      <table>
        <tbody>
          {lines.map((line, index) => {
            const lineTokens = tokens?.[index];
            const marker =
              line.kind === "addition"
                ? "+"
                : line.kind === "deletion"
                  ? "-"
                  : " ";
            return (
              <tr
                key={`${line.kind}:${line.oldLine ?? ""}:${line.newLine ?? ""}:${index}`}
                className={`review-code-line ${line.kind}${line.anchored ? " anchored" : ""}`}
              >
                <td className="review-code-num" aria-hidden="true">
                  {line.oldLine ?? ""}
                </td>
                <td className="review-code-num" aria-hidden="true">
                  {line.newLine ?? ""}
                </td>
                <td className="review-code-marker" aria-hidden="true">
                  {marker}
                </td>
                <td className="review-code-text">
                  <code>
                    {lineTokens
                      ? lineTokens.map((token, tokenIndex) => (
                          <span
                            key={tokenIndex}
                            className="review-code-token"
                            style={token.htmlStyle as CSSProperties | undefined}
                          >
                            {token.content}
                          </span>
                        ))
                      : line.text || " "}
                  </code>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
