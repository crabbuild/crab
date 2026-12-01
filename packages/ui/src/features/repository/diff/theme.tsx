import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useThemeSettings } from "@/app/theme/settings";
import {
  CheckIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  MonitorIcon,
  MoonIcon,
  SunIcon,
} from "lucide-react";
import { useState } from "react";
import {
  codeThemeChoices,
  codeThemeFrom,
  type CodeTheme,
} from "@/lib/code-theme";
import { cn } from "@/lib/utils";

const defaultTheme = codeThemeFrom(null);
const modes = [
  { value: "auto", label: "Auto", icon: MonitorIcon },
  { value: "light", label: "Light", icon: SunIcon },
  { value: "dark", label: "Dark", icon: MoonIcon },
] as const;

// DiffsHub's theme picker keeps appearance, light theme, and dark theme in one
// popover. The inline list view avoids submenu overflow on narrow screens.
export function DiffThemeControl() {
  const settings = useThemeSettings();
  const [view, setView] = useState<"main" | "light" | "dark">("main");
  if (!settings) return null;
  const { theme, setTheme, codeTheme, setCodeTheme } = settings;
  const choice = codeThemeChoices[codeTheme];
  const ModeIcon =
    theme === "dark" ? MoonIcon : theme === "light" ? SunIcon : MonitorIcon;
  const themes = Object.entries(codeThemeChoices) as [
    CodeTheme,
    (typeof codeThemeChoices)[CodeTheme],
  ][];
  return (
    <DropdownMenu
      modal={false}
      onOpenChange={(open) => {
        if (!open) setView("main");
      }}
    >
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Theme settings"
          title="Theme settings"
        >
          <ModeIcon aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-72 p-2">
        {view === "main" ? (
          <>
            <div
              role="group"
              aria-label="Appearance"
              className="grid grid-cols-3 gap-1"
            >
              {modes.map(({ value, label, icon: Icon }) => (
                <Button
                  key={value}
                  type="button"
                  variant={theme === value ? "secondary" : "ghost"}
                  size="sm"
                  aria-pressed={theme === value}
                  className="justify-center gap-1.5 px-2"
                  onClick={() => setTheme(value)}
                >
                  <Icon aria-hidden="true" />
                  {label}
                </Button>
              ))}
            </div>
            <div className="my-1 h-px bg-border" />
            <DropdownMenuItem
              className="cursor-pointer gap-2"
              onSelect={(event) => {
                event.preventDefault();
                setView("light");
              }}
            >
              <SunIcon aria-hidden="true" />
              <span className="min-w-0 flex-1 truncate">
                {choice.themes.light}
              </span>
              <ChevronRightIcon
                aria-hidden="true"
                className="text-muted-foreground"
              />
            </DropdownMenuItem>
            <DropdownMenuItem
              className="cursor-pointer gap-2"
              onSelect={(event) => {
                event.preventDefault();
                setView("dark");
              }}
            >
              <MoonIcon aria-hidden="true" />
              <span className="min-w-0 flex-1 truncate">
                {choice.themes.dark}
              </span>
              <ChevronRightIcon
                aria-hidden="true"
                className="text-muted-foreground"
              />
            </DropdownMenuItem>
            {codeTheme !== defaultTheme && (
              <DropdownMenuItem
                className="mt-1 cursor-pointer justify-center text-xs text-muted-foreground"
                onSelect={(event) => {
                  event.preventDefault();
                  setCodeTheme(defaultTheme);
                }}
              >
                Reset to default theme
              </DropdownMenuItem>
            )}
          </>
        ) : (
          <>
            <DropdownMenuItem
              className="cursor-pointer gap-2"
              onSelect={(event) => {
                event.preventDefault();
                setView("main");
              }}
            >
              <ChevronLeftIcon
                aria-hidden="true"
                className="text-muted-foreground"
              />
              {view === "light" ? (
                <SunIcon aria-hidden="true" />
              ) : (
                <MoonIcon aria-hidden="true" />
              )}
              <span className="flex-1 truncate">
                {view === "light" ? "Light theme" : "Dark theme"}
              </span>
            </DropdownMenuItem>
            <div className="mt-1 max-h-80 overflow-y-auto overscroll-contain">
              {themes.map(([value, option]) => {
                const name = option.themes[view];
                const selected = codeTheme === value;
                return (
                  <DropdownMenuItem
                    key={value}
                    aria-label={name}
                    className={cn(
                      "cursor-pointer gap-2",
                      selected && "bg-accent",
                    )}
                    onSelect={(event) => {
                      event.preventDefault();
                      setCodeTheme(value);
                      setTheme(view);
                      setView("main");
                    }}
                  >
                    <span className="min-w-0 flex-1 truncate">{name}</span>
                    {selected ? (
                      <CheckIcon aria-hidden="true" />
                    ) : (
                      <span className="text-xs text-muted-foreground">
                        {option.label}
                      </span>
                    )}
                  </DropdownMenuItem>
                );
              })}
            </div>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
