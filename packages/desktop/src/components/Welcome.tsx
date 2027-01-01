import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { FolderOpen, GitCommitHorizontal, HardDrive, Layers } from "lucide-react";
import { useState } from "react";
import { useSettings } from "../settings";

const steps = [
  {
    title: "Open or clone a repository",
    description: "Open a local Git repository or clone a remote from the sidebar. Switch between repositories there at any time.",
    icon: FolderOpen,
  },
  {
    title: "Choose what to stage",
    description: "Open Changes to review a file. Stage the whole file, a hunk or just the lines you want to commit.",
    icon: Layers,
  },
  {
    title: "Commit and push",
    description: "Write your message at the bottom of Changes, then push to your remote. You can also amend a commit, sign off or add co-authors.",
    icon: GitCommitHorizontal,
  },
  {
    title: "Keep large files on demand",
    description: "Crab tracks large files with small pointers. Hydrate a file to download its contents or dehydrate it to free local space.",
    icon: HardDrive,
  },
];

export function Welcome() {
  const { settings, update } = useSettings();
  const [step, setStep] = useState(0);
  if (settings.welcomeSeen) return null;

  const dismiss = () => {
    update("welcomeSeen", true);
    setStep(0);
  };
  const { title, description, icon: Icon } = steps[step];
  const last = step === steps.length - 1;

  return (
    <Dialog open onOpenChange={(open) => { if (!open) dismiss(); }}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        className="w-[calc(100%-2rem)] max-w-md gap-6 bg-card p-7"
      >
        <div className="flex items-center gap-3">
          <Icon className="size-5" aria-hidden="true" />
          <DialogTitle className="text-sm font-medium">Welcome to Crab</DialogTitle>
          <span className="ml-auto text-xs tabular-nums text-muted-foreground">
            {step + 1} of {steps.length}
          </span>
        </div>
        <div aria-live="polite" aria-atomic="true" className="min-h-28">
          <h2 className="text-xl font-semibold tracking-tight">{title}</h2>
          <p className="mt-2 text-sm leading-relaxed text-muted-foreground">{description}</p>
        </div>
        <div className="flex items-center gap-2">
          <Button variant="ghost" onClick={dismiss} className="mr-auto text-muted-foreground">Skip</Button>
          {step > 0 && <Button onClick={() => setStep(step - 1)}>Back</Button>}
          <Button variant="default" onClick={last ? dismiss : () => setStep(step + 1)}>
            {last ? "Get Started" : "Next"}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
