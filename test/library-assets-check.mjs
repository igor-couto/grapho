// cargo build && node test/app-check.mjs --library-assets
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";

export async function checkLibraryAssets({ cdp, base, evaluate, waitForExpression }) {
  const js = expression => evaluate(cdp, expression);
  const wait = async expression => assert.ok(await waitForExpression(cdp, expression, 10000), expression);
  const api = async (url, method, data) => {
    const response = await fetch(base + url, {
      method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(data),
    });
    assert.ok(response.ok, `${url}: ${response.status} ${await response.clone().text()}`);
    return response.json();
  };
  await api("/api/extensions", "PUT", { boards: true, draw: true, dialogue: true });
  const doc = await api("/api/documents", "POST");
  await api(`/api/documents/${doc.id}`, "PUT", { title: "Notes", content: "<p>Text</p>" });
  await api(`/api/documents/${randomUUID()}/board?draft=true`, "PUT", { markdown: "# Board\n\n## Tasks\n- Review\n" });
  await api(`/api/documents/${randomUUID()}/drawing?draft=true`, "PUT", { title: "Drawing", version: 19, elements: [{ id: randomUUID(), type: "rectangle", start: [0, 0], end: [100, 100] }] });
  await api(`/api/documents/${randomUUID()}/extension/dialogue`, "PUT", { title: "Dialogue", body: {
    version: 1, filename: "fixture.json", draft: false,
    profile: { version: 1, id: "fixture", name: "Fixture", catalog: {} },
    data: { version: 2, entity: "Guide", start: "hello", nodes: [{ id: "hello", text: "Hello", choices: [] }] },
  } });

  // Make old, unversioned assets unavailable, just as a stale proxy cache can
  // be incompatible with newer HTML. Every dependency must use the new path.
  await cdp.send("Network.enable");
  await cdp.send("Network.setBlockedURLs", { urls: ["*/assets/home.js", "*/assets/app.css", "*/assets/extensions.js", "*/assets/extension-host.js", "*/assets/transfer-events.js"] });
  await cdp.send("Page.reload");
  await wait(`document.querySelectorAll('.documents.is-list .document-card:not(.document-card-skeleton)').length === 4 && document.querySelectorAll('#extensionOptions input:checked').length === 3`);
  await js("document.fonts.ready");
  const resources = await js(`performance.getEntriesByType('resource').map(e => new URL(e.name).pathname).filter(p => p.startsWith('/assets/'))`);
  const prefix = resources.find(p => p.endsWith('/home.js')).replace(/home\.js$/, "");
  assert.match(prefix, /^\/assets\/v-[0-9a-f]{16}\/$/);
  assert.ok(resources.every(p => p.startsWith(prefix)), resources.join("\n"));
  assert.ok(resources.includes(prefix + "extensions.js"));
  assert.ok(resources.includes(prefix + "app.css"));
  assert.ok(resources.includes(prefix + "fonts/inter-latin.woff2"));

  const expected = ["board-glyph-icon", "dialogue-glyph-icon", "document-glyph-icon", "drawing-glyph-icon"];
  for (const width of [1280, 390]) {
    await cdp.send("Emulation.setDeviceMetricsOverride", { width, height: 900, deviceScaleFactor: 1, mobile: width === 390 });
    const icons = await js(`Array.from(document.querySelectorAll('.document-card .document-glyph'), glyph =>
      Array.from(glyph.querySelectorAll('svg')).filter(svg => svg.getBoundingClientRect().width > 0).map(svg => svg.getAttribute('class')))`);
    assert.ok(icons.every(row => row.length === 1), JSON.stringify(icons));
    assert.deepEqual(icons.flat().sort(), expected);
    await js("document.getElementById('extensionsButton').click()");
    assert.equal(await js("document.querySelectorAll('#extensionsDialog input:checked').length"), 3);
    assert.ok(await js("document.documentElement.scrollWidth <= innerWidth && document.getElementById('extensionsDialog').getBoundingClientRect().width <= innerWidth"));
    await js("document.getElementById('extensionsDialog').close()");
  }
  console.log("PASS versioned assets, one icon per document and extension switches at desktop and 390px");

  // Fail either request on first load, then restore it without reloading the
  // page. Simulate a silent network stall with an accelerated abort deadline.
  await cdp.send("Network.setBlockedURLs", { urls: [] });
  for (const endpoint of ["/api/extensions/manifest", "/api/extensions"]) {
    const { identifier } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: `
      window.__stallExtensions = true;
      const originalFetch = window.fetch;
      const originalTimeout = window.setTimeout;
      window.setTimeout = (callback, delay, ...args) => originalTimeout(callback, delay === 15000 ? 200 : delay, ...args);
      window.fetch = (url, options) => {
        if (window.__stallExtensions && url === ${JSON.stringify(endpoint)}) {
          return new Promise((resolve, reject) => options.signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')), { once: true }));
        }
        return originalFetch(url, options);
      };
    ` });
    await cdp.send("Page.reload");
    await wait("window.__stallExtensions && document.querySelector('#extensionOptions [role=status]')?.textContent.includes(\"Couldn't load extensions\")");
    await js("window.__stallExtensions = false; document.getElementById('extensionsButton').click()");
    await wait("document.querySelectorAll('#extensionsDialog input:checked').length === 3");
    await js("document.getElementById('extensionsDialog').close()");
    await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  console.log("PASS stalled catalog and switch requests abort, report failure and recover on reopening");
}
