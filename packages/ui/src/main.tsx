import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "@/app";
import { TooltipProvider } from "@/components/ui/tooltip";
import { AppErrorBoundary } from "@/app/error-boundary";
import "./styles/globals.css";

const root = document.getElementById("root");
if (root)
  createRoot(root).render(
    <StrictMode>
      <AppErrorBoundary>
        <TooltipProvider>
          <App />
        </TooltipProvider>
      </AppErrorBoundary>
    </StrictMode>,
  );
