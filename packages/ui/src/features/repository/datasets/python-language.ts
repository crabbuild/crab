import {
  languageServerExtensions,
  LSPClient,
  LSPPlugin,
  serverDiagnostics,
  Workspace,
  type WorkspaceFile,
} from "@codemirror/lsp-client";
import {
  ChangeSet,
  EditorState,
  Text,
  type TransactionSpec,
} from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import workerURL from "browser-basedpyright/dist/pyright.worker.js?url";
import { sanitizePythonMarkup } from "./python-markup";
import {
  isPythonPath,
  pythonFileUri,
  pythonProjectRoot,
  type ProjectFile,
} from "./python-project";

const root = pythonProjectRoot + "/";
const rootUri = "file://" + root;

type EditorFile = WorkspaceFile & { view: EditorView | null; pending?: Text };
type Callbacks = {
  select: (path: string) => void;
  edit: (path: string, source: string) => void;
};
const diagnosticMethod = "textDocument/publishDiagnostics";
const showDiagnostics =
  serverDiagnostics().notificationHandlers?.[diagnosticMethod];

class PythonWorkspace extends Workspace {
  files: EditorFile[] = [];
  private version = 0;
  private opening = new Map<string, (view: EditorView | null) => void>();
  diagnostics = new Map<string, unknown>();

  constructor(
    client: LSPClient,
    private present: Set<string>,
    private callbacks: Callbacks,
  ) {
    super(client);
  }

  reconcile(entries: ProjectFile[]) {
    const paths = new Set(entries.map(({ path }) => path));
    for (const file of this.files.filter(
      ({ uri }) => !paths.has(uri.slice(rootUri.length)),
    )) {
      this.client.didClose(file.uri);
      this.client.notification("pyright/deleteFile", { uri: file.uri });
      this.diagnostics.delete(file.uri);
      this.opening.get(file.uri)?.(null);
      this.present.delete(file.uri);
      this.files = this.files.filter((item) => item !== file);
    }
    for (const { path, source } of entries) {
      const uri = pythonFileUri(path);
      const doc = Text.of(source.split(/\r\n?|\n/));
      const file = this.files.find((item) => item.uri === uri);
      if (file) {
        if (!file.view) file.pending = doc;
      } else {
        if (!this.present.has(uri))
          this.client.notification("pyright/createFile", { uri });
        this.present.add(uri);
        const next = {
          uri,
          version: ++this.version,
          languageId: "python",
          doc,
          view: null,
          getView() {
            return this.view;
          },
        };
        this.files.push(next);
        this.client.didOpen(next);
      }
    }
    this.client.sync();
  }

  openFile(uri: string, _languageId: string, view: EditorView) {
    const file = this.files.find((item) => item.uri === uri);
    if (!file) return;
    file.view = view;
    queueMicrotask(() => {
      if (file.view !== view) return;
      const diagnostics = this.diagnostics.get(uri);
      if (diagnostics) showDiagnostics?.(this.client, diagnostics);
      const opened = this.opening.get(uri);
      if (opened) {
        view.focus();
        opened(view);
      }
    });
  }

  closeFile(uri: string, view: EditorView) {
    const file = this.files.find((item) => item.uri === uri);
    if (file?.view !== view) return;
    file.pending = view.state.doc;
    file.view = null;
    this.client.sync();
  }

  syncFiles() {
    return this.files.flatMap((file) => {
      const plugin = file.view && LSPPlugin.get(file.view);
      const doc = file.view?.state.doc ?? file.pending ?? file.doc;
      const prevDoc = file.doc;
      file.pending = undefined;
      if (doc.eq(prevDoc)) {
        plugin?.clear();
        return [];
      }
      const tracked = plugin?.unsyncedChanges;
      const changes =
        tracked && !tracked.empty && tracked.length === prevDoc.length
          ? tracked
          : ChangeSet.of(
              { from: 0, to: prevDoc.length, insert: doc },
              prevDoc.length,
            );
      file.doc = doc;
      file.version = ++this.version;
      plugin?.clear();
      return [{ file, prevDoc, changes }];
    });
  }

  updateFile(uri: string, update: TransactionSpec) {
    const file = this.files.find((item) => item.uri === uri);
    if (!file) return;
    if (file.view) {
      file.view.dispatch(update);
    } else {
      const next = EditorState.create({ doc: file.pending ?? file.doc }).update(
        update,
      ).newDoc;
      file.pending = next;
      this.callbacks.edit(uri.slice(rootUri.length), next.toString());
    }
  }

  async displayFile(uri: string): Promise<EditorView | null> {
    const path = uri.startsWith(rootUri) ? uri.slice(rootUri.length) : "";
    const file = this.files.find((item) => item.uri === uri);
    if (!file || !isPythonPath(path)) return null;
    if (file.view) return file.view;
    this.opening.get(uri)?.(null);
    return new Promise((resolve) => {
      const timer = window.setTimeout(() => finish(null), 3000);
      const finish = (view: EditorView | null) => {
        window.clearTimeout(timer);
        this.opening.delete(uri);
        resolve(view);
      };
      this.opening.set(uri, finish);
      this.callbacks.select(path);
    });
  }

  disconnected() {
    for (const resolve of this.opening.values()) resolve(null);
  }
}

export function startPythonLanguage(
  initial: ProjectFile[],
  packageTypes: Record<string, string>,
  columns: string[],
  callbacks: Callbacks,
  onError: () => void,
) {
  const worker = new Worker(workerURL);
  const workers = new Set([worker]);
  const listeners = new Set<(message: string) => void>();
  const renames = new Set<number | string>();
  let closed = false;
  const rowType = columns.length
    ? '_CrabRow = TypedDict("_CrabRow", {' +
      columns
        .map((name) => JSON.stringify(name) + ": NotRequired[Any]")
        .join(", ") +
      "})"
    : "_CrabRow = dict[str, Any]";
  const client = new LSPClient({
    rootUri,
    timeout: 15000,
    sanitizeHTML: sanitizePythonMarkup,
    extensions: languageServerExtensions(),
    notificationHandlers: {
      [diagnosticMethod]: (connection, params: { uri: string }) => {
        if (connection.workspace.getFile(params.uri))
          (connection.workspace as PythonWorkspace).diagnostics.set(
            params.uri,
            params,
          );
        return false;
      },
    },
    workspace: (connection) =>
      new PythonWorkspace(
        connection,
        new Set(initial.map(({ path }) => pythonFileUri(path))),
        callbacks,
      ),
    initializationOptions: {
      files: {
        ...packageTypes,
        ...Object.fromEntries(
          initial.map(({ path, source }) => [root + path, source]),
        ),
        [root + "__builtins__.pyi"]: [
          "from typing import Any, NotRequired, TypedDict",
          rowType,
          "rows: list[_CrabRow]",
          "def display(*values: object, raw: bool = False) -> None: ...",
        ].join("\n"),
        [root + "pyrightconfig.json"]: JSON.stringify({
          pythonVersion: "3.14",
          typeCheckingMode: "basic",
          reportTypedDictNotRequiredAccess: "none",
          extraPaths: [root + "src", "/crab-env"],
        }),
      },
    },
  });

  function close() {
    if (closed) return;
    closed = true;
    client.disconnect();
    for (const thread of workers) thread.terminate();
    listeners.clear();
  }

  function failed() {
    if (closed) return;
    close();
    onError();
  }

  worker.onerror = failed;
  worker.onmessage = ({ data }) => {
    if (
      data?.type === "browser/newWorker" &&
      data.port instanceof MessagePort
    ) {
      const background = new Worker(workerURL);
      workers.add(background);
      background.onerror = failed;
      background.postMessage(
        {
          type: "browser/boot",
          mode: "background",
          initialData: data.initialData,
          port: data.port,
        },
        [data.port],
      );
    } else if (data?.jsonrpc === "2.0") {
      if (
        renames.delete(data.id) &&
        Array.isArray(data.result?.documentChanges)
      ) {
        // BasedPyright returns versioned text edits. CodeMirror's rename
        // command reads the URI-to-edits form of WorkspaceEdit.
        const changes: Record<string, unknown[]> = {};
        for (const edit of data.result.documentChanges) {
          const uri = edit.textDocument?.uri;
          if (
            typeof uri === "string" &&
            uri.startsWith(rootUri) &&
            Array.isArray(edit.edits)
          )
            (changes[uri] ??= []).push(...edit.edits);
        }
        data.result = { changes };
      }
      const message = JSON.stringify(data);
      for (const listener of listeners) listener(message);
    }
  };
  worker.postMessage({ type: "browser/boot", mode: "foreground" });
  client.connect({
    send(message) {
      if (closed) return;
      const request = JSON.parse(message) as {
        method?: string;
        id?: number | string;
        params?: object;
      };
      if (request.method === "initialize") {
        // BasedPyright uses workspace folders, while CodeMirror sends the
        // older rootUri field. An unnamed workspace only supports local renames.
        request.params = {
          ...request.params,
          workspaceFolders: [{ uri: rootUri, name: "Python project" }],
        };
      }
      if (request.method === "textDocument/rename" && request.id !== undefined)
        renames.add(request.id);
      worker.postMessage(request);
    },
    subscribe(listener) {
      listeners.add(listener);
    },
    unsubscribe(listener) {
      listeners.delete(listener);
    },
  });
  const ready = client.initializing.then(
    () => !closed,
    () => {
      failed();
      return false;
    },
  );
  return {
    client,
    ready,
    close,
    reconcile: (files: ProjectFile[]) =>
      (client.workspace as PythonWorkspace).reconcile(files),
  };
}
