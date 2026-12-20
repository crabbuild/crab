import { expect, it, vi } from "vitest";
import type { Terminal } from "@aurigax-ai/ghostty-web";
import { applyFontConfig, DEFAULT_FONT_CONFIG } from "../src/lib/terminal-font";

it("updates Ghostty font metrics and ligature settings on an open terminal", () => {
  const terminal = { options: {}, element: { style: {} } } as unknown as Terminal;
  applyFontConfig(terminal, { ...DEFAULT_FONT_CONFIG, fontFamily: "Mono Test", fontSize: 19, ligatures: false });
  expect(terminal.options.fontFamily).toContain("Mono Test");
  expect(terminal.options.fontSize).toBe(19);
  expect(terminal.element?.style.fontFeatureSettings).toContain('"liga" 0');
});

it("spaces cells from the measured width without accumulating across font changes", () => {
  const renderer = {
    metrics: { width: 8 },
    remeasureFont() { this.metrics.width = 8; },
    fontChanged: vi.fn(),
    resize: vi.fn(),
  };
  const terminal = { options: {}, renderer } as unknown as Terminal;
  vi.stubGlobal("window", { devicePixelRatio: 2 });
  try {
    for (const spacing of [1.5, 1.5, -1, 0]) {
      applyFontConfig(terminal, { ...DEFAULT_FONT_CONFIG, letterSpacing: spacing });
      expect(renderer.metrics.width).toBe(8 + spacing);
    }
  } finally { vi.unstubAllGlobals(); }
});
