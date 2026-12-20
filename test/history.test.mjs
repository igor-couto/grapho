import test from "node:test";
import assert from "node:assert/strict";
import { boardLines, dialogueSections, wordDiff } from "../assets/history.js";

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

test("dialogue comparisons follow node IDs and separate text from rule and layout changes", () => {
  const body = {
    version: 1, profile: "generic", filename: "ada.json", draft: true,
    data: { version: 2, entity: "Ada", start: "hello", nodes: [
      { id: "hello", text: "Hello!", position: { x: 50, y: 0 },
        variants: [{ text: "Evening!", when: { all: [] } }],
        choices: [{ id: "answer", text: "Hi!", next: "bye", effects: [{ type: "remember", key: "said_hi" }] }] },
      { id: "bye", text: "Goodbye.", choices: [{ text: "Bye!", next: null }] },
    ] },
  };
  const before = dialogueSections(body);
  assert.match(before.get(null).details, /ada\.json/);
  assert.match(before.get("hello").text, /Evening!/);
  assert.match(before.get("hello").text, /Hi! → bye/);
  assert.match(before.get("bye").text, /Bye! → End/);
  const first = body.data.nodes[0];
  body.data.nodes.reverse();
  first.choices[0].effects[0].key = "greeted";
  const after = dialogueSections(body);
  assert.deepEqual(before.get("bye"), after.get("bye"));
  assert.equal(before.get("hello").text, after.get("hello").text);
  assert.match(after.get("hello").details, /greeted/);
  assert.notEqual(before.get("hello").details, after.get("hello").details);
  first.position.x++;
  assert.notEqual(after.get("hello").details, dialogueSections(body).get("hello").details);
});
