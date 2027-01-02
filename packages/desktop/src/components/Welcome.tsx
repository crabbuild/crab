import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { FolderOpen, GitCommitHorizontal, HardDrive, Layers } from "lucide-react";
import { cn } from "@/lib/utils";
import { useRef, useState } from "react";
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
  const next = useRef<HTMLButtonElement>(null);
  const [step, setStep] = useState(0);
  if (settings.welcomeSeen) return null;

  const dismiss = () => {
    update("welcomeSeen", true);
    setStep(0);
  };
  const { title, description } = steps[step];
  const last = step === steps.length - 1;

  return (
    <Dialog open onOpenChange={(open) => { if (!open) dismiss(); }}>
      <DialogContent
        showCloseButton={false}
        onOpenAutoFocus={(event) => {
          // Focusing the first topic would immediately cover the title with its tooltip.
          event.preventDefault();
          next.current?.focus();
        }}
        aria-describedby={undefined}
        className="max-h-[90dvh] w-[calc(100%-2rem)] max-w-md gap-5 overflow-y-auto bg-card p-7 text-card-foreground"
      >
        <div className="flex items-center gap-3">
          <DialogTitle className="text-sm font-semibold">Welcome to Crab</DialogTitle>
          <span className="ml-auto font-mono text-xs tabular-nums text-muted-foreground">
            {step + 1} of {steps.length}
          </span>
        </div>
        <nav aria-label="Tour steps" className="relative flex justify-between">
          <span aria-hidden="true" className="absolute inset-x-1 top-1/2 h-px bg-border" />
          {steps.map(({ title, icon: Icon }, index) => (
            <Button
              key={title}
              size="icon-sm"
              variant={index === step ? "default" : "outline"}
              title={title}
              aria-label={title}
              aria-current={index === step ? "step" : undefined}
              onClick={() => setStep(index)}
              className={cn(
                "relative size-11 rounded-full [&_svg]:size-5",
                index < step && "border-primary text-primary",
              )}
            >
              <Icon aria-hidden="true" />
            </Button>
          ))}
        </nav>
        <div aria-live="polite" aria-atomic="true" className="min-h-28">
          <h2 className="text-2xl font-semibold tracking-tight">{title}</h2>
          <p className="mt-2 text-[0.9375rem] leading-relaxed text-muted-foreground">{description}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2 border-t pt-4">
          <Button variant="ghost" onClick={dismiss} className="mr-auto text-muted-foreground">Skip</Button>
          {step > 0 && <Button onClick={() => setStep(step - 1)}>Back</Button>}
          <Button ref={next} variant="default" onClick={last ? dismiss : () => setStep(step + 1)}>
            {last ? "Get Started" : "Next"}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
