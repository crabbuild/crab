/**
 * Shiki ↔ Monaco integration — all themes bundled eagerly.
 *
 * Bundle themes and languages locally for offline use.
 */
import { createHighlighterCore } from "shiki/core";
import { createJavaScriptRegexEngine } from "shiki/engine/javascript";
import { shikiToMonaco } from "@shikijs/monaco";
import * as monaco from "monaco-editor";
import type { HighlighterCore } from "shiki/core";

// ─── ALL themes (statically imported, bundled into the app) ─────────
const ALL_THEME_IMPORTS = [
  import("@shikijs/themes/github-dark"),
  import("@shikijs/themes/github-light"),
  import("@shikijs/themes/github-dark-default"),
  import("@shikijs/themes/github-dark-dimmed"),
  import("@shikijs/themes/github-dark-high-contrast"),
  import("@shikijs/themes/github-light-default"),
  import("@shikijs/themes/github-light-high-contrast"),
  import("@shikijs/themes/one-dark-pro"),
  import("@shikijs/themes/one-light"),
  import("@shikijs/themes/dracula"),
  import("@shikijs/themes/dracula-soft"),
  import("@shikijs/themes/monokai"),
  import("@shikijs/themes/nord"),
  import("@shikijs/themes/night-owl"),
  import("@shikijs/themes/night-owl-light"),
  import("@shikijs/themes/tokyo-night"),
  import("@shikijs/themes/vitesse-dark"),
  import("@shikijs/themes/vitesse-black"),
  import("@shikijs/themes/vitesse-light"),
  import("@shikijs/themes/catppuccin-mocha"),
  import("@shikijs/themes/catppuccin-macchiato"),
  import("@shikijs/themes/catppuccin-frappe"),
  import("@shikijs/themes/catppuccin-latte"),
  import("@shikijs/themes/rose-pine"),
  import("@shikijs/themes/rose-pine-moon"),
  import("@shikijs/themes/rose-pine-dawn"),
  import("@shikijs/themes/material-theme"),
  import("@shikijs/themes/material-theme-ocean"),
  import("@shikijs/themes/material-theme-palenight"),
  import("@shikijs/themes/material-theme-lighter"),
  import("@shikijs/themes/material-theme-darker"),
  import("@shikijs/themes/solarized-dark"),
  import("@shikijs/themes/solarized-light"),
  import("@shikijs/themes/dark-plus"),
  import("@shikijs/themes/light-plus"),
  import("@shikijs/themes/ayu-dark"),
  import("@shikijs/themes/ayu-light"),
  import("@shikijs/themes/everforest-dark"),
  import("@shikijs/themes/everforest-light"),
  import("@shikijs/themes/gruvbox-dark-medium"),
  import("@shikijs/themes/gruvbox-light-medium"),
  import("@shikijs/themes/poimandres"),
  import("@shikijs/themes/synthwave-84"),
  import("@shikijs/themes/houston"),
  import("@shikijs/themes/kanagawa-wave"),
  import("@shikijs/themes/kanagawa-lotus"),
  import("@shikijs/themes/slack-dark"),
  import("@shikijs/themes/slack-ochin"),
  import("@shikijs/themes/snazzy-light"),
  import("@shikijs/themes/min-dark"),
  import("@shikijs/themes/min-light"),
];

// shikiToMonaco installs providers only for grammars loaded when it runs.
// Loading more afterwards wastes work. Monaco keeps its other tokenizers.
const LANG_IMPORTS = [
  import("@shikijs/langs/javascript"),
  import("@shikijs/langs/typescript"),
  import("@shikijs/langs/tsx"),
  import("@shikijs/langs/json"),
  import("@shikijs/langs/python"),
  import("@shikijs/langs/rust"),
  import("@shikijs/langs/markdown"),
  import("@shikijs/langs/yaml"),
  import("@shikijs/langs/bash"),
  import("@shikijs/langs/toml"),
  import("@shikijs/langs/css"),
  import("@shikijs/langs/html"),
];

// All language IDs we support.
const ALL_LANG_IDS = [
  "javascript", "typescript", "tsx", "json", "python", "rust",
  "markdown", "yaml", "bash", "toml", "css", "html",
  "jsx", "scss", "less", "vue", "svelte", "astro", "jsonc", "xml",
  "graphql", "c", "cpp", "go", "zig", "java", "kotlin", "scala",
  "groovy", "csharp", "fsharp", "ruby", "lua", "php", "perl", "r",
  "julia", "elixir", "erlang", "clojure", "dart", "swift",
  "objective-c", "powershell", "bat", "fish", "latex", "bibtex",
  "dockerfile", "hcl", "nginx", "prisma", "protobuf", "ini",
  "dotenv", "sql", "diff", "makefile", "cmake", "csv", "mermaid",
  "regexp", "shell", "plaintext",
];

let highlighterPromise: Promise<HighlighterCore> | null = null;
let shikiWired = false;

/**
 * Returns true if shikiToMonaco has been called (themes are registered).
 */
export function isShikiWired(): boolean {
  return shikiWired;
}

/**
 * Initialize the Shiki highlighter and wire it into Monaco.
 * All themes are loaded eagerly (bundled). Safe to call multiple times.
 */
export function initShikiMonaco(): Promise<HighlighterCore> {
  if (highlighterPromise) return highlighterPromise;

  highlighterPromise = (async () => {
    const highlighter = await createHighlighterCore({
      themes: ALL_THEME_IMPORTS,
      langs: LANG_IMPORTS,
      engine: createJavaScriptRegexEngine(),
    });

    // Register all language IDs with Monaco.
    for (const id of ALL_LANG_IDS) {
      monaco.languages.register({ id });
    }

    // Wire Shiki into Monaco — all themes are now available.
    shikiToMonaco(highlighter, monaco);
    shikiWired = true;

    return highlighter;
  })();

  return highlighterPromise;
}
