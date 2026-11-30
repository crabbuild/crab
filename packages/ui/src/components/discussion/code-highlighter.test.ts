import { expect, it } from "vitest";
import type { HighlightResult } from "streamdown";
import { code } from "./code-highlighter";

it("provides Streamdown dual-theme tokens without changing untrusted source text", async () => {
  const source = 'const html = "<script>alert(1)</script>";';
  const result = await new Promise<HighlightResult>((resolve) => {
    const ready = code.highlight(
      {
        code: source,
        language: "typescript",
        themes: ["github-light-default", "github-dark-default"],
      },
      resolve,
    );
    if (ready) resolve(ready);
  });
  expect(result.tokens[0].map((token) => token.content).join("")).toBe(source);
  expect(
    result.tokens[0].some((token) => token.htmlStyle?.["--shiki-dark"]),
  ).toBe(true);
});
