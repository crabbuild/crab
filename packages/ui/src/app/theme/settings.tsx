import { createContext, useContext } from "react";
import type { CodeTheme } from "@/lib/code-theme";
import type { Theme } from "./control";

export interface ThemeSettingsValue {
  theme: Theme;
  setTheme: (theme: Theme) => void;
  codeTheme: CodeTheme;
  setCodeTheme: (theme: CodeTheme) => void;
}

export const ThemeSettingsContext = createContext<ThemeSettingsValue | null>(
  null,
);

export function useThemeSettings() {
  return useContext(ThemeSettingsContext);
}
