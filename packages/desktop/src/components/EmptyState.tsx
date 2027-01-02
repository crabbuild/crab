import { Button } from "@/components/ui/button";
import crabLogo from "../assets/crab.svg";

export function EmptyState({ onConnectSsh }: { onConnectSsh: () => void }) {
  return (
    <div className="flex h-full w-full items-center justify-center overflow-auto p-6">
      <div className="max-w-sm">
        <div className="mb-5 flex items-center gap-2 text-sm font-semibold">
          <span
            aria-hidden="true"
            className="size-9 bg-primary"
            style={{ mask: `url("${crabLogo}") center / contain no-repeat` }}
          />
          Crab Desktop
        </div>
        <h1 className="mb-3 text-2xl font-semibold">Open a repository</h1>
        <p className="text-sm leading-relaxed text-muted-foreground">
          Use the sidebar to open a local folder or clone from Crab Server,{" "}
          <code className="kbd">crab://</code>,{" "}
          <code className="kbd">s3://</code>,{" "}
          <code className="kbd">gs://</code>, or{" "}
          <code className="kbd">az://</code>.
        </p>
        <Button variant="outline" type="button" className="mt-5 text-sm" onClick={onConnectSsh}>
          SSH Connections
        </Button>
      </div>
    </div>
  );
}
