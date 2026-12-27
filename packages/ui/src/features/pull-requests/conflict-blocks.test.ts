import { expect, test } from "vitest";
import { conflictBlocks } from "./conflict-blocks";

const block = "<<<<<<< PR head\nlocal\n=======\nremote\n>>>>>>> Base branch";

test.each([
  "<<<<<<<",
  "   >>>>>>>  ",
  "||||||| ancestor",
  "=======\t",
  "<<<<<<< PR head\n",
  block + "\n=======",
  block.replace("local", block),
])("rejects incomplete or nested markers %s", (text) => {
  expect(conflictBlocks(text)).toMatchObject({
    blocks: [],
    incomplete: true,
    first: 0,
  });
});
test("ordinary punctuation stays in the document", () => {
  expect(
    conflictBlocks("========\n>>>>>>>value\ntext <<<<<<< PR head\n"),
  ).toEqual({ blocks: [], incomplete: false, first: undefined });
});
test("empty sides and adjacent blocks preserve the surrounding text", () => {
  const text =
    "🍎\n" +
    block.replace("local\n", "") +
    "\n" +
    block.replace("remote\n", "");
  const { blocks } = conflictBlocks(text);
  expect(
    blocks.map(({ start, middle, end }) => [
      text.slice(start.after, middle.from),
      text.slice(middle.after, end.from),
      end.after,
    ]),
  ).toEqual([
    ["", "remote\n", blocks[1].start.from],
    ["local\n", "", text.length],
  ]);
});
