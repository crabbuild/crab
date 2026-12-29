import type { CSSProperties } from "react";

export const codeThemeChoices = {
  pierre: {
    label: "Pierre",
    description: "Highlights’ native code and diff colors",
    themes: { light: "pierre-light", dark: "pierre-dark" },
  },
  github: {
    label: "GitHub",
    description: "GitHub’s familiar syntax colors",
    themes: {
      light: "github-light-default",
      dark: "github-dark-default",
    },
  },
  vscode: {
    label: "VS Code",
    description: "VS Code’s default editor colors",
    themes: { light: "light-plus", dark: "dark-plus" },
  },
  vitesse: {
    label: "Vitesse",
    description: "High-contrast colors for focused reading",
    themes: { light: "vitesse-light", dark: "vitesse-dark" },
  },
  "one-dark": {
    label: "One Dark",
    description: "Atom-inspired blue and orange contrast",
    themes: { light: "one-light", dark: "one-dark-pro" },
  },
  catppuccin: {
    label: "Catppuccin",
    description: "Soft pastel colors with a warm dark mode",
    themes: { light: "catppuccin-latte", dark: "catppuccin-mocha" },
  },
  solarized: {
    label: "Solarized",
    description: "Low-contrast colors for long sessions",
    themes: { light: "solarized-light", dark: "solarized-dark" },
  },
  gruvbox: {
    label: "Gruvbox",
    description: "Warm retro colors with deep contrast",
    themes: {
      light: "gruvbox-light-medium",
      dark: "gruvbox-dark-medium",
    },
  },
  ayu: {
    label: "Ayu",
    description: "Muted colors tuned for code reading",
    themes: { light: "ayu-light", dark: "ayu-dark" },
  },
} as const;

export type CodeTheme = keyof typeof codeThemeChoices;
export type CodeThemes = (typeof codeThemeChoices)[CodeTheme]["themes"];

export function codeThemeNamesFor(theme: CodeTheme) {
  const themes = codeThemeChoices[theme].themes;
  return [themes.light, themes.dark];
}

export function codeThemeFrom(value: string | null): CodeTheme {
  return value && value in codeThemeChoices ? (value as CodeTheme) : "github";
}

export function enableCodeKeyboardScroll(container: HTMLElement) {
  // Each side of a split diff scrolls independently.
  container.shadowRoot
    ?.querySelectorAll<HTMLElement>("[data-code]")
    .forEach((code) => {
      code.tabIndex = 0;
    });
}

// The syntax palettes assume plain backgrounds. Highlighted edits need
// darker tokens in light mode and lighter tokens on dark word highlights.
const lightChangeContrast = `
[data-line-type^="change-"] span[style*="--diffs-token-light"] {
  color: color-mix(in srgb, var(--diffs-token-light) 80%, black);
}`;

const darkChangeContrast = `
[data-diff-span] span[style*="--diffs-token-dark"] {
  color: color-mix(in srgb, var(--diffs-token-dark) 70%, white);
}`;

export function diffContrast(theme: "light" | "dark") {
  return (
    "[data-no-newline] > span { opacity: 0.8; }" +
    (theme === "light" ? lightChangeContrast : darkChangeContrast)
  );
}

export function enableDiffKeyboard(container: HTMLElement) {
  enableCodeKeyboardScroll(container);
  // Pierre renders clickable divs inside the shadow root for hidden lines.
  container.shadowRoot
    ?.querySelectorAll<HTMLElement>("[data-expand-button]")
    .forEach((button) => {
      if (!button.textContent?.trim()) {
        button.ariaLabel = button.hasAttribute("data-expand-up")
          ? "Show first hidden lines"
          : button.hasAttribute("data-expand-down")
            ? "Show last hidden lines"
            : "Expand unchanged lines";
      }
      button.tabIndex = 0;
      button.onkeydown = (event) => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        button.click();
      };
    });
}

export const diffColors = {
  "--diffs-addition-color-override": "var(--success)",
  "--diffs-deletion-color-override": "var(--destructive)",
  "--diffs-modified-color-override": "var(--info)",
  "--diffs-bg-selection-override": "light-dark(#fde68a, #92400e)",
} as CSSProperties;
