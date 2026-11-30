import { describe, expect, it } from "vitest";
import { getSharedHighlighter } from "@pierre/diffs";
import {
  codeThemeChoices,
  codeThemeFrom,
  codeThemeNamesFor,
} from "./code-theme";

describe("code themes", () => {
  it.each(Object.keys(codeThemeChoices) as (keyof typeof codeThemeChoices)[])(
    "highlights TypeScript with both %s palettes through the shared backend",
    async (choice) => {
      const names = codeThemeNamesFor(choice);
      const highlighter = await getSharedHighlighter({
        themes: names,
        langs: ["typescript"],
        preferredHighlighter: "highlights",
      });
      expect(highlighter.name).toBe("highlights");
      for (const theme of names) {
        const source = 'const name = "Crab";';
        const { tokens } = highlighter.codeToTokens(source, {
          lang: "typescript",
          theme,
        });
        expect(tokens[0].map((token) => token.content).join("")).toBe(source);
        expect(
          new Set(tokens[0].map((token) => token.color)).size,
        ).toBeGreaterThan(1);
      }
    },
  );

  it("falls back to GitHub for an unknown persisted value", () => {
    expect(codeThemeFrom("missing-theme")).toBe("github");
  });
});
