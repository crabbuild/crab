import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { DeviceLogin } from "@/app/device-login";
import { TooltipProvider } from "@/components/ui/tooltip";
import { AppErrorBoundary, AppLoadError } from "@/app/error-boundary";
import "./styles/globals.css";

const root = document.getElementById("root");
// The GitHub manifest returns in a separate tab. Strip the one-time code
// before the app starts navigation or makes any same-origin requests.
const params = new URLSearchParams(location.search);
const state = params.get("state");
if (
  location.pathname === "/" &&
  state?.startsWith("crab-github-") &&
  params.has("code")
) {
  history.replaceState(null, "", "/");
  const channel = new BroadcastChannel(state);
  channel.postMessage(params.get("code"));
  channel.close();
  if (root)
    root.textContent =
      "Return to the Crab Integrations tab to finish GitHub setup.";
  window.close();
} else if (root) {
  const app = createRoot(root);
  function mount(Page: typeof DeviceLogin) {
    app.render(
      <StrictMode>
        <AppErrorBoundary>
          <TooltipProvider>
            <Page />
          </TooltipProvider>
        </AppErrorBoundary>
      </StrictMode>,
    );
  }
  // Mount directly when the chunk arrives. A Suspense fallback delays the
  // session check even when the browser already has the shell cached.
  if (location.pathname === "/-/login/device") mount(DeviceLogin);
  else
    void import("@/app").then(
      ({ App }) => mount(App),
      () => mount(AppLoadError),
    );
}
