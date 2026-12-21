import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInThisContext } from "node:vm";

// Evaluate the editor's classic scripts together, in their browser order.
export function dialogueModules() {
  const scripts = ["profiles", "rules", "model", "exchange"]
    .map(name => readFileSync(new URL("../assets/dialogue/" + name + ".js", import.meta.url), "utf8"))
    .join("\n");
  const [profiles, rules, model, exchange] = runInThisContext(
    "(() => {\n" + scripts + "\nreturn [DialogueProfiles, DialogueRules, DialogueModel, DialogueExchange]; })()"
  );
  return { profiles, rules, model, exchange };
}

// The exporter writes uncompressed UTF-8 ZIP entries. Walk the downloaded
// file's records directly, independently of the browser exporter.
export function archiveFiles(bytes) {
  const files = new Map();
  let i = 0;
  while (bytes.readUInt32LE(i) === 0x04034b50) {
    assert.equal(bytes.readUInt16LE(i + 8), 0);
    const length = bytes.readUInt32LE(i + 18);
    const endName = i + 30 + bytes.readUInt16LE(i + 26);
    const name = bytes.toString("utf8", i + 30, endName);
    assert.ok(!files.has(name), name);
    i = endName + bytes.readUInt16LE(i + 28);
    if (name.endsWith(".json")) files.set(name, JSON.parse(bytes.toString("utf8", i, i + length)));
    i += length;
  }
  assert.equal(bytes.readUInt32LE(i), 0x02014b50);
  return files;
}
