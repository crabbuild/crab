import { expect, it } from "vitest";
import type { Terminal } from "@aurigax-ai/ghostty-web";
import { applyFontConfig, DEFAULT_FONT_CONFIG } from "../src/lib/terminal-font";

it("updates Ghostty font metrics and ligature settings on an open terminal", () => {
  const terminal = { options: {}, element: { style: {} } } as unknown as Terminal;
  applyFontConfig(terminal, { ...DEFAULT_FONT_CONFIG, fontFamily: "Mono Test", fontSize: 19, ligatures: false });
  expect(terminal.options.fontFamily).toContain("Mono Test");
  expect(terminal.options.fontSize).toBe(19);
  expect(terminal.element?.style.fontFeatureSettings).toContain('"liga" 0');
});
