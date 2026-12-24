const test = require("node:test");
const assert = require("node:assert/strict");
const greeting = require("../packages/greeting");

test("greets the reader", () => {
  assert.equal(greeting("Crab"), "Hello, Crab");
});

test("runs on the requested Node release", () => {
  assert.equal(process.versions.node.split(".")[0], "22");
});
