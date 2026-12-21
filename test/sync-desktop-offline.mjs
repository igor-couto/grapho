// cargo build && node test/sync-desktop-offline.mjs
// Only the two disposable servers write files. The optional project is input only.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { archiveFiles, dialogueModules } from "./dialogue-fixtures.mjs";
import { bitmap } from "./sync-fixtures.mjs";
import { doc, index, serverPair, until } from "./sync-servers.mjs";

const { exchange } = dialogueModules();
const dialogue = id => doc(id) + "/extension/dialogue";
const fixture = {
  version: 2, entity: "Guide", start: "hello", nodes: [
    { id: "hello", text: "Where to?", position: { x: 10, y: 20 }, choices: [
      { id: "reply", text: "The station.", next: null,
        when: { all: [{ type: "trait", trait: "Traveller", is: true }] },
        effects: [{ type: "remember", owner: "speaker", key: "agreed" }] },
    ] },
  ],
};

async function inputs() {
  const dir = process.env.GRAPHO_DIALOGUE_DIR;
  if (!dir) return exchange.read([new File([JSON.stringify(fixture)], "guide.json")],
    { version: 1, id: "journey", name: "Journey", catalog: { traits: ["Traveller"] } });
  const paths = (await readdir(dir)).filter(f => /\.json$/i.test(f)).sort().map(f => path.join(dir, f));
  if (process.env.GRAPHO_DIALOGUE_PROFILE) paths.push(process.env.GRAPHO_DIALOGUE_PROFILE);
  const files = await Promise.all(paths.map(async p => new File([await readFile(p)], path.basename(p))));
  const bodies = await exchange.read(files);
  for (const body of bodies) {
    assert(!body.draft, "Expected playable input " + body.filename);
    const file = files.find(f => f.name === body.filename);
    assert(file, "Expected unwrapped game JSON for " + body.filename);
    assert.deepEqual(body.data, JSON.parse(await file.text()), body.filename);
  }
  return bodies;
}

async function settled(pc, pi, pair, since) {
  await until("a fresh automatic exchange between the original peers", async () => {
    const [left, right] = await Promise.all([pc.status(pair.id), pi.status(pair.id)]);
    for (const state of [left, right]) {
      assert(state, "Pairing disappeared");
      assert.equal(state.space, pair.space);
      assert.equal(state.paused, false);
      assert.equal(state.conflicts, 0);
      if (state.error) assert.fail(state.error);
      if (state.running || state.pending || state.retry_at) return false;
    }
    assert.equal(left.instance, pair.instance);
    assert.equal(right.instance, pair.remote_instance);
    assert.equal(right.remote_instance, pair.instance);
    assert.equal(left.remote_instance, pair.remote_instance);
    return left.last_success >= since;
  });
}

async function checkpoint(host, id, name) {
  const route = doc(id) + "/history";
  const { token } = await host.api(route);
  await host.api(route, "POST", { action: "save", name, token });
}

async function preview(host, id, name) {
  const route = doc(id) + "/history";
  const { entries, token } = await host.api(route);
  const version = entries.find(v => v.name === name);
  assert(version, "Missing checkpoint " + name);
  return host.api(route + "/" + version.id + "?token=" + encodeURIComponent(token));
}

async function checkDialogues(host, space, expected) {
  const records = await host.api("/api/extensions/dialogue/documents?space=" + space);
  assert.deepEqual(records.map(d => d.id).sort(), [...expected.keys()].sort());
  for (const { id, space_id, title, body } of records) {
    assert.equal(space_id, space);
    assert.deepEqual({ title, body }, expected.get(id), body.filename);
  }
  return records.map(d => d.body);
}

async function checkExport(bodies, expected) {
  const zip = exchange.archive(bodies);
  const files = archiveFiles(Buffer.from(await zip.arrayBuffer()));
  assert.equal(files.size, expected.size);
  for (const { body } of expected.values()) {
    const name = (body.draft ? "drafts/" : "") + body.filename;
    assert.deepEqual(files.get(name), body.data, name);
    assert.equal(JSON.stringify(files.get(name)), JSON.stringify(body.data), name + " field order");
  }
  console.log("PASS game ZIP contains", files.size - 1, "playable dialogues and one separate draft");
}

// Compare the active files on disk, including those untouched during the trip.
async function snapshot(host, folder, space) {
  const { documents } = await index(host.data);
  const files = new Map();
  for (const [id, entry] of Object.entries(documents)) {
    if (entry.space_id !== space || entry.deleted_at) continue;
    const raw = await readFile(path.join(folder, entry.filename), "utf8");
    files.set(id, { title: entry.title, data: entry.filename.endsWith(".json") ? JSON.parse(raw) : raw });
  }
  const visible = (await host.api("/api/documents")).documents.filter(d => d.space_id === space);
  assert.deepEqual(visible.map(d => d.id).sort(), [...files.keys()].sort());
  return files;
}

await serverPair(async (pc, pi, root) => {
  const project = path.join(root, "Project notes");
  await mkdir(project);
  for (let i = 1; i <= 42; i++) await writeFile(path.join(project, "Note " + i + ".md"), "Before " + i + "\n");
  const { spaces } = await pc.api("/api/storage/spaces", "POST",
    { name: "Desktop", folder: project, import_markdown: true });
  const space = spaces[0].id;
  const destination = await pi.addSpace("Phone");
  for (const host of [pc, pi]) await host.api("/api/extensions", "PUT", { boards: true, draw: true, dialogue: true });
  const notes = Object.keys((await index(pc.data)).documents);
  assert.equal(notes.length, 42);
  const [journal, removed] = notes;
  const board = doc(randomUUID()) + "/board";
  const drawing = doc(randomUUID()) + "/drawing";
  const scene = { title: "Plan", version: 19,
    elements: [{ id: randomUUID(), type: "rectangle", start: [1, 2], end: [81, 62] }] };
  await pc.api(board + "?draft=true&space=" + space, "PUT", { markdown: "# Tasks\n\n## Next\n- Review\n\n## Done\n" });
  await pc.api(drawing + "?draft=true&space=" + space, "PUT", scene);
  await pc.api(doc(randomUUID()) + "/drawing?draft=true&space=" + space, "PUT", { ...scene, title: "Map" });
  const expected = new Map();
  async function createDialogue(host, body) {
    const id = randomUUID();
    const record = { title: body.filename.slice(0, -5), body };
    await host.api(dialogue(id) + "?space=" + space, "PUT", record);
    expected.set(id, record);
    return id;
  }
  for (const body of await inputs()) await createDialogue(pc, body);
  const [first] = expected.keys();
  await checkpoint(pc, first, "Before departure");
  const [draft] = await exchange.read([new File([JSON.stringify(fixture)], "unfinished.dialogue-draft")]);
  await createDialogue(pc, draft);
  const privateId = randomUUID();
  await pi.api(doc(privateId) + "/draft", "PUT", { title: "Private", content: "<p>Only here</p>" });
  const { code } = await pi.sync("invite", { space: destination });
  const { status, review } = await pc.sync("preview", { space, code, endpoint: pi.origin });
  const start = Date.now();
  await pc.sync("confirm", { id: status.id, token: review.token });
  // No manual sync request, pause, or new pairing after this point.
  await settled(pc, pi, status, start);
  const before = await snapshot(pc, project, space);
  assert.equal(before.size, 45 + expected.size);
  assert.deepEqual(await snapshot(pi, pi.data, space), before);
  await checkDialogues(pi, space, expected);
  const stale = await pc.api(dialogue(first));
  await pc.stop();
  console.log("PASS paired", before.size, "documents and stopped the desktop");

  // Simulate 30 saves with named checkpoints, without changing either system clock.
  const names = Array.from({ length: 30 }, (_, i) => "Day " + (i + 1));
  for (const name of names) {
    await pi.edit(journal, "Journal " + name);
    await checkpoint(pi, journal, name);
  }
  await pi.api(doc(removed), "DELETE");
  const note = randomUUID();
  await pi.create(space, note, "New on phone", "New idea");
  const src = "data:image/png;base64," + bitmap(3, 2).toString("base64");
  await pi.api(doc(note), "PUT", { file_revision: (await pi.api(doc(note))).file_revision,
    title: "São Paulo", content: '<p>New idea</p><img src="' + src + '">' });
  const words = "/api/spelling/words?space=" + space;
  await pi.api(words, "POST", { word: "Malbork" });
  await pi.api(board, "PUT", { file_revision: (await pi.api(board)).file_revision,
    markdown: "# Tasks\n\n## Next\n\n## Done\n- Review\n" });
  scene.elements[0].end = [195, 86];
  await pi.api(drawing, "PUT", scene);
  const [extra] = await exchange.read([new File([JSON.stringify(fixture)], "departure_gate.json")]);
  await createDialogue(pi, extra);
  const current = await pi.api(dialogue(first));
  const updated = { title: "Revised opening", body: structuredClone(current.body) };
  const opening = updated.body.data.nodes.find(n => n.id === updated.body.data.start);
  opening.text = "Chegamos ao Brasil!";
  await pi.api(dialogue(first), "PUT", { ...updated, file_revision: current.file_revision });
  expected.set(first, updated);
  await pi.stop();
  await pi.start();
  await until("the Pi to rediscover pending work", async () => (await pi.status(status.id))?.pending);
  await checkDialogues(pi, space, expected);
  const away = await snapshot(pi, pi.data, space);
  assert.equal(away.size, before.size + 1);
  const offline = (await index(pc.data)).documents;
  assert.equal(await readFile(path.join(project, offline[journal].filename), "utf8"), before.get(journal).data);
  assert(!offline[note]);
  console.log("PASS Pi restart with the desktop off, pending edits survived");

  async function verify(host) {
    assert.match(await host.text(journal), /Journal Day 30/);
    assert((await host.text(note)).includes(src));
    assert.equal((await host.api(doc(note))).title, "São Paulo");
    assert.deepEqual((await host.api("/api/documents/deleted")).documents.map(d => d.id), [removed]);
    assert.deepEqual(await host.api(words), ["malbork"]);
    assert.match((await host.api(board)).markdown, /## Done\s+- Review/);
    assert.deepEqual((await host.api(drawing + "?scene=true&version=19")).elements, scene.elements);
    const history = await host.history(journal);
    assert.deepEqual(history.map(v => v.name).filter(Boolean).reverse(), names);
    assert.match((await preview(host, journal, "Day 15")).html, /Journal Day 15/);
    assert.deepEqual((await preview(host, first, "Before departure")).body, stale.body);
    return [history, await host.history(first)].map(entries => entries.map(v => v.id));
  }
  const returning = Date.now();
  await pc.start();
  await settled(pc, pi, status, returning);
  assert.deepEqual(await snapshot(pc, project, space), away);
  assert.deepEqual(await verify(pc), await verify(pi));
  assert.match(await pi.text(privateId), /Only here/);
  await assert.rejects(pc.text(privateId), /404/);
  await assert.rejects(pc.api(dialogue(first), "PUT", stale), / 409 /);
  await checkExport(await checkDialogues(pc, space, expected), expected);
  console.log("PASS automatic return, 30 checkpoints, attachments, deletion, board, drawing, dictionary and stale save");

  const reply = Date.now();
  await pc.edit(journal, "Back at the desktop");
  await settled(pc, pi, status, reply);
  assert.match(await pi.text(journal), /Back at the desktop/);
  const final = await snapshot(pc, project, space);
  const versions = async host => Promise.all([journal, first, note].map(async id =>
    (await host.history(id)).map(v => v.id)));
  const history = await versions(pc);
  await pc.stop();
  await pi.stop();
  await pi.start();
  const reboot = Date.now();
  await pc.start();
  await settled(pc, pi, status, reboot);
  for (const host of [pc, pi]) {
    assert.deepEqual(await snapshot(host, host === pc ? project : pi.data, space), final);
    await checkDialogues(host, space, expected);
    assert.deepEqual(await versions(host), history);
    assert.deepEqual((await host.api("/api/documents/deleted")).documents.map(d => d.id), [removed]);
  }
  console.log("PASS automatic desktop reply and clean restart with", final.size, "active documents");

  const restore = Date.now();
  await pc.api(doc(removed) + "/restore", "POST");
  await settled(pc, pi, status, restore);
  final.set(removed, before.get(removed));
  for (const host of [pc, pi]) {
    assert.deepEqual((await host.api("/api/documents/deleted")).documents, []);
    assert.deepEqual(await snapshot(host, host === pc ? project : pi.data, space), final);
    assert((await host.history(removed)).some(v => v.deleted));
  }
  console.log("PASS restored the deleted note on both servers,", final.size, "active documents");
});
