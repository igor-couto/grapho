// cargo build && node test/sync-divergence.mjs
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { bitmap } from "./sync-fixtures.mjs";
import { serverPair, doc, until, index } from "./sync-servers.mjs";

async function change(host, id, data) {
  const { file_revision } = await host.api(doc(id));
  await host.api(doc(id), "PUT", { file_revision, ...data });
}

async function versionChange(host, id, data) {
  const route = doc(id) + "/history";
  const { token } = await host.api(route);
  return host.api(route, "POST", { token, ...data });
}

async function heads(host) {
  const { documents } = await index(host.data);
  const result = {};
  for (const [id, { timeline }] of Object.entries(documents)) {
    const file = path.join(host.data, ".grapho", "history", id, timeline + ".json");
    const { exchange, entries } = JSON.parse(await readFile(file, "utf8"));
    const head = exchange.chain.at(-1);
    assert.equal(head.revision, entries.at(-1).id, "Head points to an old version");
    result[id] = { head: head.id, count: entries.length };
  }
  return result;
}

await serverPair(async (pc, pi, root) => {
  const project = path.join(root, "project");
  const space = await pc.addSpace("Desktop", project);
  const remote = await pi.addSpace("Phone");
  const note = randomUUID(), erased = randomUUID(), changed = randomUUID(), other = randomUUID();
  for (const [id, title] of [[note, "Chapter"], [erased, "Deleted here"], [changed, "Deleted there"], [other, "Parallel"]]) {
    await pc.create(space, id, title, "Before " + title);
  }
  const { code } = await pi.sync("invite", { space: remote });
  const { status, review } = await pc.sync("preview", { space, code, endpoint: pi.origin });
  const control = (action, params = {}) => pc.sync(action, { id: status.id, ...params });
  const refresh = async (action = "now", conflicts = 0, params) => {
    const previous = (await pc.status())?.last_success || 0;
    await control(action, params);
    await until(action + " to finish", async () => {
      const state = await pc.status();
      if (state.error && state.retry_at) assert.fail(action + ": " + state.error);
      if (state.last_success <= previous || state.pending || state.running) return false;
      assert.equal(state.conflicts, conflicts, action + " conflict count");
      assert.equal((await pi.status()).conflicts, conflicts, "Pi conflict count");
      return true;
    });
  };
  await refresh("confirm", 0, { token: review.token });
  // Keep both versions of one note and accept two deletions. The competing
  // edits must remain accessible through history on both devices.
  const png = bitmap(3, 2);
  const src = "data:image/png;base64," + png.toString("base64");
  await control("pause");
  await change(pc, note, { title: "Chapter on desktop", content: "<p>Desktop branch</p>" });
  await change(pi, note, { title: "Chapter on phone", content: "<p>Phone branch</p>" +
    `<p><a href="${pi.origin}/doc/${note}#self">Self</a></p><img src="${src}">` });
  await pc.api(doc(erased), "DELETE");
  await change(pi, erased, { content: "<p>Keep this phone edit in history</p>" });
  await change(pc, changed, { content: "<p>Keep this desktop edit in history</p>" });
  await pi.api(doc(changed), "DELETE");
  await change(pi, other, { content: "<p>Independent phone edit</p>" });
  await refresh("resume", 3);
  assert.match(await pc.text(other), /Independent phone edit/);
  const decisions = { [erased]: "local", [changed]: "incoming", [note]: "both" };
  const partial = (await control("review")).review;
  assert.deepEqual(partial.rows.map(r => r.id).sort(), Object.keys(decisions).sort());
  assert(partial.rows.every(r => r.group === "conflicting"));
  await assert.rejects(control("resolve", { token: partial.token, choices: { [note]: "both" } }), /409/);
  assert.equal(Object.keys((await index(pc.data)).documents).length, 4, "No copies from partial decisions");
  const stale = (await control("review")).review;
  await change(pc, note, { content: "<p>Desktop edited after review</p>" });
  await assert.rejects(control("resolve", { token: stale.token, choices: decisions }), /409/);
  assert.match(await pi.text(note), /Phone branch/);
  assert.match(await pc.text(note), /Desktop edited after review/);
  const current = (await control("review")).review;
  await refresh("resolve", 0, { token: current.token, choices: decisions });
  const ids = Object.keys((await index(pc.data)).documents);
  assert.equal(ids.length, 5);
  const copy = ids.find(id => ![note, erased, changed, other].includes(id));
  for (const host of [pc, pi]) {
    const library = await index(host.data);
    assert.deepEqual(Object.keys(library.documents).sort(), ids.slice().sort());
    assert.deepEqual((await host.api("/api/documents/deleted")).documents.map(d => d.id).sort(), [erased, changed].sort());
    assert.match(await host.text(note), /Desktop edited after review/);
    const branch = await host.text(copy);
    assert.match(branch, /Phone branch/);
    assert(branch.includes("/doc/" + copy + "#self"), "The copy should refer to itself");
    assert(branch.includes(src));
    const [image] = Object.keys(library.documents[copy].images);
    assert(image.startsWith(copy + "-"));
    assert.deepEqual(await readFile(path.join(host === pc ? project : pi.data, image)), png);
  }
  await pi.api(doc(erased) + "/restore", "POST");
  await pc.api(doc(changed) + "/restore", "POST");
  await refresh();
  for (const id of [erased, changed]) {
    assert.equal(await pc.text(id), await pi.text(id));
    const history = doc(id) + "/history";
    for (const host of [pc, pi]) {
      const { entries, token } = await host.api(history);
      assert(!entries[0].deleted && entries[1].deleted);
      const bodies = await Promise.all(entries.map(v => host.api(history + "/" + v.id + "?token=" + encodeURIComponent(token))));
      assert(bodies.some(v => v.html.includes(id === erased ? "phone edit" : "desktop edit")), "Lost a competing edit");
    }
  }
  console.log("PASS mixed conflicts, atomic decisions, attachments, links, delete and restore");

  await control("pause");
  const left = randomUUID(), right = randomUUID(), unique = randomUUID();
  await writeFile(path.join(project, "Unmanaged.md"), "These bytes are not indexed.\n");
  await pc.create(space, left, "Tower", "First");
  await pi.create(space, right, "tower", "Second");
  await pi.create(space, unique, "Unmanaged", "Managed");
  await refresh("resume");
  const names = async (host, expected) => {
    const docs = (await index(host.data)).documents;
    const files = Object.values(docs).map(v => v.filename.toLowerCase());
    assert.equal(new Set(files).size, files.length, "Case-insensitive alias");
    for (const [i, id] of [left, right, unique].entries()) {
      const body = await readFile(path.join(host === pc ? project : pi.data, docs[id].filename), "utf8");
      assert(body.includes(expected[i]), `Wrong contents in ${docs[id].filename}`);
    }
    return [left, right, unique].map(id => docs[id].filename);
  };
  const original = ["First", "Second", "Managed"];
  const pcNames = await names(pc, original), piNames = await names(pi, original);
  assert.notEqual(pcNames[2].toLowerCase(), "unmanaged.md");
  assert.equal(piNames[2], "Unmanaged.md");
  await control("pause");
  const edited = ["First from Pi", "Second from PC", "Managed from PC"];
  await pi.edit(left, edited[0]);
  await pc.edit(right, edited[1]);
  await pc.edit(unique, edited[2]);
  await refresh("resume");
  await refresh();
  assert.deepEqual(await names(pc, edited), pcNames);
  assert.deepEqual(await names(pi, edited), piNames);
  assert.equal(await readFile(path.join(project, "Unmanaged.md"), "utf8"), "These bytes are not indexed.\n");
  console.log("PASS offline same-title creations and pre-existing unrelated files");

  // Automatic siblings have different revision IDs but stand for the same
  // checkpoint. Labels and restores must target the local version on each side.
  await control("pause");
  const before = (await pc.history(other)).length;
  for (const host of [pc, pi]) await host.edit(other, "Same edit on both");
  await refresh("resume");
  const pcVersion = (await pc.history(other))[0].id;
  const piVersion = (await pi.history(other))[0].id;
  for (const host of [pc, pi]) assert.equal((await host.history(other)).length, before + 1);
  await control("pause");
  await versionChange(pc, other, { action: "rename", version: pcVersion, name: "Desktop label" });
  await versionChange(pi, other, { action: "pin", version: piVersion, pinned: true });
  await refresh("resume", 1);
  await pc.stop();
  await pi.stop();
  await pi.start();
  await pc.start();
  await refresh("now", 1);
  const labels = (await control("review")).review;
  assert.equal(labels.rows[0].id, other);
  assert.match(labels.rows[0].reason, /names or pins/);
  await refresh("resolve", 0, { token: labels.token, choices: { [other]: "incoming" } });
  for (const host of [pc, pi]) {
    const entries = await host.history(other);
    assert.equal(entries.length, before + 1);
    assert(entries[0].pinned && !entries[0].name);
  }
  await pi.edit(other, "Different content");
  await refresh();
  const route = doc(other) + "/history";
  const { token } = await pc.api(route);
  const { filename, collision } = await pc.api(route + "/" + pcVersion + "?token=" + encodeURIComponent(token));
  await versionChange(pc, other, { action: "restore", version: pcVersion, filename, collision });
  await refresh();
  for (const [host, version] of [[pc, pcVersion], [pi, piVersion]]) {
    const entries = await host.history(other);
    assert.equal(entries[0].restored_from, version);
    assert.match(await host.text(other), /Same edit on both/);
  }
  console.log("PASS identical edits, label conflict after restart and restore across local IDs");

  // Neither intermediate checkpoint was the tip of an exchange. Both
  // machines must still recognize the deletion when just its name changes.
  await control("pause");
  const leftCount = (await pc.history(left)).length, rightCount = (await pi.history(right)).length;
  for (const host of [pc, pi]) {
    for (const id of [left, right]) {
      await host.api(doc(id), "DELETE");
      await host.api(doc(id) + "/restore", "POST");
    }
    await host.edit(left, host === pc ? "Desktop after restore" : "Phone after restore");
    await host.edit(right, "Same text after restore");
  }
  await refresh("resume", 1);
  const conflict = (await control("review")).review;
  await refresh("resolve", 0, { token: conflict.token, choices: { [left]: "incoming" } });
  const deletion = (await pi.history(left)).find(v => v.deleted);
  const secondDeletion = (await pc.history(right)).find(v => v.deleted);
  await control("pause");
  await versionChange(pi, left, { action: "rename", version: deletion.id, name: "First deletion" });
  await versionChange(pc, right, { action: "pin", version: secondDeletion.id, pinned: true });
  await refresh("resume");
  for (const host of [pc, pi]) {
    const versions = await host.history(left);
    assert.equal(versions.length, leftCount + 4, "Renaming a checkpoint duplicated part of the history");
    assert.equal(versions.find(v => v.deleted).name, "First deletion");
    assert.match(await host.text(left), /Phone after restore/);
    const identical = await host.history(right);
    assert.equal(identical.length, rightCount + 3, "Pinning a checkpoint duplicated part of the history");
    assert(identical.find(v => v.deleted).pinned);
    assert.match(await host.text(right), /Same text after restore/);
  }
  console.log("PASS coalesced intermediate checkpoints survive renaming");

  await control("pause");
  await pc.edit(other, "Keep this change");
  await pi.api(doc(other), "DELETE");
  await pi.api(doc(other) + "/restore", "POST");
  await refresh("resume");
  assert.equal(await pc.text(other), await pi.text(other));
  assert.match(await pc.text(other), /Keep this change/);
  assert((await pc.history(other)).some(v => v.deleted));
  console.log("PASS edit during remote deletion and restore");

  const stable = await heads(pc);
  assert.deepEqual(await heads(pi), stable);
  await refresh();
  await refresh();
  for (const host of [pc, pi]) assert.deepEqual(await heads(host), stable);
  console.log("PASS repeated exchanges leave durable heads and history counts unchanged");
});
