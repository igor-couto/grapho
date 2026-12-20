// node test/app-check.mjs --sync [--small]. Start after the browser round trip
// so both instances already own the same exchange points and document IDs.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { appendFile, mkdir, readdir, readFile } from "node:fs/promises";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

async function until(description, check) {
  const end = Date.now() + 120000;
  while (Date.now() < end) {
    try {
      if (await check()) return;
    } catch (error) {
      // Reloading a saved editor can replace the execution context during a check.
      if (!/context.*destroyed|cannot find context/i.test(error.message)) throw error;
    }
    await sleep(250);
  }
  throw Error("Timed out waiting for " + description);
}

export async function checkSync({
  cdp, js, wait, viewport, press, request, save, index, startEvent,
  base: pc, other: pi, home, secondData, backup, space, quest, npc, removed, board, drawing, large,
  startPC, stopPC, restartPi,
}) {
  const doc = id => "/api/documents/" + id;
  const read = (origin, id) => request(origin, doc(id));
  const scene = origin => request(origin, doc(drawing) + "/drawing?scene=true&version=19");
  const cards = origin => request(origin, doc(board) + "/board");
  const has = async (origin, id, text) => (await read(origin, id)).content.includes(text);
  const isMobile = () => js("innerWidth === 390");
  const navigate = async (url, ready) => {
    await cdp.send("Page.navigate", { url });
    await wait("location.href===" + JSON.stringify(url) + " && document.readyState==='complete' && (" + ready + ")");
  };
  const editor = (host, id) => navigate(host + "/doc/" + id, "paper.getAttribute('aria-busy')==='false'");
  const touch = (type, point) => cdp.send("Input.dispatchTouchEvent", { type, touchPoints: point ? [point] : [] });
  const point = (selector, top = false) => js(`(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    el.scrollIntoView({block:"nearest",inline:"nearest",behavior:"instant"});
    const r = el.getBoundingClientRect();
    return { x:r.left+r.width/2, y:r.top+(${top} ? 5 : r.height/2) };
  })()`);
  const activate = async selector => {
    await wait(`document.querySelector(${JSON.stringify(selector)})?.offsetWidth > 0`);
    if (await isMobile()) {
      await touch("touchStart", await point(selector));
      await touch("touchEnd");
    } else {
      await js(`document.querySelector(${JSON.stringify(selector)}).focus()`);
      for (const type of ["keyDown", "keyUp"]) {
        await cdp.send("Input.dispatchKeyEvent", {type, key:"Enter", code:"Enter", windowsVirtualKeyCode:13,
          text: type === "keyDown" ? "\r" : undefined});
      }
    }
  };
  const action = name => "#syncConnections [data-action=" + name + "]";
  const checkDialog = async () => {
    assert(await js(`syncDialog.open && syncDialog.contains(document.activeElement)
      && document.documentElement.scrollWidth <= innerWidth+1
      && syncDialog.scrollWidth <= syncDialog.clientWidth+1
      && syncCancel.getBoundingClientRect().bottom <= innerHeight+1
      && [...syncDialog.querySelectorAll(".transfer-scroll, #syncReview")].every(e=>e.scrollWidth<=e.clientWidth+1)`),
    "Sync dialog has overflow, an unreachable action or misplaced focus");
  };
  const select = (selector, value) => js(`(() => {
    const field = document.querySelector(${JSON.stringify(selector)});
    field.value = ${JSON.stringify(value)};
    field.dispatchEvent(new Event("input", { bubbles:true }));
    field.dispatchEvent(new Event("change", { bubbles:true }));
  })()`);
  const open = async (origin, width, theme) => {
    await viewport(origin, width, theme);
    await wait("document.querySelector('#spaceSync')?.offsetWidth > 0");
    await press("spaceSync");
    await wait("syncDialog.open && syncSpace.options.length");
    await select("#syncSpace", space);
    assert.equal(await js("syncSpace.value"), space);
    await checkDialog();
  };

  // Two independent edits before pairing. The preview cannot mutate either copy.
  const source = await cards(pc);
  await request(pc, doc(board) + "/board", "PUT", {
    file_revision: source.file_revision,
    markdown: source.markdown.replace(/(- Apple[^\n]*\n)/, "$1- Plum\n"),
  });
  await save(pi, removed, { content:"<p>Preview from Pi</p>" });
  await request(pi, "/api/extensions", "PUT", { boards:true, draw:true });
  for (const [url, method] of [["/api/sync","GET"], ["/api/sync/events","GET"], ["/api/sync/invite","POST"]]) {
    assert.equal((await fetch(pi + url, { method })).status, 401, url);
  }
  await cdp.send("Network.enable", { maxPostDataSize:0 });
  const invite = async () => {
    await open(pi, 390, "light");
    await select("#syncMode", "invite");
    await press("syncSubmit");
    await wait("syncInvite.value && !syncCancel.disabled");
    await checkDialog();
    return js("syncInvite.value");
  };
  const revoked = await invite();
  await press("syncRevoke");
  await wait("syncInvitation.hidden && !syncInvite.value && !syncCancel.disabled && syncNotice.textContent.includes('revoked')");
  await press("syncCancel");
  await wait("!syncDialog.open && !syncConnections.children.length");
  await request(pc, "/api/sync/preview", "POST", { space, endpoint:pi, code:revoked }, 409);
  for (const host of [pc, pi]) assert.deepEqual(await request(host, "/api/sync"), []);

  const invitation = await invite();
  const piIdentity = await js("syncIdentities.querySelector('p:last-child').textContent");
  await press("syncCancel");
  await wait("!syncInvite.value && document.querySelector('#syncConnections [data-action=check]')");
  await activate(action("check"));
  await open(pc, 1280, "dark");
  await select("#syncEndpoint", pi);
  await select("#syncCode", invitation);
  await press("syncSubmit");
  await wait("!syncReview.hidden && syncReview.textContent && !syncSubmit.disabled");
  assert.equal(await js("syncCode.value"), "");
  await checkDialog();
  const identities = await js("[...syncIdentities.querySelectorAll('p')].map(e=>e.textContent)");
  assert.deepEqual(identities.filter(text=>text.startsWith("Space ")), ["Space " + space, "Space " + space]);
  assert.equal(identities[3], piIdentity);
  assert.notEqual(identities[1], piIdentity);
  assert(await js("syncReview.textContent.includes('Tasks.md') && syncReview.textContent.includes('Old page.md')"));
  assert(!(await has(pc, removed, "Preview from Pi")));
  assert(!(await cards(pi)).markdown.includes("Plum"));
  assert(!cdp.events.slice(startEvent).some(e => e.method === "Network.requestWillBeSent"
    && e.params.type === "EventSource"), "An unconfirmed pairing opened a change stream");
  await press("syncSubmit");
  await wait("!syncDialog.open && document.querySelector('#syncConnections [data-sync-id]')");
  await until("pairing", async () => await has(pc, removed, "Preview from Pi") && (await cards(pi)).markdown.includes("Plum"));
  for (const library of [await index(), await index(secondData)]) {
    assert.deepEqual(Object.keys(library.spaces), [space]);
    const ids = Object.keys(library.documents).filter(id => library.documents[id].space_id === space);
    assert.deepEqual(ids.sort(), [quest, npc, removed, drawing, board].sort());
  }
  console.log("Paired existing UUIDs and synchronized changes from both previews");

  await viewport(pi, 390, "light");
  await wait("document.querySelector('#syncConnections [data-action=pause]')");
  assert(!await js("document.querySelector('#syncConnections [data-action=now]') !== null"),
    "Only the initiating server can contact its peer");

  // No Sync now, browser reloads or API reads to trigger these transfers.
  await navigate(pi + "/?space=" + space + "&q=PCmarker", "emptyTitle.textContent.includes('Nothing matches')");
  await save(pc, removed, { content:"<p>PCmarker</p>" });
  await until("active search refreshing on Pi", () => js(`!!document.querySelector('[data-document-id="${removed}"]')`));
  await until("backup mirror on Pi", async () => (await readFile(path.join(backup, removed + ".md"), "utf8")).includes("PCmarker"));

  // Hold the subscription request until a real change has committed, leaving
  // both the initial page and the server's event queue unaware of the change.
  const delayedStream = async (load, marker, stale) => {
    await navigate("about:blank", "true");
    const start = cdp.events.length;
    const events = pi + "/api/sync/events";
    await cdp.send("Fetch.enable", { patterns:[{urlPattern:events, requestStage:"Request"}] });
    await load();
    const opening = () => cdp.events.slice(start).find(e => e.method==="Fetch.requestPaused" && e.params.request.url===events);
    await until("intercepted event stream", opening);
    await save(pc, removed, { content:"<p>" + marker + "</p>" });
    await until("edit before subscription", async () => await has(pi, removed, marker)
      && !(await request(pc, "/api/sync"))[0].running);
    assert(await js(stale));
    await cdp.send("Fetch.continueRequest", {requestId:opening().params.requestId});
    await cdp.send("Fetch.disable");
  };
  const empty = "emptyTitle.textContent.includes('Nothing matches')";
  await delayedStream(() => navigate(pi + "/?space=" + space + "&q=GapMarker", empty), "GapMarker", empty);
  await wait(`document.querySelector('[data-document-id="${removed}"]')`);
  await delayedStream(() => editor(pi, removed), "BeforeStream", "document.querySelector('.doc-line').textContent.includes('GapMarker')");
  await wait("document.querySelector('.doc-line')?.textContent.includes('BeforeStream')");
  console.log("Search and editor caught up with changes committed before their event streams opened");

  await editor(pc, removed);
  await save(pi, removed, { content:"<p>PhoneMarker</p>" });
  await until("saved PC editor refreshing", () => js("document.querySelector('.doc-line')?.textContent.includes('PhoneMarker')"));
  console.log("Idle push, idle pull, active search, saved editor and backup passed");

  await viewport(pi, 390, "dark");
  await stopPC();
  await editor(pi, quest);
  await js("docInput.focus()");
  await cdp.send("Input.dispatchKeyEvent", {type:"keyDown", key:"End", code:"End", windowsVirtualKeyCode:35, modifiers:2});
  await cdp.send("Input.dispatchKeyEvent", {type:"keyUp", key:"End", code:"End", windowsVirtualKeyCode:35, modifiers:2});
  await cdp.send("Input.insertText", {text:" PhoneQuest"});
  await until("phone edit", () => has(pi, quest, "PhoneQuest"));
  await navigate(pi + "/doc/" + board, "document.querySelectorAll('.board-card').length===3");
  await touch("touchStart", await point('[data-column="0"] [data-card="1"] .board-card-grip'));
  await touch("touchMove", await point('[data-column="0"] [data-card="0"]', true));
  await wait("document.querySelector('.board-drop-gap')");
  await touch("touchEnd");
  await until("touch reorder", async () => /- Plum\s+- Apple/.test((await cards(pi)).markdown));
  await navigate(pi + "/doc/" + drawing, "drawingStatus.textContent==='Saved' && drawingInk.querySelector('image')");
  await activate('[data-draw-tool="rectangle"]');
  await wait("document.querySelector('[data-draw-tool=rectangle]').getAttribute('aria-pressed')==='true'");
  await touch("touchStart", {x:116, y:390});
  await touch("touchMove", {x:264, y:550});
  await touch("touchEnd");
  await wait("!drawingUndo.disabled && drawingStatus.textContent==='Saved'");
  const changed = await scene(pi);
  assert.equal(changed.elements[1].type, "rectangle");
  assert(changed.elements[0].src === large);
  const localFile = path.join(home, (await index()).documents[npc].filename);
  await appendFile(localFile, "\n\nExternalPC\n");
  await startPC();
  await until("stopped PC's external edit", () => has(pi, npc, "ExternalPC"));
  await until("phone text and board", async () => await has(pc, quest, "PhoneQuest") && /- Plum\s+- Apple/.test((await cards(pc)).markdown));
  await until("phone drawing", async () => (await index()).documents[drawing].updated_at === (await index(secondData)).documents[drawing].updated_at);
  const after = await scene(pc);
  assert(after.elements[0].src === large);
  assert.deepEqual(after.elements[1], changed.elements[1]);
  assert.equal((await cards(pc)).markdown, (await cards(pi)).markdown);
  await editor(pc, quest);
  await js("document.querySelector('.m-link').click()");
  await wait("!linkPopover.hidden");
  assert.equal(await js("linkOpen.href"), pc + "/doc/" + npc + "#keeper");
  console.log("Offline phone writing, touch reorder, bitmap and shape, external edit and link passed");

  // Exercise all three decisions on the PC. An unrelated new document in
  // this Space must arrive even while review is pending.
  await viewport(pc, 1280, "light");
  await activate(action("pause"));
  await wait("document.querySelector('#syncConnections [data-action=resume]')");
  for (const [id, label] of [[quest,"Quest"], [npc,"NPC"], [removed,"Deleted"]]) {
    await save(pc, id, {content:"<p>Local" + label + "</p>"});
    if (id === removed) await request(pi, doc(id), "DELETE");
    else await save(pi, id, {content:"<p>Remote" + label + "</p>"});
  }
  const independent = randomUUID();
  await request(pi, doc(independent) + "/draft?space=" + space, "PUT", {title:"Independent", content:"<p>Allowed through</p>"});
  await activate(action("resume"));
  await until("independent page", async () => (await index()).documents[independent]);
  assert(await has(pc, independent, "Allowed through"));
  assert(await has(pc, quest, "LocalQuest"));
  assert(await has(pi, quest, "RemoteQuest"));
  await viewport(pc, 390, "dark");
  await activate(action("review"));
  await wait("syncDialog.open && syncReview.querySelectorAll('select').length===3");
  const field = id => '#syncReview select[name="' + id + '"]';
  await checkDialog();
  await activate(`#syncReview article:has(select[name="${quest}"]) button`);
  await wait("syncReview.querySelector('.history-content')?.querySelector('.history-diff, p')");
  await checkDialog();
  for (const [id, choice] of [[quest,"both"], [npc,"incoming"], [removed,"local"]]) {
    await select(field(id), choice);
  }
  await press("syncSubmit");
  await wait("!syncDialog.open");
  const copy = () => index().then(({documents}) => Object.keys(documents).find(id => documents[id].title==="quests (copy)"));
  await until("resolved copy at Pi", async () => (await index(secondData)).documents[await copy()]);
  const extra = await copy();
  async function checkResolution(origin) {
    assert(await has(origin, quest, "LocalQuest"));
    assert(await has(origin, extra, "RemoteQuest"));
    assert(await has(origin, npc, "RemoteNPC"));
    assert(await has(origin, removed, "LocalDeleted"));
    const versions = {};
    for (const id of [quest, npc, removed]) {
      const url = doc(id) + "/history";
      const {entries, token} = await request(origin, url);
      versions[id] = entries.map(e => e.id);
      assert.equal(new Set(versions[id]).size, entries.length);
      const texts = [];
      for (const {id:version} of entries) {
        const view = await request(origin, url + "/" + version + "?token=" + encodeURIComponent(token));
        texts.push(view.html);
      }
      if (id === quest) {
        assert(entries.some(e => e.name==="Before travel" && e.pinned));
        assert(texts.some(text => text.includes("RemoteQuest")));
      } else if (id === npc) {
        assert(texts.some(text => text.includes("LocalNPC")));
        assert(texts.some(text => text.includes("ExternalPC")));
      } else {
        assert(entries.some(e => e.deleted));
      }
    }
    return versions;
  }
  const before = [await checkResolution(pc), await checkResolution(pi)];
  await navigate("about:blank", "true");
  await stopPC();
  await restartPi();
  await startPC();
  // A new edit makes the restart assertion depend on a completed exchange.
  await save(pi, independent, {content:"<p>Restarted</p>"});
  await until("post-restart sync", () => has(pc, independent, "Restarted"));
  assert.deepEqual([await checkResolution(pc), await checkResolution(pi)], before);
  assert.equal(await copy(), extra);
  await viewport(pc, 390, "light");
  await wait("document.querySelector('#syncConnections [data-action=now]')");
  assert(!await js("Boolean(document.querySelector('#syncConnections [data-action=review]')?.offsetWidth)"));
  assert(await js("document.documentElement.scrollWidth <= innerWidth+1"));
  await activate(action("disconnect"));
  await wait("syncDialog.open");
  await checkDialog();
  assert(await js("syncNotice.textContent.includes('Both servers keep')"));
  await press("syncCancel");
  await wait("!syncDialog.open");
  console.log("Review, unrelated changes, both parents in history and restart passed");

  // Delay an actual browser PUT until the PC receives a newer revision.
  // This simulates slow delivery without modifying the browser editor.
  await editor(pc, independent);
  const target = pc + doc(independent);
  await cdp.send("Fetch.enable", { patterns:[{urlPattern:target, requestStage:"Request"}] });
  await js("docInput.focus()");
  await cdp.send("Input.insertText", {text:"UnsavedDraft "});
  const intercepted = () => cdp.events.find(e => e.method==="Fetch.requestPaused" && e.params.request.method==="PUT");
  await until("intercepted draft", intercepted);
  await save(pi, independent, {content:"<p>ArrivedBeforeSave</p>"});
  await until("concurrent change", () => has(pc, independent, "ArrivedBeforeSave"));
  await cdp.send("Fetch.continueRequest", {requestId:intercepted().params.requestId});
  await until("HTTP 412 for the stale draft", () => cdp.events.some(e => e.method==="Network.responseReceived"
    && e.params.response.url===target && e.params.response.status===412));
  await wait("saveStatus.textContent.includes('File changed') && !saveStatus.hidden");
  await cdp.send("Fetch.disable");
  await press("saveStatus");
  await wait("fileConflictDialog.open");
  assert(await js(`document.querySelector('.doc-content').textContent.includes('UnsavedDraft')
    && openDiskVersion.pathname===location.pathname && downloadConflictEdits.offsetWidth>0
    && !window.dispatchEvent(new Event('beforeunload', {cancelable:true}))`));
  assert(await has(pc, independent, "ArrivedBeforeSave"));
  assert(!await has(pc, independent, "UnsavedDraft"));

  // Recover the rejected text through the same download control a writer
  // would use. The file must contain the local draft, never the incoming body.
  const downloads = path.join(path.dirname(secondData), "draft-downloads");
  await mkdir(downloads);
  await cdp.send("Page.setDownloadBehavior", {behavior:"allow", downloadPath:downloads});
  await press("downloadConflictEdits");
  await until("downloaded draft", async () => (await readdir(downloads)).some(name => name.endsWith(".html")));
  const [file] = await readdir(downloads);
  const draft = await readFile(path.join(downloads, file), "utf8");
  assert(draft.includes("UnsavedDraft") && draft.includes("Restarted") && !draft.includes("ArrivedBeforeSave"));

  await cdp.leaveConflictedTab(pc + "/storage");
  await activate(action("disconnect"));
  await wait("syncDialog.open && document.activeElement===syncCancel");
  await press("syncSubmit");
  await wait("!syncDialog.open && !syncConnections.children.length && syncStatus.textContent.includes('Disconnected')");
  for (const host of [pc, pi]) {
    assert.deepEqual(await request(host, "/api/sync"), []);
    assert(await has(host, independent, "ArrivedBeforeSave"));
    assert(await has(host, extra, "RemoteQuest"));
  }
  // Restarting the protected server invalidated the browser's old session.
  await viewport(pi, 390, "light");
  await wait("!syncConnections.children.length");
  const disconnected = cdp.events.length;
  for (const host of [pc, pi]) await editor(host, independent);
  assert(!cdp.events.slice(disconnected).some(e => e.method === "Network.requestWillBeSent"
    && new URL(e.params.request.url).pathname.startsWith("/api/sync")), "Unpaired editors requested sync");
  console.log("Revoked invitation and confirmed disconnect preserved both copies and stopped browser sync");

  const errors = [];
  for (const {method, params} of cdp.events.slice(startEvent)) {
    if (method === "Network.requestWillBeSent" && ["Fetch","XHR","EventSource"].includes(params.type)) {
      assert.equal(new URL(params.request.url).origin, new URL(params.documentURL).origin);
    }
    if (method === "Runtime.exceptionThrown") errors.push(params.exceptionDetails.text);
    if (method === "Runtime.consoleAPICalled" && params.type==="error") errors.push("console.error");
    if (method === "Log.entryAdded") {
      const {source,level,text,url} = params.entry;
      if (source==="network" && url===target && text.includes("412")) continue;
      if (level==="error" || source==="security") errors.push(text);
    }
  }
  assert.deepEqual(errors, []);
  console.log("Stale autosave rejected, draft downloaded, same-origin traffic and clean browser console passed");
}
