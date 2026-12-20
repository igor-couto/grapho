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
  globalThis.window = Object.assign(new EventTarget(), { BroadcastChannel: Channel, EventSource: Stream });
  globalThis.EventSource = Stream;
  globalThis.BroadcastChannel = Channel;
  let revision = "saved";
  globalThis.fetch = async path => {
    requests.push(path);
    return Response.json({ revision });
  };
  const storage = await import("../assets/transfer-events.js?storage");
  const editor = await import("../assets/transfer-events.js?editor");
  const library = await import("../assets/transfer-events.js?library");
  let dirty = true, warnings = 0, reloads = 0, listings = 0, statuses = 0;
  const observe = editor.watchTransfers({
    documentId: () => "page", revision: () => "saved", busy: () => dirty,
    conflict: () => warnings++, refresh: () => reloads++,
  });
  const list = library.watchTransfers({ refresh: () => listings++ });
  observe(new Response());
  list(new Response());
  await tick();
  assert.deepEqual([streams.length, requests.length], [0, 0]);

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
  stream.send({ active: false });
  await queue;
  assert.equal(stream.closed, true);
  assert.equal(streams.length, 1);
  assert.equal(editor.syncActive(), false);
  assert.equal(statuses, 7);
});
