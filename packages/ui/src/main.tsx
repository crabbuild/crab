import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { DeviceLogin } from "@/app/device-login";
import { App } from "@/app";
import { TooltipProvider } from "@/components/ui/tooltip";
import { AppErrorBoundary } from "@/app/error-boundary";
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
} else if (root)
  createRoot(root).render(
    <StrictMode>
      <AppErrorBoundary>
        <TooltipProvider>
          {location.pathname === "/-/login/device" ? <DeviceLogin /> : <App />}
        </TooltipProvider>
      </AppErrorBoundary>
    </StrictMode>,
  );
