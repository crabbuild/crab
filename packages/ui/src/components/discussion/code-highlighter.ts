import { getHighlighterIfLoaded, getSharedHighlighter } from "@pierre/diffs";
import type { CodeHighlighterPlugin } from "streamdown";
import { codeThemeChoices } from "@/lib/code-theme";

export const code: CodeHighlighterPlugin = {
  // Streamdown names its token-compatible plugin contract "shiki" regardless
  // of backend. Keep its renderer and sanitization; Highlights owns the tokens.
  name: "shiki",
  type: "code-highlighter",
  getSupportedLanguages: () => [],
  supportsLanguage: () => true,
  getThemes: () => {
    const themes = codeThemeChoices.github.themes;
    return [themes.light, themes.dark];
  },
  highlight({ code, language, themes }, callback) {
    const names = themes.map((theme) =>
      typeof theme === "string" ? theme : (theme.name ?? ""),
    );
    const options = {
      lang: language,
      themes: { light: names[0], dark: names[1] },
      cssVariablePrefix: "--shiki-",
    };
    const loaded = getHighlighterIfLoaded({
      theme: { light: names[0], dark: names[1] },
      lang: language,
    });
    if (loaded) return loaded.codeToTokens(code, options);
    void getSharedHighlighter({
      themes: names,
      langs: [language],
      preferredHighlighter: "highlights",
    })
      .then((highlighter) =>
        callback?.(highlighter.codeToTokens(code, options)),
      )
      .catch(() =>
        callback?.({
          tokens: code.split("\n").map((content) => [{ content }]),
        }),
      );
    return null;
  },
};
