import test from "node:test";
import assert from "node:assert/strict";
import { boardLines, wordDiff } from "../assets/history.js";

test("a comparison reads from the old words to the current ones", () => {
  const before = "A quick fox\nagain.";
  const after = "A red fox\nagain!";
  const parts = wordDiff(before, after);
  const omit = kind => parts.filter(item => item.kind !== kind).map(item => item.text).join("");
  assert.equal(omit("ins"), before);
  assert.equal(omit("del"), after);
  assert.ok(parts.some(p => p.kind === "ins" && p.text === "red"));
  assert.ok(parts.some(p => p.kind === "del" && p.text === "quick"));
});

test("large or image-rich Markdown compares without leaking inline data", () => {
  const image = "data:image/png;base64," + "A".repeat(1024);
  const parts = wordDiff("old ".repeat(6000), "new ".repeat(6000) + "![](" + image + ")");
  assert.ok(parts.some(p => p.kind === "del"));
  assert.ok(parts.some(p => p.kind === "ins"));
  assert.ok(!JSON.stringify(parts).includes("base64"));
});

test("board comparisons identify reordered cards and moves between columns", () => {
  const before = boardLines("# Plan\n## Ready\n- One\n- Two\n## Done");
  const after = boardLines("# Plan\n## Ready\n- Two\n## Done\n- One");
  assert.ok(before.some(line => /Ready .*Card 1 .* One/.test(line)));
  assert.ok(after.some(line => /Done .*Card 1 .* One/.test(line)));
  assert.ok(after.some(line => /Ready .*Card 1 .* Two/.test(line)));
});
