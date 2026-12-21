import assert from "node:assert/strict";
import { test } from "node:test";

test("extension requests time out, then recover without caching a failed load", async (t) => {
  globalThis.window = new EventTarget();
  t.after(() => { delete globalThis.window; });
  const timeout = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (callback, delay, ...args) => timeout(callback, delay === 15000 ? 5 : delay, ...args));

  const manifest = [{ id: "dialogue", api_version: 1, document_type: "dialogue", new_url: "/dialogue/new" }];
  let stall = true;
  let requests = 0;
  t.mock.method(globalThis, "fetch", async (url, options) => {
    requests++;
    if (stall) {
      await new Promise((resolve, reject) => {
        options.signal.addEventListener("abort", () => reject(new DOMException("Aborted", "AbortError")), { once: true });
      });
    }
    return Response.json(url.endsWith("/manifest") ? manifest : { dialogue: true });
  });
  await import("../assets/extension-host.js");
  const { loadExtensionManifest, loadExtensions, refreshExtensions, extensionEnabled } = await import("../assets/extensions.js");
  const pending = loadExtensions();
  assert.equal(pending, refreshExtensions());
  const manifestResult = assert.rejects(loadExtensionManifest(), { name: "AbortError" });
  assert.equal(await pending, false);
  await manifestResult;
  assert.equal(requests, 2);
  assert.equal(extensionEnabled("dialogue"), false);

  stall = false;
  assert.equal(await loadExtensions(), true);
  assert.deepEqual(await loadExtensionManifest(), manifest);
  assert.equal(extensionEnabled("dialogue"), true);
  assert.equal(requests, 4);
  assert.equal(await loadExtensions(), true);
  assert.equal(requests, 4, "successful switch loads are cached");

  stall = true;
  assert.equal(await refreshExtensions(), false);
  assert.equal(extensionEnabled("dialogue"), true, "failed refresh preserves the last good answer");
});
