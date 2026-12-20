import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInThisContext } from "node:vm";
import { crc32 } from "node:zlib";

// Evaluate the editor's classic scripts together, in their browser order.
const scripts = ["profiles", "rules", "model", "exchange"]
  .map(name => readFileSync(new URL("../assets/dialogue/" + name + ".js", import.meta.url), "utf8"))
  .join("\n");
const [profiles, rules, model, exchange] = runInThisContext(
  "(() => {\n" + scripts + "\nreturn [DialogueProfiles, DialogueRules, DialogueModel, DialogueExchange]; })()"
);
const file = (name, value) => new File(["\uFEFF", JSON.stringify(value)], name);
const profile = {
  version: 1, id: "harbor", name: "Harbor",
  catalog: {
    attributes: ["Wisdom"], traits: ["Seafarer"], items: { compass: { label: "Brass compass" } },
    locations: { dock: "Dock" }, actors: { pilot: "Pilot" },
    modifiers: { Seafarer: { night: { Wisdom: 2 } } },
  },
  simulation: { min: 0, max: 10, items: { compass: 1 },
    presets: [{ name: "After sunset", time: "22:30", traits: ["Seafarer"] }] },
};

function dialogue(item = "compass") {
  return {
    version: 2, entity: "Pilot", start: "hello", nodes: [
      { id: "hello", text: "Where to?", choices: [
        { id: "show", text: "Here.", next: null,
          when: { all: [{ type: "item_count", item, op: ">=", value: 1 }] },
          effects: [{ type: "remember", owner: "speaker", key: "agreed" }] },
      ] },
    ],
  };
}

test("generic rules accept new game vocabulary, profile constraints stay local", () => {
  const data = dialogue("map");
  const reply = data.nodes[0].choices[0];
  reply.when.all.push(
    { type: "attribute", attribute: "Navigation", op: ">", value: 6 },
    { type: "trait", trait: "Quick Study", is: true },
    { type: "location", location: "bridge" },
    { type: "time", from: "18:00", to: "06:00" },
    { type: "memory", owner: "captain", key: "on_board", is: true },
  );
  const ctx = { actor: "pilot", attributes: { Navigation: 7 }, traits: ["Quick Study"],
    items: { map: 1 }, time: "04:30", location: "bridge", story: { memories: { captain: { on_board: true } } } };
  profiles.apply("generic");
  assert.ok(rules.matches(reply.when, ctx));
  assert.ok(rules.apply(reply.effects, ctx));
  assert.equal(ctx.story.memories.pilot.agreed, true);
  assert.equal(model.checks(data).filter(issue => issue.error).length, 0);
  profiles.apply(profile);
  assert.equal(rules.matches(reply.when, ctx), false);
  assert.ok(model.checks(data).some(issue => issue.error));
  assert.match(rules.explain(dialogue().nodes[0].choices[0].when, { items: {} }), /Brass compass/);
  profiles.apply("generic");
  assert.ok(rules.matches(reply.when, ctx));
  assert.ok(!rules.matches({ all: [{ type: "script", code: "ignored" }] }, ctx));
});

test("reject malformed profiles before changing the current catalog", () => {
  profiles.apply(profile);
  for (const catalog of [
    { attributes: [""] }, { traits: ["x", "x"] }, { items: { key: {} } },
    { ...profile.catalog, modifiers: { Seafarer: { night: { Speed: 42 } } } },
    JSON.parse('{"__proto__":{}}'),
  ]) {
    assert.throws(() => profiles.apply({ ...profile, catalog }), /profile field/);
    assert.equal(profiles.current(), profile);
  }
  assert.throws(() => profiles.apply({ ...profile, simulation: { presets: [{ name: "Bad", time: "99:00" }] } }));
  assert.equal(profiles.inherit([{ profile }, { profile: structuredClone(profile) }, { profile: "generic" }]), profile);
  assert.equal(profiles.inherit([{ profile }, { profile: { ...profile, name: "Other" } }]), "generic");
  assert.equal(profiles.inherit([]), "generic");
  assert.equal(profiles.inherit([{ profile: { version: 99 } }]), "generic");
});

test("one imported profile applies to the whole batch and survives reopening the Grapho envelope", async () => {
  profiles.apply("generic");
  const [good, draft] = await exchange.read([
    file("pilot_1.json", dialogue()), file("Second.dialogue-draft", dialogue("chart")),
    file("harbor.profile.json", profile),
  ]);
  assert.deepEqual(good, { version: 1, filename: "pilot_1.json", profile, draft: false, data: dialogue() });
  assert.deepEqual(draft, { version: 1, filename: "Second.json", profile, draft: true, data: dialogue("chart") });
  assert.deepEqual(await exchange.read([file("Renamed.dialogue.json", good)]), [good]);
  const [legacy] = await exchange.read([file("Legacy.dialoguedraft", dialogue())]);
  assert.equal(legacy.draft, true);
  assert.equal(legacy.filename, "Legacy.json");
  await assert.rejects(exchange.read([file("first.profile.json", profile), file("second.json", profile)]), /one game profile/);
  await assert.rejects(exchange.read([file("bad.json", {}), file("harbor.profile.json", profile)]), /bad.json/);
  await assert.rejects(exchange.read([file("first.json", dialogue()), file("FIRST.JSON", dialogue())]), /Duplicate/);
  await assert.rejects(exchange.read([{ name: "large.json", size: 8388609 }]), /8 MiB/);
  assert.equal(profiles.current(), "generic");
});

test("export names stay portable and preserve casing, underscores and Unicode", () => {
  assert.equal(exchange.filename("luz_da_lua"), "luz_da_lua.json");
  assert.equal(exchange.filename("Pôr do Sol.JSON"), "Pôr do Sol.JSON");
  for (const name of ["", ".json", "a..json", "../a", "a\\b", "a ", "Nul", "com².extra", "ConIn$",
    "CON .file", "LPT9", "a\x7f", "ü".repeat(98)]) {
    assert.throws(() => exchange.filename(name), /filename/);
  }
});

test("Space ZIP keeps game JSON, stores unfinished files separately and never overwrites a member", async () => {
  const [good] = await exchange.read([file("pilot_1.json", dialogue())], profile);
  const [draft] = await exchange.read([file("Café.json", dialogue("map"))], profile);
  const [other] = await exchange.read([file("other.json", dialogue("map"))], "generic");
  assert.throws(() => exchange.archive([good, good]), /Duplicate/);
  assert.throws(() => exchange.archive([{ ...good, filename: "../escape.json" }]), /filename/);
  const archive = exchange.archive([good, draft, other]);
  const zip = Buffer.from(await archive.arrayBuffer());
  const end = zip.length - 22;
  assert.equal(zip.readUInt32LE(end), 0x06054b50);
  assert.equal(zip.readUInt16LE(end + 10), 3);
  let directory = zip.readUInt32LE(end + 16);
  for (const [body, name] of [[good, "pilot_1.json"], [draft, "drafts/Café.json"], [other, "other.json"]]) {
    assert.equal(zip.readUInt32LE(directory), 0x02014b50);
    const offset = zip.readUInt32LE(directory + 42);
    assert.equal(zip.readUInt32LE(offset), 0x04034b50);
    assert.equal(zip.readUInt16LE(offset + 6), 0x800);
    const size = zip.readUInt32LE(offset + 18);
    const length = zip.readUInt16LE(offset + 26);
    assert.equal(zip.toString("utf8", offset + 30, offset + 30 + length), name);
    assert.equal(zip.toString("utf8", directory + 46, directory + 46 + length), name);
    const start = offset + 30 + length;
    const bytes = zip.subarray(start, start + size);
    assert.equal(crc32(bytes), zip.readUInt32LE(offset + 14));
    assert.deepEqual(JSON.parse(bytes.toString()), body.data);
    directory += 46 + length;
  }
  assert.equal(directory, end);
  assert.equal(profiles.current(), "generic");
});
