import type { ReactNode } from "react";
import type { LucideIcon } from "lucide-react";
import { Button } from "./ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "./ui/dropdown-menu";
import { ControlTooltip } from "./ui/tooltip";

export function AgentMenu({ label, value, icon: Icon, children, disabled, onCloseAutoFocus }: {
  label: string; value?: string; icon: LucideIcon; children: ReactNode; disabled?: boolean;
  onCloseAutoFocus?: (event: Event) => void;
}) {
  return <DropdownMenu>
    <ControlTooltip title={value ? label + " · " + value : label}>
      <DropdownMenuTrigger asChild>
        <Button type="button" size={value ? "xs" : "icon-xs"} variant="ghost" aria-label={label} aria-description={value}
          disabled={disabled} className="min-w-0 gap-1 px-1.5 data-[state=open]:bg-accent">
          <Icon />{value && <span className="max-w-28 truncate">{value}</span>}
        </Button>
      </DropdownMenuTrigger>
    </ControlTooltip>
    <DropdownMenuContent side="top" align="start" collisionPadding={8} aria-label={label}
      className="min-w-44 max-w-[min(21rem,90vw)]" onCloseAutoFocus={onCloseAutoFocus}>
      {children}
    </DropdownMenuContent>
  </DropdownMenu>;
}
