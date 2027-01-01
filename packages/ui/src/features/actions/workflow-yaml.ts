import type { Job } from "./graph-layout";

export interface WorkflowStep {
  index: number;
  id?: string;
  name: string;
  kind: "action" | "run";
  uses?: string;
  run?: string;
  summary: string;
  ifCondition?: string;
  withEntries: Array<[string, string]>;
}

export interface WorkflowJobDefinition {
  id: string;
  displayName: string;
  runner: string;
  needs: string[];
  ifCondition?: string;
  environment?: string;
  permissions?: string;
  uses?: string;
  timeoutMinutes?: number;
  continueOnError?: boolean;
  matrixCombinations: Array<Record<string, unknown>>;
  steps: WorkflowStep[];
}

export interface WorkflowJobMeta {
  id: string;
  displayName: string;
  runner: string;
  needs: string[];
  ifCondition?: string;
  environment?: string;
  permissions?: string;
  uses?: string;
  steps: WorkflowStep[];
}

export interface WorkflowDefinition {
  name?: string;
  path?: string;
  triggers: string[];
  permissions?: string;
  jobs: WorkflowJobDefinition[];
}

const MAX_MATRIX_LEGS = 24;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function stripInlineComment(line: string): string {
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote === '"') {
      if (ch === "\\" && i + 1 < line.length) {
        i += 1;
        continue;
      }
      if (ch === '"') quote = null;
      continue;
    }
    if (quote === "'") {
      if (ch === "'" && line[i + 1] === "'") {
        i += 1;
        continue;
      }
      if (ch === "'") quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (ch === "#" && (i === 0 || /\s/.test(line[i - 1]))) {
      return line.slice(0, i).trimEnd();
    }
  }
  return line.trimEnd();
}

function splitTopLevel(input: string, sep: string): string[] {
  const parts: string[] = [];
  let quote: "'" | '"' | null = null;
  let depth = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (quote === '"') {
      if (ch === "\\" && i + 1 < input.length) {
        i += 1;
        continue;
      }
      if (ch === '"') quote = null;
      continue;
    }
    if (quote === "'") {
      if (ch === "'" && input[i + 1] === "'") {
        i += 1;
        continue;
      }
      if (ch === "'") quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (ch === "[" || ch === "{") {
      depth += 1;
    } else if (ch === "]" || ch === "}") {
      depth = Math.max(0, depth - 1);
    } else if (ch === sep && depth === 0) {
      parts.push(input.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(input.slice(start));
  return parts;
}

function findMappingColon(text: string): number {
  let quote: "'" | '"' | null = null;
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (quote === '"') {
      if (ch === "\\" && i + 1 < text.length) {
        i += 1;
        continue;
      }
      if (ch === '"') quote = null;
      continue;
    }
    if (quote === "'") {
      if (ch === "'" && text[i + 1] === "'") {
        i += 1;
        continue;
      }
      if (ch === "'") quote = null;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (ch === "[" || ch === "{") {
      depth += 1;
    } else if (ch === "]" || ch === "}") {
      depth = Math.max(0, depth - 1);
    } else if (ch === ":" && depth === 0) {
      if (i + 1 === text.length || /\s/.test(text[i + 1])) return i;
    }
  }
  return -1;
}

function unquoteKey(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')) {
    return unescapeDoubleQuoted(trimmed.slice(1, -1));
  }
  if (trimmed.length >= 2 && trimmed.startsWith("'") && trimmed.endsWith("'")) {
    return trimmed.slice(1, -1).replaceAll("''", "'");
  }
  return trimmed;
}

function unescapeDoubleQuoted(inner: string): string {
  let out = "";
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch === "\\" && i + 1 < inner.length) {
      const next = inner[++i];
      if (next === "n") out += "\n";
      else if (next === "t") out += "\t";
      else if (next === "r") out += "\r";
      else out += next;
    } else {
      out += ch;
    }
  }
  return out;
}

function parseScalar(raw: string): unknown {
  const text = raw.trim();
  if (text === "" || text === "null" || text === "~") return null;
  if (text === "true" || text === "True" || text === "TRUE") return true;
  if (text === "false" || text === "False" || text === "FALSE") return false;
  if (text.startsWith('"') && text.endsWith('"') && text.length >= 2) {
    return unescapeDoubleQuoted(text.slice(1, -1));
  }
  if (text.startsWith("'") && text.endsWith("'") && text.length >= 2) {
    return text.slice(1, -1).replaceAll("''", "'");
  }
  if (text.startsWith("[") && text.endsWith("]")) {
    const inner = text.slice(1, -1).trim();
    if (!inner) return [];
    return splitTopLevel(inner, ",")
      .map((item) => item.trim())
      .filter((item) => item.length > 0)
      .map((item) => parseScalar(item));
  }
  if (text.startsWith("{") && text.endsWith("}")) {
    const inner = text.slice(1, -1).trim();
    const obj: Record<string, unknown> = {};
    if (!inner) return obj;
    for (const part of splitTopLevel(inner, ",")) {
      const colon = findMappingColon(part);
      if (colon < 0) continue;
      const key = unquoteKey(part.slice(0, colon));
      obj[key] = parseScalar(part.slice(colon + 1));
    }
    return obj;
  }
  if (/^-?\d+(\.\d+)?$/.test(text)) {
    const num = Number(text);
    if (Number.isFinite(num)) return num;
  }
  return text;
}

function parseBlockScalarHeader(raw: string): {
  folded: boolean;
  chomp: "clip" | "strip" | "keep";
  indentHint?: number;
} | null {
  const match = /^([|>])([+-]?)([1-9]?)$/.exec(raw.trim());
  if (!match) return null;
  const folded = match[1] === ">";
  const chomp = match[2] === "-" ? "strip" : match[2] === "+" ? "keep" : "clip";
  const indentHint = match[3] ? Number(match[3]) : undefined;
  return { folded, chomp, indentHint };
}

function indentOf(line: string): number {
  let i = 0;
  while (i < line.length && line[i] === " ") i += 1;
  return i;
}

export function parseYaml(source: string): unknown {
  const lines = source.replace(/\r\n/g, "\n").replace(/\r/g, "\n").split("\n");
  let pos = 0;

  function skipIgnorable(): void {
    while (pos < lines.length) {
      const raw = lines[pos];
      if (raw.trim() === "" || raw.trimStart().startsWith("#")) {
        pos += 1;
        continue;
      }
      if (pos === 0 && raw.trim() === "---") {
        pos += 1;
        continue;
      }
      break;
    }
  }

  function readBlockScalar(
    parentIndent: number,
    header: {
      folded: boolean;
      chomp: "clip" | "strip" | "keep";
      indentHint?: number;
    },
  ): string {
    const collected: string[] = [];
    let blockIndent =
      header.indentHint !== undefined ? parentIndent + header.indentHint : -1;

    while (pos < lines.length) {
      const raw = lines[pos];
      if (raw.trim() === "") {
        collected.push("");
        pos += 1;
        continue;
      }
      const ind = indentOf(raw);
      if (blockIndent === -1) {
        if (ind <= parentIndent) break;
        blockIndent = ind;
      }
      if (ind < blockIndent) break;
      collected.push(raw.slice(blockIndent));
      pos += 1;
    }

    let text: string;
    if (header.folded) {
      const out: string[] = [];
      for (let i = 0; i < collected.length; i++) {
        const cur = collected[i];
        if (cur === "") {
          out.push("\n");
        } else if (
          out.length > 0 &&
          out[out.length - 1] !== "\n" &&
          !cur.startsWith(" ")
        ) {
          out[out.length - 1] += " " + cur;
        } else {
          out.push(cur);
        }
      }
      text = out.join("\n").replace(/\n{3,}/g, "\n\n");
    } else {
      text = collected.join("\n");
    }

    if (header.chomp === "strip") return text.replace(/\n+$/, "");
    if (header.chomp === "keep") return text + "\n";
    return text.replace(/\n*$/, "\n").replace(/^\n$/, "");
  }

  function parseBlock(minIndent: number): unknown {
    skipIgnorable();
    if (pos >= lines.length) return null;
    const line = lines[pos];
    const ind = indentOf(line);
    if (ind < minIndent) return null;
    const trimmed = stripInlineComment(line.slice(ind)).trimStart();
    if (trimmed === "-" || trimmed.startsWith("- ")) {
      return parseSequence(ind);
    }
    if (findMappingColon(trimmed) >= 0) {
      return parseMapping(ind);
    }
    pos += 1;
    return parseScalar(trimmed);
  }

  function parseSequence(seqIndent: number): unknown[] {
    const items: unknown[] = [];
    while (pos < lines.length) {
      skipIgnorable();
      if (pos >= lines.length) break;
      const raw = lines[pos];
      const ind = indentOf(raw);
      if (ind < seqIndent || ind !== seqIndent) break;
      const after = raw.slice(ind);
      if (
        after !== "-" &&
        !after.startsWith("- ") &&
        !after.startsWith("-\t")
      ) {
        break;
      }

      const restRaw = after.length > 1 ? after.slice(2) : "";
      const rest = stripInlineComment(restRaw).trimStart();
      pos += 1;

      if (rest === "") {
        skipIgnorable();
        if (pos < lines.length && indentOf(lines[pos]) > seqIndent) {
          items.push(parseBlock(indentOf(lines[pos])));
        } else {
          items.push(null);
        }
        continue;
      }

      const header = parseBlockScalarHeader(rest);
      if (header) {
        items.push(readBlockScalar(seqIndent, header));
        continue;
      }

      const colon = findMappingColon(rest);
      if (colon >= 0) {
        const entryIndent = ind + 2;
        const key = unquoteKey(rest.slice(0, colon));
        const valText = rest.slice(colon + 1).trim();
        const obj: Record<string, unknown> = {};
        if (valText === "") {
          skipIgnorable();
          if (pos < lines.length && indentOf(lines[pos]) > seqIndent) {
            obj[key] = parseBlock(indentOf(lines[pos]));
          } else {
            obj[key] = null;
          }
        } else {
          const valHeader = parseBlockScalarHeader(valText);
          obj[key] = valHeader
            ? readBlockScalar(entryIndent, valHeader)
            : parseScalar(valText);
        }
        parseMappingInto(obj, entryIndent);
        items.push(obj);
        continue;
      }

      items.push(parseScalar(rest));
    }
    return items;
  }

  function parseMappingInto(
    obj: Record<string, unknown>,
    mapIndent: number,
  ): void {
    while (pos < lines.length) {
      skipIgnorable();
      if (pos >= lines.length) break;
      const raw = lines[pos];
      const ind = indentOf(raw);
      if (ind < mapIndent) break;
      if (ind > mapIndent) {
        // Ignore unexpectedly over-indented orphan lines gracefully.
        pos += 1;
        continue;
      }
      const trimmed = stripInlineComment(raw.slice(ind)).trimStart();
      if (trimmed === "-" || trimmed.startsWith("- ")) break;
      const colon = findMappingColon(trimmed);
      if (colon < 0) {
        pos += 1;
        continue;
      }
      const key = unquoteKey(trimmed.slice(0, colon));
      const valText = trimmed.slice(colon + 1).trim();
      pos += 1;

      if (valText === "") {
        skipIgnorable();
        if (pos < lines.length && indentOf(lines[pos]) > mapIndent) {
          obj[key] = parseBlock(indentOf(lines[pos]));
        } else if (
          pos < lines.length &&
          indentOf(lines[pos]) === mapIndent &&
          lines[pos].slice(mapIndent).startsWith("- ")
        ) {
          // Support YAML sequences aligned at the same indent as the parent key.
          obj[key] = parseSequence(mapIndent);
        } else {
          obj[key] = null;
        }
        continue;
      }

      const header = parseBlockScalarHeader(valText);
      if (header) {
        obj[key] = readBlockScalar(mapIndent, header);
        continue;
      }

      obj[key] = parseScalar(valText);
    }
  }

  function parseMapping(mapIndent: number): Record<string, unknown> {
    const obj: Record<string, unknown> = {};
    parseMappingInto(obj, mapIndent);
    return obj;
  }

  return parseBlock(0);
}

function formatPermissions(raw: unknown): string | undefined {
  if (typeof raw === "string") return raw;
  if (!isRecord(raw)) return undefined;
  const entries = Object.entries(raw)
    .filter(([, v]) => typeof v === "string")
    .map(([k, v]) => `${k}: ${v}`);
  return entries.length > 0 ? entries.join(", ") : undefined;
}

function formatTriggers(onValue: unknown): string[] {
  if (typeof onValue === "string") return [onValue];
  if (Array.isArray(onValue)) {
    return onValue.filter((v): v is string => typeof v === "string");
  }
  if (!isRecord(onValue)) return [];

  const result: string[] = [];
  for (const [event, config] of Object.entries(onValue)) {
    if (!isRecord(config)) {
      result.push(event);
      continue;
    }
    const details: string[] = [];
    if (Array.isArray(config.types) && config.types.length > 0) {
      details.push(config.types.map(String).join(", "));
    } else if (Array.isArray(config.branches) && config.branches.length > 0) {
      details.push(config.branches.map(String).join(", "));
    } else if (Array.isArray(config.tags) && config.tags.length > 0) {
      details.push(config.tags.map(String).join(", "));
    }
    result.push(
      details.length > 0 ? `${event} (${details.join(", ")})` : event,
    );
  }
  return result;
}

function formatRunner(runsOn: unknown, jobUses?: string): string {
  if (typeof runsOn === "string") return runsOn;
  if (Array.isArray(runsOn)) return runsOn.map(String).join(", ");
  if (isRecord(runsOn)) {
    if (typeof runsOn.group === "string") return runsOn.group;
    if (Array.isArray(runsOn.labels))
      return runsOn.labels.map(String).join(", ");
  }
  if (jobUses) return "reusable workflow";
  return "ubuntu-latest";
}

function expandMatrix(strategy: unknown): Array<Record<string, unknown>> {
  if (!isRecord(strategy) || !isRecord(strategy.matrix)) return [];
  const matrix = strategy.matrix;
  const include = Array.isArray(matrix.include)
    ? matrix.include.filter(isRecord)
    : [];
  const exclude = Array.isArray(matrix.exclude)
    ? matrix.exclude.filter(isRecord)
    : [];

  const axes = Object.entries(matrix).filter(
    ([key, val]) =>
      key !== "include" && key !== "exclude" && Array.isArray(val),
  ) as Array<[string, unknown[]]>;

  let combos: Array<Record<string, unknown>> = axes.length > 0 ? [{}] : [];
  for (const [axis, values] of axes) {
    const next: Array<Record<string, unknown>> = [];
    for (const base of combos) {
      for (const value of values) {
        if (next.length >= MAX_MATRIX_LEGS) break;
        next.push({ ...base, [axis]: value });
      }
      if (next.length >= MAX_MATRIX_LEGS) break;
    }
    combos = next;
  }

  if (exclude.length > 0) {
    combos = combos.filter(
      (combo) =>
        !exclude.some((rule) =>
          Object.entries(rule).every(([k, v]) => combo[k] === v),
        ),
    );
  }

  for (const extra of include) {
    if (combos.length >= MAX_MATRIX_LEGS) break;
    const match = combos.find((combo) =>
      Object.entries(extra).every(([k, v]) => !(k in combo) || combo[k] === v),
    );
    if (match) {
      Object.assign(match, extra);
    } else {
      combos.push({ ...extra });
    }
  }

  return combos;
}

function firstCommandLine(script: string): string {
  for (const line of script.split("\n")) {
    const trimmed = line.trim();
    if (trimmed && !trimmed.startsWith("#")) return trimmed;
  }
  return script.trim();
}

function parseSteps(rawSteps: unknown): WorkflowStep[] {
  if (!Array.isArray(rawSteps)) return [];
  const steps: WorkflowStep[] = [];

  rawSteps.forEach((entry, idx) => {
    if (!isRecord(entry)) return;
    const uses = typeof entry.uses === "string" ? entry.uses : undefined;
    const run =
      typeof entry.run === "string" ? entry.run.replace(/\n$/, "") : undefined;
    const kind: "action" | "run" = uses ? "action" : "run";
    const fallbackName = uses
      ? uses
      : run
        ? firstCommandLine(run)
        : `Step ${idx + 1}`;
    const name =
      typeof entry.name === "string" && entry.name.trim()
        ? entry.name.trim()
        : fallbackName;
    const summary = uses ? uses : run ? firstCommandLine(run) : "";
    const withEntries: Array<[string, string]> = isRecord(entry.with)
      ? Object.entries(entry.with).map(([k, v]) => [
          k,
          typeof v === "string" ? v.replace(/\n$/, "") : String(v),
        ])
      : [];

    steps.push({
      index: idx + 1,
      id: typeof entry.id === "string" ? entry.id : undefined,
      name,
      kind,
      uses,
      run,
      summary,
      ifCondition:
        entry.if !== undefined && entry.if !== null
          ? String(entry.if)
          : undefined,
      withEntries,
    });
  });

  return steps;
}

export function parseWorkflowYaml(
  source: string,
  path?: string,
): WorkflowDefinition | null {
  let doc: unknown;
  try {
    doc = parseYaml(source);
  } catch {
    return null;
  }
  if (!isRecord(doc) || !isRecord(doc.jobs)) return null;

  const jobs: WorkflowJobDefinition[] = [];
  for (const [jobId, rawJob] of Object.entries(doc.jobs)) {
    if (!isRecord(rawJob)) continue;
    const jobUses = typeof rawJob.uses === "string" ? rawJob.uses : undefined;
    const needs =
      typeof rawJob.needs === "string"
        ? [rawJob.needs]
        : Array.isArray(rawJob.needs)
          ? rawJob.needs.filter((v): v is string => typeof v === "string")
          : [];
    const environment =
      typeof rawJob.environment === "string"
        ? rawJob.environment
        : isRecord(rawJob.environment) &&
            typeof rawJob.environment.name === "string"
          ? rawJob.environment.name
          : undefined;
    const timeoutMinutes =
      typeof rawJob["timeout-minutes"] === "number"
        ? rawJob["timeout-minutes"]
        : undefined;
    const continueOnError =
      typeof rawJob["continue-on-error"] === "boolean"
        ? rawJob["continue-on-error"]
        : undefined;

    jobs.push({
      id: jobId,
      displayName:
        typeof rawJob.name === "string" && rawJob.name.trim()
          ? rawJob.name.trim()
          : jobId,
      runner: formatRunner(rawJob["runs-on"], jobUses),
      needs,
      ifCondition:
        rawJob.if !== undefined && rawJob.if !== null
          ? String(rawJob.if)
          : undefined,
      environment,
      permissions: formatPermissions(rawJob.permissions),
      uses: jobUses,
      timeoutMinutes,
      continueOnError,
      matrixCombinations: expandMatrix(rawJob.strategy),
      steps: parseSteps(rawJob.steps),
    });
  }

  if (jobs.length === 0) return null;

  return {
    name:
      typeof doc.name === "string" && doc.name.trim()
        ? doc.name.trim()
        : undefined,
    path,
    triggers: formatTriggers(doc.on),
    permissions: formatPermissions(doc.permissions),
    jobs,
  };
}

export function workflowDefinitionToJobs(
  def: WorkflowDefinition,
  workflowPath?: string,
): {
  jobs: Job[];
  jobMeta: Record<string, WorkflowJobMeta>;
  totalSteps: number;
} {
  const expandedIds = new Map<string, string[]>();
  for (const jobDef of def.jobs) {
    if (jobDef.matrixCombinations.length > 1) {
      expandedIds.set(
        jobDef.id,
        jobDef.matrixCombinations.map((_, idx) => `${jobDef.id}[${idx}]`),
      );
    } else {
      expandedIds.set(jobDef.id, [jobDef.id]);
    }
  }

  const jobs: Job[] = [];
  const jobMeta: Record<string, WorkflowJobMeta> = {};
  let totalSteps = 0;

  for (const jobDef of def.jobs) {
    const ids = expandedIds.get(jobDef.id) ?? [jobDef.id];
    const resolvedNeeds = jobDef.needs.flatMap(
      (needId) => expandedIds.get(needId) ?? [],
    );
    totalSteps += jobDef.steps.length;

    const meta: WorkflowJobMeta = {
      id: jobDef.id,
      displayName: jobDef.displayName,
      runner: jobDef.runner,
      needs: jobDef.needs,
      ifCondition: jobDef.ifCondition,
      environment: jobDef.environment,
      permissions: jobDef.permissions ?? def.permissions,
      uses: jobDef.uses,
      steps: jobDef.steps,
    };

    ids.forEach((id, idx) => {
      const matrix =
        jobDef.matrixCombinations.length > 0
          ? jobDef.matrixCombinations[idx]
          : undefined;
      jobs.push({
        workflow: workflowPath ?? def.path,
        id,
        state: "queued",
        runner: jobDef.runner,
        needs: resolvedNeeds,
        matrix,
        timeout_minutes: jobDef.timeoutMinutes,
        continue_on_error: jobDef.continueOnError,
      });
      jobMeta[id] = meta;
    });
  }

  return { jobs, jobMeta, totalSteps };
}
