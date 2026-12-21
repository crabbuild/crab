import { expect, it } from "vitest";
import { sourceError } from "./annotation";

it("reads an escaped error location and message once", () => {
  expect(
    sourceError(
      "::error file=./lib/a%2Cb.rs,line=32,col=4,title=Build::expected%0A%250A",
    ),
  ).toEqual({
    file: "lib/a,b.rs",
    line: "32",
    col: "4",
    title: "Build",
    message: "expected\n%0A",
  });
});
it.each([
  "file=../x,line=1",
  "file=/tmp/x,line=1",
  "file=//x,line=1",
  "file=lib,line=0",
  "file=lib,line=1,line=2",
  "file=lib,line=1,col=-5",
  "file=lib",
  "file=https%3A//example.org,line=1",
])("rejects unsafe or ambiguous location %s", (args) => {
  expect(sourceError("::error " + args + "::text")).toBeUndefined();
});
