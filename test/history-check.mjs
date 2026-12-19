// Run with node test/app-check.mjs --history after cargo build.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdir, readFile, readdir } from "node:fs/promises";
import path from "node:path";

const png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

export async function checkHistory({ cdp, base, dataDir, evaluate, waitForExpression }) {
  const js = code => evaluate(cdp, code);
  const wait = async code => {
    if (!await waitForExpression(cdp, code, 8000)) {
      throw new Error(code + "\n" + await js("location.href + ' ' + document.body.innerText.slice(-800)"));
    }
  };
  const key = async (key, code) => {
    for (const type of ["keyDown", "keyUp"]) await cdp.send("Input.dispatchKeyEvent", { type, key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code,
      text: key === "Enter" && type === "keyDown" ? "\r" : undefined });
  };
  const q = selector => "document.querySelector(" + JSON.stringify(selector) + ")";
  const action = text => "[...document.querySelectorAll('dialog[open] button')].find(b => b.textContent === " + JSON.stringify(text) + ")";
  let mobile = false;
  async function press(expression) {
    await wait(expression + "?.getBoundingClientRect().width > 0 && !" + expression + ".disabled");
    const { x, y } = await js("(() => {const e=" + expression + ";e.scrollIntoView({block:'center',behavior:'instant'}); const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}})()");
    const hit = await js("("+expression+").contains(document.elementFromPoint("+x+","+y+"))");
    if (!hit) throw Error(expression + " not clickable at " + [x,y] + " " + await js("document.elementFromPoint("+x+","+y+")?.outerHTML.slice(0,200)"));
    if (mobile) {
      await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y }] });
      await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    } else {
      for (const type of ["mousePressed","mouseReleased"]) {
        await cdp.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
      }
    }
  }
  const api = (url, method = "GET", data) => js("(async () => { const r = await fetch(" + JSON.stringify(url) +
    ", " + JSON.stringify({ method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) }) +
    "); if(!r.ok) throw Error(await r.text());return r.json() })()");
  const downloads = path.join(dataDir, "downloads");
  await mkdir(downloads);
  await cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: downloads });
  const id = randomUUID();
  await wait("document.getElementById('loginForm')");
  for (const url of ["/history", "/history/current?token=bad"]) {
    assert.equal((await fetch(base + "/api/documents/" + id + url)).status, 401);
  }
  for (const password of ["wrong", "fixture-password"]) {
    await js("password.value = " + JSON.stringify(password) + ";loginSubmit.click()");
    await wait(password === "wrong" ? "!loginError.hidden" : "document.getElementById('libraryMenuButton')");
  }
  await cdp.send("Network.enable");
  const start = cdp.events.length;
  await api("/api/extensions", "PUT", { boards: true, draw: true });
  const image = { id: randomUUID(), type: "image", start: [0,0], end: [120,100], src: png,
    crop: { size: [120,100], insets: [2,4,0,1] } };
  const cases = [
    ["doc", "#documentMenuButton", "[data-doc-action=history]", "/draft", "",
      { title: "Test", content: '<p>before change</p><img src="' + png + '"><img src="https://example.invalid/no.png">' },
      { title: "Revised", content: "<p>after change</p>" }, ".history-paper"],
    ["board", "#boardMore", "#boardHistory", "/board?draft=true", "/board",
      { markdown: "# Plan\n\n## Ready\n- One\n- Two\n" }, { markdown: "# Plan\n\n## Done\n- Two\n- One\n" }, ".history-content li"],
    ["draw", "#drawingMore", "[data-draw-action=history]", "/drawing?draft=true", "/drawing",
      { title: "Art", version: 19, elements: [image] },
      { title: "Art", version: 19, elements: [{ ...image, end: [200,150] }] }, ".history-scenes image"],
  ];
  for (const width of [1280,390]) {
    mobile = width === 390;
    await cdp.send("Emulation.setDeviceMetricsOverride", { width, height: mobile ? 760 : 900, deviceScaleFactor: 1, mobile });
    await cdp.send("Emulation.setTouchEmulationEnabled", { enabled: mobile });
    for (const theme of ["dark", "light"]) {
      await js("localStorage.setItem('grapho-theme'," + JSON.stringify(theme) + ")");
      for (const [kind, menu, item, draft, endpoint, before, after, selector] of cases) {
        const doc = randomUUID(), url = "/api/documents/" + doc;
        await api(url + draft, "PUT", before);
        await api(url + endpoint, "PUT", after);
        await cdp.send("Page.navigate", { url: base + "/doc/" + doc });
        await wait("location.pathname.endsWith('" + doc + "') && document.documentElement.dataset.theme === '" + theme + "'");
        await wait(q(menu) + " && !" + q(menu) + ".disabled && document.readyState==='complete'");
        await js("document.fonts.ready.then(()=>true)");
        await new Promise(resolve => setTimeout(resolve, 210));
        await press(q(menu));
        await new Promise(resolve => setTimeout(resolve, 210));
        await press(q(item));
        await wait("document.querySelectorAll('.version-history nav button').length===2");
        assert.ok(await js("document.activeElement.dataset.version==='current'"), "current row receives focus");
        const old = q(".version-history nav button:last-child");
        if (mobile) await press(old);
        else { await key("Tab",9); await wait("document.activeElement===" + old); await key("Enter",13); }
        await wait(q(selector));
        if (width === 1280 && theme === "dark") {
          await press(action("Download"));
          const file = { doc: "Test v1.md", board: "Plan v1.md", draw: "Art v1.drawing.json" }[kind];
          for (let attempt = 0; attempt < 60 && !(await readdir(downloads)).includes(file); attempt++) {
            await new Promise(resolve => setTimeout(resolve, 50));
          }
          const body = await readFile(path.join(downloads, file), "utf8");
          if (kind === "board") assert.equal(body, before.markdown);
          else assert.ok(body.includes(png));
        }
        await press(action("Compare with current"));
        await wait(kind === "draw" ? "document.querySelectorAll('.history-scenes image').length===2" :
          "document.querySelector('.history-content del') && document.querySelector('.history-content ins')");
        if (kind === "draw") assert.ok(await js("new Set([...document.querySelectorAll('.history-scenes svg')].map(e=>e.getAttribute('viewBox'))).size===1"));
        assert.ok(await js("document.documentElement.scrollWidth <= innerWidth && [...document.querySelectorAll('.version-history,.history-layout,.history-content,.history-actions')].every(e=>e.scrollWidth<=e.clientWidth+1)"), "fits " + width);
        await press(action("Pin"));
        await wait(action("Unpin"));
        await press(action("Name"));
        await wait(q(".history-question input"));
        await cdp.send("Input.insertText", { text: "First" });
        await key("Enter",13);
        await wait(old + ".innerText.includes('First')");
        await press(action("Save named version"));
        await wait(q(".history-question input"));
        await cdp.send("Input.insertText", { text: "Checkpoint" });
        await key("Enter",13);
        await wait(q(".version-history nav button") + ".innerText.includes('Checkpoint')");
        await press(old);
        await wait(q(selector));
        await press(action("Restore"));
        await wait(q(".history-question h3") + ".innerText.includes('as v3')");
        await key("Escape",27);
        await wait("!document.querySelector('.history-question')");
        await press(action("Restore"));
        await press(q(".history-question .button-primary"));
        await wait("document.readyState==='complete' && !document.querySelector('.version-history') && " + q(menu));
        const history = await api(url + "/history");
        assert.equal(history.entries[0].restored_from, history.entries[2].id);
        assert.equal(history.entries[2].pinned, true);
        const live = await api(url + endpoint + (kind === "draw" ? "?scene=true&version=19" : ""));
        if (kind === "draw") assert.deepEqual(live.elements, before.elements);
        else if (kind === "board") assert.equal(live.markdown, before.markdown);
        else assert.ok(live.content.includes("before change"));
        console.log("PASS", kind, width, theme);
      }
    }
  }
  // A real keystroke immediately followed by opening history must be part
  // of the named version, even before the normal debounce fires.
  const textUrl = "/api/documents/" + id;
  await api(textUrl + "/draft", "PUT", { title: "Pending", content: "<p>Existing</p>" });
  await cdp.send("Page.navigate", { url: base + "/doc/" + id });
  await wait("document.querySelector('.doc-line')?.textContent === 'Existing'");
  await js("document.getElementById('docInput').focus()");
  await cdp.send("Input.insertText", { text: "Fresh" });
  await press(q("#documentMenuButton"));
  await new Promise(resolve => setTimeout(resolve, 210));
  await press(q("[data-doc-action=history]"));
  await press(action("Save named version"));
  await wait(q(".history-question input"));
  await cdp.send("Input.insertText", { text: "Pending work" });
  await key("Enter", 13);
  await wait(q(".version-history nav button") + ".innerText.includes('Pending work')");
  await press(q(".version-history nav button"));
  await wait(q(".history-paper") + ".innerText.includes('Fresh')");
  await key("Escape", 27);
  await wait("document.activeElement.id === 'documentMenuButton'");
  console.log("PASS pending typing, named checkpoint and keyboard focus return");

  await js("document.getElementById('docInput').focus()");
  await cdp.send("Input.insertText", { text: "Last edit" });
  await press(q("#documentMenuButton"));
  await new Promise(resolve => setTimeout(resolve, 210));
  await press(q("[data-doc-action=delete]"));
  await press(q("#deleteConfirm"));
  await wait("location.pathname==='/' && document.readyState==='complete'");
  await press(q("#libraryMenuButton"));
  await new Promise(resolve => setTimeout(resolve, 210));
  await press(q("#recentlyDeletedButton"));
  const row = "#recentlyDeletedList [data-document-id='" + id + "']";
  await press(q(row + " button"));
  await wait("!" + q(row));
  assert.ok((await api(textUrl)).content.includes("Last edit"));
  const recovered = await api(textUrl + "/history");
  assert.equal(recovered.entries[0].reason, "Recovered");
  assert.ok(recovered.entries[1].deleted);
  assert.ok(recovered.entries.some(entry => entry.name === "Pending work"));
  await cdp.send("Page.navigate", { url: base + "/doc/" + id });
  await wait("document.querySelector('.doc-line')?.textContent.includes('Last')");
  console.log("PASS delete, Recently deleted, latest typing and history");

  const bad = cdp.events.slice(start).filter(event => event.method === "Runtime.exceptionThrown"
    || event.method === "Log.entryAdded" && event.params.entry.level === "error"
    || event.method === "Network.requestWillBeSent" && /^https?:/.test(event.params.request.url) && !event.params.request.url.startsWith(base));
  assert.deepEqual(bad.map(e => e.params.entry?.text || e.params.request?.url || e.params.exceptionDetails.text), []);
  await press(q("#documentMenuButton"));
  await new Promise(resolve => setTimeout(resolve, 210));
  await press(q("[data-doc-action=history]"));
  await press(q(".version-history nav button:last-child"));
  await press(action("Restore"));
  await wait(q(".history-question"));
  const stale = await api(textUrl);
  await api(textUrl, "PUT", { content: "<p>Newer tab</p>", file_revision: stale.file_revision });
  await press(q(".history-question .button-primary"));
  await wait(q(".history-message") + ".innerText.includes('changed')");
  assert.equal((await api(textUrl)).content, "<p>Newer tab</p>");
  console.log("PASS concurrent edit prevents stale confirmation");
  await cdp.send("Page.navigate", { url: base + "/" });
  await press(q("#libraryMenuButton"));
  await press(q("#signOut"));
  await wait(q("#loginForm"));
  console.log("PASS password gate, sign out, console, CSP and network");
}
