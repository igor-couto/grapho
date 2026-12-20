import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate as tick } from "node:timers/promises";

// Separate module instances model tabs. No network or filesystem fixtures.
test("paired tabs share one stream and preserve edits across activation, events and reconnects", async () => {
  const streams = [], channels = new Set(), requests = [];
  class Channel {
    constructor() { channels.add(this); }
    postMessage(data) {
      for (const other of channels) if (other !== this) other.onmessage?.({ data });
    }
    close() { channels.delete(this); }
  }
  class Stream {
    constructor(path) {
      assert.equal(path, "/api/sync/events");
      streams.push(this);
    }
    send(data) { this.onmessage({ data: JSON.stringify({ status: true, changed: [], ...data }) }); }
    close() { this.closed = true; }
  }
  let queue = Promise.resolve();
  const locks = { request: (_, options, start) => queue = queue.then(start) };
  Object.defineProperty(globalThis, "navigator", { value: { locks }, configurable: true });
  const tab = () => Object.assign(new EventTarget(), { BroadcastChannel: Channel, EventSource: Stream });
  globalThis.window = tab();
  globalThis.EventSource = Stream;
  globalThis.BroadcastChannel = Channel;
  let revision = "saved";
  globalThis.fetch = async path => {
    requests.push(path);
    return Response.json({ revision });
  };
  const storage = await import("../assets/transfer-events.js?storage");
  const editorTab = globalThis.window = tab();
  const editor = await import("../assets/transfer-events.js?editor");
  globalThis.window = tab();
  const library = await import("../assets/transfer-events.js?library");
  let dirty = true, warnings = 0, reloads = 0, listings = 0, statuses = 0;
  const observe = editor.watchTransfers({
    documentId: () => "page", scope: () => "project", revision: () => "saved", busy: () => dirty,
    conflict: () => warnings++, refresh: () => reloads++,
  });
  const list = library.watchTransfers({ refresh: () => listings++ });
  observe(new Response());
  list(new Response());
  await tick();
  assert.deepEqual([streams.length, requests.length], [0, 0]);
  // Existing transfer checks must still distinguish an affected dirty editor
  // from unrelated Spaces and other pages without starting background sync.
  await Promise.all([
    assert.rejects(storage.checkEditors("project", ["page"]), /pending changes/),
    storage.checkEditors("project", ["other"]),
    storage.checkEditors("other", ["page"]),
  ]);
  assert.deepEqual([streams.length, requests.length, listings], [0, 0, 0]);

  storage.watchSync(true, () => statuses++);
  await tick();
  assert.equal(streams.length, 1);
  const stream = streams[0];
  revision = "committed-before-subscription";
  stream.send({});
  await tick();
  assert.deepEqual(requests, ["/api/documents/page/history"]);
  assert.deepEqual([warnings, reloads, listings], [1, 0, 1]);
  stream.send({ changed: ["other"] });
  stream.send({ changed: ["page"] });
  assert.deepEqual([warnings, reloads, listings], [2, 0, 3]);
  dirty = false;
  stream.send({ changed: ["page"] });
  revision = "saved";
  stream.send({ refresh: true });
  await tick();
  assert.deepEqual([warnings, reloads, listings], [2, 1, 5]);
  revision = "newer";
  stream.send({ refresh: true });
  dirty = true; // input while the revision lookup is in flight
  await tick();
  assert.deepEqual([warnings, reloads, listings], [3, 1, 6]);

  // The editor received activation first and owns the lock. Closing it
  // should let exactly one follower subscribe. Disconnect releases the lock
  // without allowing the last waiting tab to reopen the stream.
  editorTab.dispatchEvent(new Event("pagehide"));
  await tick();
  assert.equal(stream.closed, true);
  assert.equal(streams.length, 2);
  streams[1].send({ active: false });
  await queue;
  assert.equal(streams[1].closed, true);
  assert.equal(streams.length, 2);
  assert.equal(editor.syncActive(), false);
  assert.equal(statuses, 7);
});

function independentStreams() {
  const streams = [];
  class Stream {
    static CLOSED = 2;
    constructor() { streams.push(this); }
    send(data) { this.onmessage({ data: JSON.stringify({ status: true, changed: [], ...data }) }); }
    close() { this.closed = true; }
  }
  globalThis.window = Object.assign(new EventTarget(), { EventSource: Stream });
  globalThis.EventSource = Stream;
  return streams;
}

test("paired startup and status updates avoid rereading documents unless a change was missed", async () => {
  const streams = independentStreams();
  const editor = await import("../assets/transfer-events.js?opening");
  const library = await import("../assets/transfer-events.js?listing");
  let checks = 0, listings = 0, reloads = 0, revision = "saved", busy = false;
  globalThis.fetch = async () => {
    checks++;
    return Response.json({ revision: "newer" });
  };
  const observe = editor.watchTransfers({
    documentId: () => "page", revision: () => revision, busy: () => busy,
    refresh: () => reloads++,
  });
  const list = library.watchTransfers({ refresh: () => listings++ });
  const change = "9007199254740992";
  const paired = new Response(null, { headers: { "X-Grapho-Sync": "1", "X-Grapho-Sync-Change": change } });
  observe(paired);
  list(paired);
  for (const stream of streams) {
    stream.send({ change });
    stream.send({});
    stream.send({ active: true });
  }
  await tick();
  assert.deepEqual([streams.length, checks, listings, reloads], [2, 0, 0, 0]);

  // A new leader opened its stream after a change. Tokens must remain
  // distinguishable even beyond Number.MAX_SAFE_INTEGER.
  for (const stream of streams) stream.send({ change: "9007199254740993" });
  await tick();
  assert.deepEqual([checks, listings, reloads], [1, 1, 1]);
  for (const stream of streams) {
    stream.send({ change: "9007199254740994", changed: ["other"] });
    stream.send({ change: "9007199254740994" });
  }
  await tick();
  assert.deepEqual([checks, listings, reloads], [1, 2, 1]);
  // When the stream wins the race against font loading, only a clean
  // editor without a usable revision can safely reload.
  revision = null;
  busy = true;
  streams[0].send({ change: "9007199254740995" });
  assert.equal(reloads, 1);
  busy = false;
  streams[0].send({ change: "9007199254740996" });
  assert.equal(reloads, 2);
  for (const stream of streams) {
    stream.onerror(); // Temporary failure, EventSource owns the retry.
    assert(!stream.closed);
    stream.readyState = EventSource.CLOSED;
    stream.onerror();
    assert(stream.closed);
  }
  await tick();
  assert.deepEqual([streams.length, checks, listings, reloads], [2, 1, 2, 2]);
  assert(!editor.syncActive() && !library.syncActive());
});

test("a delayed reconnect check follows the document and revision that requested it", async () => {
  const streams = independentStreams();
  const checks = [];
  let id = "first", revision = "saved", dirty = false, reloads = 0, warnings = 0;
  globalThis.fetch = path => new Promise(resolve => checks.push({ path, resolve }));
  const editor = await import("../assets/transfer-events.js?reconnect");
  const observe = editor.watchTransfers({
    documentId: () => id, revision: () => revision, busy: () => dirty,
    conflict: () => warnings++, refresh: () => reloads++,
  });
  observe(new Response(null, { headers: { "X-Grapho-Sync": "1" } }));
  const reconnect = () => {
    streams[0].send({ refresh: true });
    const check = checks.shift();
    assert.equal(check.path, "/api/documents/" + id + "/history");
    return check.resolve;
  };

  // The lookup arrived at the server first, but the save response won the race back.
  const beforeSave = reconnect();
  revision = "just-saved";
  dirty = true; // Already typing the next sentence.
  beforeSave(Response.json({ revision: "saved" }));
  await tick();
  assert.deepEqual([warnings, reloads], [0, 0]);

  const previous = reconnect();
  id = "second";
  dirty = false;
  previous(new Response(null, { status: 404 }));
  await tick();
  assert.deepEqual([warnings, reloads], [0, 0]);

  reconnect()(new Response(null, { status: 503 }));
  await tick();
  assert.deepEqual([warnings, reloads], [0, 0]);
  reconnect()(new Response(null, { status: 404 }));
  await tick();
  assert.deepEqual([warnings, reloads], [0, 1]);
  dirty = true;
  reconnect()(Response.json({ revision: "changed-elsewhere" }));
  await tick();
  assert.deepEqual([warnings, reloads], [1, 1]);
});
