// cargo build && node test/app-check.mjs --dialogue
// Optionally set GRAPHO_DIALOGUE_DIR to also round-trip an existing folder of
// playable JSON files. Only the disposable test server receives any imports.
import assert from "node:assert/strict";
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { archiveFiles } from "./dialogue-fixtures.mjs";

const card = "#paper [joint-selector=card]";
const q = selector => `document.querySelector(${JSON.stringify(selector)})`;
const doc = id => `/api/documents/${id}/extension/dialogue`;

export async function checkDialogue({ cdp, base, dataDir, evaluate, waitForExpression }) {
  const js = code => evaluate(cdp, code);
  const wait = async (code, timeout = 10000) => {
    if (!await waitForExpression(cdp, code, timeout)) {
      throw Error(`Timed out waiting for ${code}\n` +
        await js("location.href + ' ' + document.body.innerText.slice(-800)"));
    }
  };
  const goto = route => cdp.send("Page.navigate", { url: base + route });
  const api = (url, method = "GET", data) => js(`(async () => {
    const r = await fetch(${JSON.stringify(url)}, ${JSON.stringify({
      method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(data),
    })});
    if (!r.ok) throw Error(r.status + ' ' + await r.text());
    return r.json();
  })()`);
  const touch = (type, ...touchPoints) => cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
  const paint = () => js("new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))");
  let mobile = false;
  async function press(selector) {
    const element = q(selector);
    await wait(`${element}?.getBoundingClientRect().width && !${element}.disabled`);
    const point = await js(`(() => {
      const el = ${element};
      if (!el.closest("svg")) el.scrollIntoView({block: "nearest", behavior: "instant"});
      const r = el.getBoundingClientRect();
      return {x:r.x + r.width / 2, y:r.y + r.height / 2};
    })()`);
    if (mobile) {
      await touch("touchStart", point);
      await touch("touchEnd");
    } else {
      for (const type of ["mousePressed", "mouseReleased"]) {
        await cdp.send("Input.dispatchMouseEvent", { type, ...point, button: "left", clickCount: 1 });
      }
    }
  }
  async function input(selector, text) {
    await press(selector);
    await js(`${q(selector)}.select()`);
    await cdp.send("Input.insertText", { text });
    assert.equal(await js(`${q(selector)}.value`), text);
  }
  async function line(text) {
    await press(card);
    await input("#line", text);
    await press("#node-done");
  }
  const ready = id => wait(`location.pathname === "/doc/${id}" && ${q(card)} && document.readyState === 'complete'`);
  const saved = () => wait(`${q("#status")}?.textContent === 'Saved'`);
  const space = async name => (await api("/api/storage/spaces", "POST", { name })).spaces.find(s => s.name === name).id;
  const enable = "[data-extension=dialogue]";
  const create = "[data-document-extension=dialogue]";
  const menu = async () => {
    await press("#libraryMenuButton");
    await press("#extensionsButton");
    await wait(q(enable));
  };

  await wait(q("#loginForm"));
  assert.equal((await fetch(base + "/api/extensions/dialogue/documents")).status, 401);
  for (const password of ["wrong", "fixture-password"]) {
    await input("#password", password);
    await press("#loginSubmit");
    await wait(password === "wrong" ? "!loginError.hidden" : q("#libraryMenuButton"));
  }
  await cdp.send("Network.enable");
  const start = cdp.events.length;
  assert.equal((await api("/api/extensions")).dialogue, false);
  await menu();
  assert.ok(await js(`!${q(enable)}.checked && ${q(create)}.hidden`));
  await press(enable);
  await press("#extensionsDialog [type=submit]");
  await wait(`!${q(create)}.hidden`);
  assert.equal((await api("/api/extensions")).dialogue, true);
  const writing = await space("Story");
  await goto("/?space=" + writing);
  await wait(`${q("#librarySpace")}?.value === '${writing}' && ${q(create)}?.hidden === false`);
  await press("#newDocument");
  assert.equal(await js(`${q("#newDocumentSpace")}.value`), writing);
  await press(create);
  await wait(`location.pathname.startsWith('/dialogue/new/') && ${q(card)}`);
  assert.equal(await js(`!!${q('#save, .topbar [aria-label="Save"]')}`), false);
  const id = await js("location.pathname.split('/').pop()");
  const title = "The ferryman";
  const first = "Before daybreak, look for a green lantern.";
  await input("#title", title);
  await press("#dialogue-settings");
  await input("#entity-name", "Ferryman");
  await press("#node-done");
  await ready(id);
  // Fail one autosave while the node stays open. Touch users must be able
  // to retry here without a permanent toolbar button or a keyboard shortcut.
  await press(card);
  await cdp.send("Network.setBlockedURLs", { urls: [base + doc(id)] });
  await input("#line", first);
  await wait(`${q("#node-status button")}?.textContent === 'Retry'`);
  await cdp.send("Network.setBlockedURLs", { urls: [] });
  await press("#node-status button");
  await saved();
  assert.equal(await js(`!!${q("#status button, #node-status button")}`), false);
  await press("#node-done");
  const original = await api(doc(id));
  assert.equal(original.space_id, writing);
  assert.equal(original.title, title);
  assert.equal(original.body.data.nodes[0].text, first);
  assert.equal(original.body.draft, false);
  assert.ok(await js(`${q("footer.graph-bar > #status:first-child")} && !!${q(".actions #graph-settings + #exchange")}`));
  const graph = q("#viewport");
  await press("#graph-settings");
  await press('#appearance label:has([value="forest"])');
  await press('#appearance label:has([value="grid"])');
  assert.equal(await js(`getComputedStyle(${q(card)}).fill`), "rgb(35, 59, 51)");
  assert.ok(await js(`getComputedStyle(${graph}).backgroundImage.includes("linear-gradient")`));
  await press("#appearance-cancel");
  await wait(`${graph}.dataset.palette === "graphite" && ${graph}.dataset.background === "dots"`);
  await press("#graph-settings");
  await press('#appearance label:has([value="amber"])');
  await press('#appearance label:has([value="ruled"])');
  await js(`(() => {
    const color = ${q('#appearance [name="color"]')};
    color.value = "#271912";
    color.dispatchEvent(new Event('input', {bubbles:true}));
  })()`);
  await press('#appearance [type="submit"]');
  await wait('!document.querySelector("#appearance[open]")');
  assert.deepEqual(await api(doc(id)), original, "appearance must not resave the document");
  const appearance = "/api/extensions/dialogue/appearance?space=";
  assert.equal((await api(appearance + "general")).theme, "graphite");
  assert.equal((await api(appearance + writing)).theme, "amber");
  await goto("/dialogue/new?space=" + writing);
  await wait(`location.pathname.startsWith('/dialogue/new/') && ${graph}?.dataset.palette === "amber"`);
  assert.equal(await js(`getComputedStyle(${graph}).backgroundColor`), "rgb(39, 25, 18)");
  await goto("/doc/" + id);
  await ready(id);
  await wait(`${graph}.dataset.background === "ruled"`);
  console.log("PASS Space appearance, live preview, cancel, new and existing dialogues");
  await js("window.beforeReload = true");
  await cdp.send("Page.reload");
  await wait("!window.beforeReload");
  await ready(id);
  assert.equal(await js(`${q("#title")}.value`), title);
  await press(card);
  await wait(q("#node-editor[open]"));
  assert.equal(await js(`${q("#line")}.value`), first);
  await press("#node-done");
  await press("#all-dialogues");
  await wait(`${q("#librarySpace")}?.value === '${writing}' && ${q(".is-dialogue .dialogue-glyph-icon")}`);
  await input("#searchDocuments", "daybreak");
  await wait(`${q(".is-search-results .is-dialogue .document-search-excerpt")}?.innerText.includes("daybreak")`);
  await press(".is-dialogue a");
  await ready(id);
  console.log("PASS Dialogue login, enable, create in Space, node edits, autosave, reload and library search");

  await press("#version-history");
  await press(".version-history header .button-primary");
  await input(".history-question input", "Opening");
  await press(".history-question .button-primary");
  await wait(`${q(".version-history nav")}.innerText.includes('Opening')`);
  await press(".version-history header button:last-child");
  await line("The ferry is late.");
  await saved();
  assert.equal((await api(doc(id))).body.data.nodes[0].text, "The ferry is late.");
  await press("#version-history");
  await wait(`document.querySelectorAll(".version-history nav button").length >= 2`);
  await press(".version-history nav button:nth-child(2)");
  await wait(`${q(".history-content")}?.innerText.includes("daybreak")`);
  await press(".history-actions .button-primary");
  await press(".history-question .button-primary");
  await wait(`!${q(".version-history")} && ${q("#paper")}?.textContent.includes("daybreak")`);
  const restored = await api(doc(id));
  assert.deepEqual(restored.body, original.body);
  const history = await api("/api/documents/" + id + "/history");
  assert.equal(history.entries[0].restored_from, history.entries.find(entry => entry.name === "Opening").id);
  console.log("PASS Dialogue named checkpoint and restore");

  // A concurrent edit wins on the server. Leaving and returning must still
  // offer the local text, without silently overwriting the remote version.
  const newer = structuredClone(restored.body);
  newer.data.nodes[0].text = "Written on the other device.";
  await api(doc(id), "PUT", { title, body: newer, file_revision: restored.file_revision });
  const local = "Written offline on the phone.";
  await line(local);
  const conflict = `${q("#status button")}?.textContent === "Keep a copy"`;
  await wait(conflict);
  assert.equal(await js(`${q("#node-status button")}.textContent`), "Keep a copy");
  assert.deepEqual((await api(doc(id))).body, newer);
  await cdp.leaveConflictedTab(base + "/");
  await wait(q("#libraryMenuButton"));
  await goto("/doc/" + id);
  await ready(id);
  await press("#recover");
  await wait(conflict);
  const since = cdp.events.length;
  const click = press("#status button");
  for (let i = 0; i < 80 && !cdp.events.slice(since).some(e => e.method === "Page.javascriptDialogOpening"); i++) {
    await sleep(50);
  }
  const prompt = cdp.events.slice(since).find(e => e.method === "Page.javascriptDialogOpening");
  assert.equal(prompt?.params.type, "confirm");
  await cdp.send("Page.handleJavaScriptDialog", { accept: true });
  await click;
  await wait(`location.pathname.startsWith("/doc/") && !location.pathname.endsWith("${id}")`);
  const copy = await js("location.pathname.split('/').pop()");
  await ready(copy);
  assert.equal(await js(`!!${q("#status button, #node-status button")}`), false);
  assert.equal((await api(doc(copy))).body.data.nodes[0].text, local);
  assert.deepEqual((await api(doc(id))).body, newer);
  console.log("PASS Dialogue stale edit, recovery after leaving the page and saving a separate copy");
  // The shared Space transfer protocol must see an active dialogue editor.
  await press(card);
  await wait(q("#node-editor[open]"));
  assert.equal(await js(`(async () => {
    const {checkEditors} = await import(new URL('transfer-events.js', document.querySelector('script[src$="/extension-host.js"]').src).href);
    try { await checkEditors('${writing}', ['${copy}']); return false; }
    catch (error) { return error.message.includes('pending changes'); }
  })()`), true);
  await press("#node-done");
  const remote = await api(doc(copy));
  remote.body.data.nodes[0].text = "Arrived from another Grapho Space.";
  await api(doc(copy), "PUT", remote);
  await js(`import(new URL('transfer-events.js', document.querySelector('script[src$="/extension-host.js"]').src).href).then(m => m.refreshTabs(['${copy}']))`);
  await wait(`${q("#paper")}?.textContent.includes("Arrived from")`);
  console.log("PASS Dialogue blocks transfers during editing and refreshes an idle graph after a transfer");


  const fixtures = path.join(dataDir, "fixtures");
  await mkdir(fixtures);
  const nodes = [
    { id: "begin", text: "Choose your path.", position: { x: 0, y: 0 },
      choices: [{ text: "East", next: "end" }, { text: "Wait", next: "end" }, { text: "Stay", next: null }] },
    { id: "end", text: "At the pier.", position: { x: 2700, y: 2100 }, choices: [] },
  ];
  const sample = { version: 1, entity: "Guide", start: "begin", nodes };
  await writeFile(path.join(fixtures, "path_finder.json"), JSON.stringify(sample));
  await writeFile(path.join(fixtures, "merchant.json"), JSON.stringify({ ...sample, entity: "Merchant" }));
  await writeFile(path.join(fixtures, "example.profile.json"), JSON.stringify({
    version: 1, id: "example", name: "Example", catalog: { attributes: ["Resolve"] },
  }));

  async function roundTrip(directory, name) {
    const files = (await readdir(directory, { withFileTypes: true }))
      .filter(f => f.isFile() && /\.json$/i.test(f.name)).map(f => f.name);
    const expected = new Map();
    for (const file of files.filter(f => !f.endsWith(".profile.json"))) {
      expected.set(file, JSON.parse((await readFile(path.join(directory, file), "utf8")).replace(/^\uFEFF/, "")));
    }
    assert.ok(expected.size > 1, "Provide two or more playable dialogue files for bulk import");
    const project = await space(name);
    await goto("/dialogue/new?space=" + project);
    await wait(`location.pathname.startsWith('/dialogue/new/') && ${q(card)}`);
    await press("#exchange");
    const { root } = await cdp.send("DOM.getDocument");
    const { nodeId } = await cdp.send("DOM.querySelector", { nodeId: root.nodeId, selector: "#file-input" });
    const selectFiles = () => cdp.send("DOM.setFileInputFiles", {
      nodeId, files: files.map(f => path.resolve(directory, f)),
    });
    await selectFiles();
    await press("#confirm-import");
    await wait(`${q("#import-summary")}.textContent.includes("Imported ${expected.size} dialogues")`, 60000);
    await selectFiles();
    await wait(`${q("#import-summary")}.textContent.includes("${expected.size} existing filenames skipped")`);
    assert.ok(await js(`${q("#confirm-import")}.hidden`));
    const imported = await api("/api/extensions/dialogue/documents?space=" + project);
    assert.equal(imported.length, expected.size);
    for (const { body } of imported) {
      assert.equal(body.draft, false, body.filename);
      assert.deepEqual(body.data, expected.get(body.filename), body.filename);
    }
    const downloads = path.join(dataDir, project);
    await mkdir(downloads);
    await cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: downloads });
    await press("#export-space");
    let archive;
    for (let i = 0; i < 160 && !archive; i++) {
      await sleep(50);
      archive = (await readdir(downloads)).find(f => f.endsWith(".zip"));
    }
    assert.ok(archive, await js(`${q("#export-status")}.innerText`));
    const exported = archiveFiles(await readFile(path.join(downloads, archive)));
    assert.equal(exported.size, expected.size);
    for (const [file, data] of expected) {
      assert.deepEqual(exported.get(file), data, file);
      assert.equal(JSON.stringify(exported.get(file)), JSON.stringify(data), file + " field order");
    }
    console.log("PASS Dialogue import and ZIP export preserved", expected.size, "filenames and JSON documents");
    return imported;
  }

  if (process.env.GRAPHO_DIALOGUE_DIR) await roundTrip(process.env.GRAPHO_DIALOGUE_DIR, "External");
  const imported = await roundTrip(fixtures, "Examples");
  const sampleDoc = imported.find(d => d.body.filename === "path_finder.json");
  assert.equal(sampleDoc.body.profile.id, "example");

  mobile = true;
  await cdp.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
  const size = width => cdp.send("Emulation.setDeviceMetricsOverride", {
    width, height: width === 360 ? 740 : 844, mobile, deviceScaleFactor: 2,
  });
  const box = selector => js(`${q(selector)}.getBoundingClientRect().toJSON()`);
  await size(360);
  await goto("/doc/" + sampleDoc.id);
  await ready(sampleDoc.id);
  await paint();
  assert.equal(await js(`!!${q('#save, .topbar [aria-label="Save"]')}`), false);
  await wait(`${graph}.dataset.palette === "graphite"`);
  await press("#graph-settings");
  await wait(q("#appearance[open]"));
  for (const width of [360, 390]) {
    await size(width);
    await paint();
    assert.ok(await js(`${q("#appearance")}.scrollWidth <= ${q("#appearance")}.clientWidth &&
      ${q("#graph-settings")}.getBoundingClientRect().width >= 44`), "settings fit " + width);
  }
  await press('#appearance label:has([value="plain"])');
  assert.ok(await js(`${q('#appearance [name="pattern"]')}.disabled`));
  await press("#appearance-reset");
  await press("#appearance-cancel");
  await size(360);
  await paint();
  // Pinch from a card, with a drifting midpoint. The card must not move in
  // document coordinates, open a dialog or cause a save.
  const before = await box(card);
  const x = Math.round(before.x + 54), y = Math.round(before.y + 64);
  await touch("touchStart", { id: 0, x, y });
  await touch("touchStart", { id: 0, x, y }, { id: 1, x: x + 100, y });
  for (let i = 1; i <= 10; i++) {
    await touch("touchMove", { id: 0, x: x - 2*i, y: y + 2*i }, { id: 1, x: x + 100 + 4*i, y: y + 2*i });
  }
  await touch("touchEnd");
  await paint();
  const after = await box(card);
  const scale = after.width / before.width;
  assert.ok(Math.abs(scale - 1.6) < .04, "pinch zoom");
  assert.ok(Math.abs(after.x + (x + 50 - before.x) * scale - (x + 60)) <= 2, "pinch anchor X");
  assert.ok(Math.abs(after.y + (y - before.y) * scale - (y + 20)) <= 2, "pinch anchor Y");
  assert.ok(await js("visualViewport.scale === 1 && !document.querySelector('dialog[open]') && undo.disabled"));
  // Fit from the wide toolbar, then verify the overview survives a return to phone widths.
  await size(1024);
  await paint();
  for (const control of ["#zoom-out", "#zoom-reset", "#zoom-in", "#fit"]) {
    assert.ok((await box(control)).width > 0, control + " visible on desktop");
  }
  await press("#fit");
  for (const width of [780, 320, 360, 390]) {
    await size(width);
    await paint();
    assert.equal((await box(".zoom-controls")).width, 0, "zoom controls hidden at " + width);
    assert.ok(await js(`(() => {
      const buttons = [...document.querySelectorAll(".graph-actions button, .history-controls button")];
      const rects = buttons.map(button => button.getBoundingClientRect());
      return rects.length === 6 && rects.every(r => r.top === rects[0].top && r.width >= 44 && r.height >= 44);
    })()`), "single row of touch targets at " + width);
    assert.ok(await js(`(() => {
      const area = ${q("#viewport")}.getBoundingClientRect();
      return document.documentElement.scrollWidth <= innerWidth &&
        [...document.querySelectorAll("${card}")].every(e => {
          const r = e.getBoundingClientRect();
          return r.left >= area.left && r.right <= area.right && r.top >= area.top && r.bottom <= area.bottom;
        });
    })()`), "graph fits " + width);
    assert.ok((await box(".port-stack")).width >= 15.9, "touch targets at overview scale");
  }
  await press(".port-stack");
  await wait(`${q("#zoom-reset")}.textContent === "100%"`);
  assert.deepEqual((await api(doc(sampleDoc.id))).body.data, sample);
  await press(card);
  const reply = ".choice textarea[data-index='2']";
  await press(reply);
  // Chromium has no software keyboard here. Simulate an offset, reduced
  // visual viewport while the writer is editing the last reply.
  await js(`(() => {
    Object.defineProperty(visualViewport, "height", { value: 330, configurable: true });
    Object.defineProperty(visualViewport, "offsetTop", { value: 44, configurable: true });
    visualViewport.dispatchEvent(new Event("resize"));
  })()`);
  await paint();
  assert.ok(await js(`(() => {
    const el = ${q(reply)}, r = el.getBoundingClientRect();
    const modal = ${q("#node-editor")}.getBoundingClientRect();
    const body = ${q("#node-body")}.getBoundingClientRect();
    const done = ${q("#node-done")}.getBoundingClientRect();
    return document.activeElement === el && r.height >= 44 && r.top >= body.top && r.bottom <= body.bottom &&
      modal.top >= 44 && modal.bottom <= 375 && done.top >= r.bottom && done.bottom <= modal.bottom &&
      done.height >= 44 && parseFloat(getComputedStyle(el).fontSize) >= 16;
  })()`), "reply and Done remain above keyboard");
  await js("delete visualViewport.height; delete visualViewport.offsetTop; visualViewport.dispatchEvent(new Event('resize'))");
  await paint();
  await input(reply, "Stay here.");
  await press("#node-done");
  await saved();
  const edited = await api(doc(sampleDoc.id));
  assert.equal(edited.body.data.nodes[0].choices[2].text, "Stay here.");
  assert.equal(edited.body.filename, "path_finder.json");
  assert.deepEqual(edited.body.profile, sampleDoc.body.profile);
  console.log("PASS Dialogue pinch, fit at 360 and 390, touch targets, keyboard, reply autosave and profile");

  await press("#preview");
  await press("#preview-choices button");
  await wait(`${q("#preview-line")}.innerText.includes("At the pier.")`);
  await press("#close-preview");
  await press("#find");
  await input("#query", "Merchant");
  assert.equal(await js("document.querySelectorAll('#matches button').length"), 0);
  await js("scope.selectedIndex = 1; scope.dispatchEvent(new Event('change'))");
  await press("#matches button");
  const merchant = imported.find(d => d.body.filename === "merchant.json");
  await ready(merchant.id);
  await wait(q("#node-editor[open]"));
  assert.equal(await js(`${q("#line")}.value`), nodes[0].text);
  await press("#node-done");
  await press("#all-dialogues");
  await menu();
  await press(enable);
  await press("#extensionsDialog [type=submit]");
  await wait(`${q(create)}.hidden`);
  assert.equal((await api("/api/extensions")).dialogue, false);
  await press(`.is-dialogue a[href^="/doc/${merchant.id}"]`);
  await ready(merchant.id);
  console.log("PASS Dialogue playback, jump to another conversation, existing work opens when disabled");

  const events = cdp.events.slice(start);
  const errors = events.filter(({ method, params }) => method === "Runtime.exceptionThrown" ||
    (method === "Runtime.consoleAPICalled" && params.type === "error") ||
    (method === "Log.entryAdded" && params.entry.level === "error" && params.entry.source !== "network"));
  assert.deepEqual([...new Set(errors.map(({ params }) => params.entry?.text ||
    params.exceptionDetails?.exception?.description || JSON.stringify(params.args)))], [],
    "no unexpected console errors or CSP violations");
  const requests = events.filter(e => e.method === "Network.responseReceived").map(e => e.params.response);
  assert.ok(requests.some(r => r.url.startsWith(base + doc(id)) && r.status === 409));
  assert.deepEqual(requests.filter(r => r.status >= 400 && !(r.status === 409 && r.url.startsWith(base + doc(id))))
    .map(r => [r.status, r.url]), []);
}
