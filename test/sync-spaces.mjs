// cargo build && node test/sync-spaces.mjs
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdir, readFile, readdir, rename, writeFile } from "node:fs/promises";
import path from "node:path";
import { bitmap } from "./sync-fixtures.mjs";
import { doc, index, serverPair, until } from "./sync-servers.mjs";

const words = space => "/api/spelling/words?space=" + space;
const addWord = (host, space, word) => host.api(words(space), "POST", { word });

async function preview(pc, pi, space, destination) {
  const { code } = await pi.sync("invite", { space: destination });
  return pc.sync("preview", { space, code, endpoint: pi.origin });
}

async function exchange(pc, id, action = "now", params = {}) {
  const previous = (await pc.status(id))?.last_success || 0;
  await pc.sync(action, { id, ...params });
  return until(action + " for pair " + id, async () => {
    const state = await pc.status(id);
    if (state.retry_at && !state.running) assert.fail(JSON.stringify(state));
    if (state.running || state.pending || state.last_success <= previous) return false;
    assert.equal(state.error, null);
    assert.equal(state.conflicts, 0);
    return state;
  });
}

async function pair(pc, pi, space, destination) {
  const { status, review } = await preview(pc, pi, space, destination);
  const connected = await exchange(pc, status.id, "confirm", { token: review.token });
  assert.equal(connected.space, connected.remote_space);
  assert.equal((await pi.status(status.id)).space, connected.space);
  return connected;
}

await serverPair(async (pc, pi, root) => {
  // The only data on the receiver is a scoped spelling dictionary. Its
  // identity must win over the empty folder without replacing either name.
  const folder = path.join(root, "Glossary");
  const empty = await pc.addSpace("Local terms", folder);
  const terms = await pi.addSpace("Phone terms");
  await addWord(pc, "general", "Desktoponly");
  await addWord(pi, "general", "Phoneonly");
  await addWord(pi, terms, "Malbork");
  const glossary = await pair(pc, pi, empty, terms);
  assert.equal(glossary.space, terms);
  const local = (await index(pc.data)).spaces;
  assert(!local[empty]);
  assert.equal(local[terms].name, "Local terms");
  assert.equal(local[terms].folder, folder);
  assert.equal((await index(pi.data)).spaces[terms].name, "Phone terms");
  assert.deepEqual(await pc.api(words(terms)), ["malbork"]);
  await pc.sync("pause", { id: glossary.id });
  await addWord(pc, terms, "Biblioteca");
  await addWord(pi, terms, "BIBLIOTECA");
  await addWord(pi, terms, "Portão");
  await exchange(pc, glossary.id, "resume");
  for (const host of [pc, pi]) {
    assert.deepEqual(await host.api(words(terms)), ["biblioteca", "malbork", "portão"]);
  }
  assert.deepEqual(await pc.api(words("general")), ["desktoponly"]);
  assert.deepEqual(await pi.api(words("general")), ["phoneonly"]);

  // Unrelated populated dictionaries are not two empty Spaces.
  const extra = await pc.addSpace("Other");
  const occupied = await pi.addSpace("Other");
  await addWord(pc, extra, "Private");
  await addWord(pi, occupied, "Separate");
  await assert.rejects(preview(pc, pi, extra, occupied), /empty destination/);
  assert.deepEqual(await pc.api(words(extra)), ["private"]);
  assert.deepEqual(await pi.api(words(occupied)), ["separate"]);
  for (const host of [pc, pi]) assert.deepEqual((await host.api("/api/sync")).map(p => p.id), [glossary.id]);
  console.log("PASS dictionary-only adoption, union and scope isolation");
});

await serverPair(async (pc, pi, root) => {
  const project = path.join(root, "Project notes");
  const detached = path.join(root, "offline");
  const nested = "not in this Space";
  await mkdir(path.join(project, nested), { recursive: true });
  await writeFile(path.join(project, nested, "Private.md"), "private");
  await writeFile(path.join(project, "unrelated.txt"), "keep");
  const files = new Map();
  for (let i = 0; i < 43; i++) {
    const name = "Pátio " + i + ".md";
    const bytes = Buffer.from((i === 0 ? "\uFEFF" : "") + "# Pátio " + i + "\r\n\r\n卷 🏰  \r\n");
    await writeFile(path.join(project, name), bytes);
    files.set(name, bytes);
  }
  const { spaces } = await pc.api("/api/storage/spaces", "POST", {
    name: "Desktop", folder: project, import_markdown: true,
  });
  const space = spaces[0].id;
  const board = randomUUID(), drawing = randomUUID(), privateId = randomUUID();
  await pc.api(doc(board) + "/board?draft=true&space=" + space, "PUT", {
    markdown: "# Tasks\n\n## Next\n- Review\n\n## Done\n",
  });
  await pc.api(doc(drawing) + "/drawing?draft=true&space=" + space, "PUT", {
    title: "Plan", version: 19, elements: [{ id: randomUUID(), type: "rectangle", start: [-10, 0], end: [20, 50] }],
  });
  const local = (await index(pc.data)).documents;
  assert.equal(Object.keys(local).length, 45);
  // A General document already owns the same filename in the Pi's folder.
  await pi.api(doc(privateId) + "/draft", "PUT", { title: "Pátio 0", content: "<p>Private</p>" });
  const { id } = await pair(pc, pi, space, await pi.addSpace("Phone"));
  const remote = (await index(pi.data)).documents;
  assert.equal(Object.keys(remote).length, 46);
  assert.match(await pi.text(privateId), /Private/);
  await assert.rejects(pc.text(privateId), /404/);
  const byFile = new Map();
  for (const [key, entry] of Object.entries(local)) {
    byFile.set(entry.filename, key);
    assert.equal(remote[key].space_id, space);
    assert.equal(remote[key].title, entry.title);
    const original = await readFile(path.join(project, entry.filename));
    if (files.has(entry.filename)) assert.deepEqual(original, files.get(entry.filename));
    const copy = await readFile(path.join(pi.data, remote[key].filename));
    if (key === drawing) assert.deepEqual(JSON.parse(copy), JSON.parse(original));
    else assert.deepEqual(copy, original);
  }
  const colliding = byFile.get("Pátio 0.md");
  assert.notEqual(remote[colliding].filename, remote[privateId].filename);
  const other = await pc.addSpace("Journal");
  const diary = randomUUID();
  await pc.create(other, diary, "Pátio 0", "First");
  const second = await pair(pc, pi, other, await pi.addSpace("Journal"));
  assert.equal((await pc.api("/api/sync")).length, 2);

  // Lose the entire folder during an incoming change. A second pair
  // must still make progress while the first cannot read a single file.
  await rename(project, detached);
  await pi.edit(colliding, "Phone edit");
  await pc.sync("now", { id });
  await until("offline folder error", async () => (await pc.status(id)).retry_at);
  await assert.rejects(readdir(project), { code: "ENOENT" });
  await pi.edit(diary, "Second");
  await exchange(pc, second.id);
  assert.match(await pc.text(diary), /Second/);
  assert.deepEqual(await readFile(path.join(detached, "Pátio 0.md")), files.get("Pátio 0.md"));
  await pc.sync("pause", { id });
  await rename(detached, project);
  await writeFile(path.join(project, "Pátio 1.md"), "Offline edit");
  await Promise.all([pc.stop(), pi.stop()]);
  await pi.start();
  await pc.start();
  assert.equal((await pc.status(id)).paused, true);
  await pc.edit(diary, "Third");
  await exchange(pc, second.id);
  assert.match(await pi.text(diary), /Third/);
  assert.doesNotMatch(await pc.text(colliding), /Phone edit/);
  await exchange(pc, id, "resume");
  assert.match(await pc.text(colliding), /Phone edit/);
  assert.match(await pi.text(byFile.get("Pátio 1.md")), /Offline edit/);
  assert.equal((await index(pi.data)).documents[colliding].filename, remote[colliding].filename);
  assert.match(await pi.text(privateId), /Private/);
  assert.equal(await readFile(path.join(project, nested, "Private.md"), "utf8"), "private");
  assert.equal(await readFile(path.join(project, "unrelated.txt"), "utf8"), "keep");

  await pc.sync("disconnect", { id });
  await pi.edit(colliding, "After disconnect");
  await pi.edit(diary, "Fourth");
  await exchange(pc, second.id);
  assert.match(await pc.text(diary), /Fourth/);
  assert.match(await pc.text(colliding), /Phone edit/);
  for (const host of [pc, pi]) assert.deepEqual((await host.api("/api/sync")).map(p => p.id), [second.id]);
  console.log("PASS 45-document seed, colliding names, unavailable folder, two pairs, restart and disconnect");
});

await serverPair(async (pc, pi) => {
  const space = await pc.addSpace("Sketches");
  const note = randomUUID();
  await pc.create(space, note, "Legend", "Before");
  const { id } = await pair(pc, pi, space, await pi.addSpace("Plans"));
  const limit = (host, limit_mib) => host.api("/api/storage/drawing-limit", "PUT", { limit_mib });
  let before = "Before";
  // Both the push and the pull must enforce the destination's limit on
  // reconstructed drawings, including when part of a larger batch.
  for (const [source, destination, next] of [[pc, pi, "Desktop"], [pi, pc, "Phone"]]) {
    await pc.sync("pause", { id });
    const previous = (await pc.status(id)).last_success;
    await limit(destination, 1);
    await source.edit(note, next);
    const drawing = randomUUID();
    const route = doc(drawing) + "/drawing";
    const src = "data:image/png;base64," + bitmap(512, 512).toString("base64");
    const image = { id: randomUUID(), type: "image", start: [0, 0], end: [512, 512], src };
    await source.api(route + "?draft=true&space=" + space, "PUT", { title: next, version: 19, elements: [image] });
    await pc.sync("resume", { id });
    await until("rejected drawing", async () => {
      const state = await pc.status(id);
      assert.equal(state.last_success, previous, "An oversized drawing was acknowledged");
      if (!state.retry_at || state.running) return false;
      assert.match(state.error, /limit/i);
      return true;
    });
    await pc.sync("pause", { id });
    assert((await destination.text(note)).includes(before), "Partial batch applied");
    assert(!(await index(destination.data)).documents[drawing]);
    await limit(destination, null);
    await exchange(pc, id, "resume");
    const scene = await destination.api(route + "?scene=true&version=19");
    assert(scene.elements[0].src === src, "Image changed on retry");
    assert((await destination.text(note)).includes(next));
    for (const key of [drawing, note]) {
      assert.deepEqual((await pc.history(key)).map(v => v.id), (await pi.history(key)).map(v => v.id));
    }
    before = next;
  }
  console.log("PASS drawing size limits in both directions, atomic rejection and clean retries");
});
