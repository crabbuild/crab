import { Button } from "@/components/ui/button";
import type { ReactNode } from "react";
import { Component } from "react";

export class AppErrorBoundary extends Component<
  { children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    return this.state.failed ? <AppLoadError /> : this.props.children;
  }
}

export function AppLoadError() {
  return (
    <main className="notice" role="alert">
      <h1>The repository viewer could not load</h1>
      <p>Reload to fetch the current application and try again.</p>
      <Button onClick={() => window.location.reload()}>
        Reload application
      </Button>
    </main>
  );
}
