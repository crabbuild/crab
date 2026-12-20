// Runs synchronously before React. Each launch uses a fresh, isolated
// WebView origin, so restore the profile before the theme bootstrap runs.
const pane = document.currentScript.dataset.pane;
if (pane) {
  window.crabPane = JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(pane), c => c.charCodeAt(0))));
  // Same-origin webviews may share localStorage. Keep the pane's UI
  // preferences scoped to this window, even when it closes abruptly.
  Object.defineProperty(window, "localStorage", { value: sessionStorage });
}
document.currentScript.removeAttribute("data-pane");
const settings = document.currentScript.dataset.settings;
document.currentScript.removeAttribute("data-settings");
const saved = JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(settings), c => c.charCodeAt(0))));
for (const [key, value] of Object.entries(saved)) localStorage.setItem(key, value);

const socket = new WebSocket("ws://" + location.host + "/ipc", location.pathname.slice(1));
history.replaceState(null, "", "/" + document.currentScript.dataset.reload);
document.currentScript.removeAttribute("data-reload");
const pending = new Map();
const listeners = new Map();
let sequence = 0;

socket.onmessage = event => {
  const { id, value, error, channel, args } = JSON.parse(event.data);
  if (id !== undefined) {
    const request = pending.get(id);
    pending.delete(id);
    if (error !== undefined) request?.reject(new Error(error));
    else request?.resolve(value);
    return;
  }
  for (const listener of listeners.get(channel) ?? []) listener(null, ...args);
};
socket.onclose = () => {
  for (const request of pending.values()) request.reject(new Error("Crab services disconnected"));
  pending.clear();
  const banner = document.createElement("div");
  banner.setAttribute("role", "alert");
  banner.style.cssText = "position:fixed;inset:0 0 auto;z-index:99999;padding:12px;background:#7c2323;color:white";
  banner.textContent = pane ? "Workspace disconnected. Reopen this window from Crab."
    : "Crab services disconnected. Copy unsaved edits before restarting Crab.";
  document.body?.appendChild(banner);
};

export const ipcRenderer = {
  invoke(channel, ...args) {
    return new Promise((resolve, reject) => {
      if (socket.readyState > WebSocket.OPEN) return reject(new Error("Crab services disconnected"));
      const id = ++sequence;
      // JSON arrays turn omitted positional arguments into explicit nulls.
      const omitted = args.flatMap((arg, index) => arg === undefined ? [index] : []);
      const data = JSON.stringify({ id, channel, args, omitted });
      pending.set(id, { resolve, reject });
      const send = () => socket.send(data);
      if (socket.readyState === WebSocket.OPEN) send();
      else socket.addEventListener("open", send, { once: true });
    });
  },
  on(channel, listener) {
    if (!listeners.has(channel)) listeners.set(channel, new Set());
    listeners.get(channel).add(listener);
  },
  removeListener(channel, listener) { listeners.get(channel)?.delete(listener); },
  removeAllListeners(channel) { listeners.delete(channel); },
};

window.addEventListener("crab:wake", () => {
  void ipcRenderer.invoke("crab:wake").catch(console.error);
});
ipcRenderer.on("native:activate", () => window.nsh?.postMessage("focus"));

let last = JSON.stringify(saved);
async function persist() {
  const next = JSON.stringify(localStorage);
  if (next === last) return;
  await ipcRenderer.invoke("native:settings", JSON.parse(next));
  last = next;
}
window.addEventListener("crab:close-request", async event => {
  const action = event.detail === "install" ? "install:" : "";
  const clean = window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
  try {
    // The host tears down the service as soon as it receives "close".
    // Wait for durable layout writes even when no settings changed.
    const saves = Array.from(listeners.get("crab:term-save-request") ?? [], listener => listener(null));
    await Promise.all([...saves, persist()]);
  }
  catch { return window.nsh.postMessage("save-failed"); }
  window.nsh.postMessage(action + (clean ? "close" : "unsaved"));
});
if (!pane) window.addEventListener("blur", () => void persist());
window.addEventListener("click", event => {
  const link = event.target.closest?.("a[href]");
  if (link && /^https?:/.test(link.protocol) && link.origin !== location.origin) {
    event.preventDefault();
    void ipcRenderer.invoke("crab:open-url", link.href);
  }
});
