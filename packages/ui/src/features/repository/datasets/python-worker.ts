import { loadPyodide, version, type PyodideAPI } from "pyodide";

export type PythonRun = { code: string; rows: Record<string, unknown>[] };
export type PythonOutput = {
  text?: string;
  table?: { columns: string[]; rows: (string | null)[][]; total: number };
};
export type PythonMessage =
  | { state: "running" }
  | { state: "done"; output: PythonOutput; console: string }
  | { state: "error"; message: string; console: string; restart: boolean };

// Keep the result bounded in Python before copying it across the worker boundary.
const renderOutput = [
  "import json as _crab_json",
  "from reprlib import repr as _crab_repr",
  "def _crab_render(value):",
  "    if isinstance(value, (list, tuple)) and value:",
  "        preview = value[:25]",
  "        if all(isinstance(row, dict) for row in preview):",
  "            columns = list(dict.fromkeys(key for row in preview for key in row if isinstance(key, str)))[:20]",
  "            if columns:",
  "                cells = [[_crab_cell(row.get(key)) for key in columns] for row in preview]",
  '                return _crab_json.dumps({"table": {"columns": columns, "rows": cells, "total": len(value)}})',
  '    return _crab_json.dumps({"text": _crab_cell(value)})',
  "def _crab_cell(value):",
  "    if value is None:",
  "        return None",
  "    if isinstance(value, str):",
  '        return value if len(value) <= 240 else value[:240] + "…"',
  "    return _crab_repr(value)",
].join("\n");

let python: PyodideAPI | undefined;
const outputLimit = 16000;

function send(message: PythonMessage) {
  self.postMessage(message);
}

async function start(rows: PythonRun["rows"]) {
  const indexURL = new URL(
    import.meta.env.BASE_URL + "assets/pyodide-" + version + "/",
    self.location.origin,
  ).href;
  const runtime = await loadPyodide({
    indexURL,
    packageBaseUrl: indexURL,
    jsglobals: Object.freeze({}),
  });
  runtime.globals.set("_crab_sample", JSON.stringify(rows));
  runtime.runPython(
    renderOutput + "\nrows = _crab_json.loads(_crab_sample)\ndel _crab_sample",
  );
  return runtime;
}

self.addEventListener("message", async ({ data }: MessageEvent<PythonRun>) => {
  let logs = "";
  let truncated = false;
  const append = (line: string) => {
    if (truncated) return;
    const remaining = outputLimit - logs.length;
    logs += (line + "\n").slice(0, remaining);
    truncated = line.length + 1 > remaining;
  };

  try {
    python ??= await start(data.rows);
    python.setStdout({ batched: append });
    python.setStderr({ batched: append });
    send({ state: "running" });
    const value: unknown = await python.runPythonAsync(data.code, {
      filename: "analysis.py",
    });
    let output: PythonOutput = {};
    if (value !== undefined && value !== null) {
      try {
        python.globals.set("_crab_result", value);
        output = JSON.parse(
          python.runPython("_crab_render(_crab_result)") as string,
        ) as PythonOutput;
      } finally {
        python.globals.delete("_crab_result");
        if (value instanceof python.ffi.PyProxy) value.destroy();
      }
    }
    send({
      state: "done",
      output,
      console: logs + (truncated ? "\n… Output limit reached." : ""),
    });
  } catch (error) {
    send({
      state: "error",
      message: String(error).slice(-outputLimit),
      console: logs,
      restart: !python,
    });
  }
});
