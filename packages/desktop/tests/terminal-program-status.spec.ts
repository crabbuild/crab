import { programStatus } from "../src/lib/terminal-program-status";
import { readFileSync } from "node:fs";
import { Ghostty, HeadlessTerminal } from "@aurigax-ai/ghostty-web";
import { expect, it } from "vitest";

it("receives a split program status through the bundled terminal engine", () => {
  const bytes = readFileSync(require.resolve("@aurigax-ai/ghostty-web/ghostty-vt.wasm"));
  const ghostty = new Ghostty(new WebAssembly.Instance(new WebAssembly.Module(bytes)));
  const term = new HeadlessTerminal({ ghostty });
  const reports: string[] = [];
  try {
    term.wasmTerm?.onUnknownOsc(value => reports.push(value));
    term.write("\x1b]7501;state=blo");
    term.write("cked:app=test\x1b\\");
    expect(reports).toEqual(["7501;state=blocked:app=test"]);
  } finally { term.dispose(); }
});

it("keeps blocked workers visible and clears only the requested subtree", () => {
  const updates: Array<string | undefined> = [];
  const status = programStatus(state => updates.push(state), () => {});
  status.report("7501;state=working:id=build");
  status.report("7501;id=build/test:state=blocked");
  status.report("7501;state=done:id=builder");
  status.report("7501;state=clear:id=build");
  status.prompt();
  status.report("7501;state=clear");
  expect(updates).toEqual(["working", "blocked", "done", undefined]);
});

it("expires running reports at the next prompt without discarding failures", () => {
  const updates: Array<string | undefined> = [];
  const status = programStatus(state => updates.push(state), () => {});
  status.report("7501;state=error");
  status.report("7501;state=blocked:id=worker");
  status.prompt();
  expect(updates).toEqual(["error", "blocked", "error"]);
});

it("ignores invalid, oversized and unrelated reports", () => {
  const updates: Array<string | undefined> = [];
  const status = programStatus(state => updates.push(state), () => {});
  for (const report of ["7;state=working", "7501;state=unknown", "7501;state=working:id=x//y",
    "7501;state=working:msg=Cg==", "7501;state=done:title=A", "7501;state=working:app=" + "a".repeat(33)]) {
    status.report(report);
  }
  expect(updates).toEqual([]);
});

it("replies to detection without echoing report content", () => {
  const replies: string[] = [];
  const status = programStatus(() => {}, reply => replies.push(reply));
  status.report("7501;?");
  status.report("7501;?:app=test");
  expect(replies).toEqual(["\x1b]7501;?:states=idle,working,done,blocked,error\x1b\\"]);
});

it("uses the highest priority program's bounded detail and rejects direction overrides", () => {
  const updates: unknown[] = [];
  const status = programStatus((state, detail) => updates.push([state, detail]), () => {});
  const encode = (text: string) => Buffer.from(text).toString("base64");
  status.report("7501;state=working:msg=" + encode("test".repeat(50)));
  status.report("7501;state=blocked:id=input:title=" + encode("Permission needed"));
  status.report("7501;state=blocked:id=input:msg=" + encode("wrong\u202edirection"));
  status.report("7501;state=clear:id=input");
  expect(updates).toEqual([["working", "test".repeat(24)], ["blocked", "Permission needed"], ["working", "test".repeat(24)]]);
});
