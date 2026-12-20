// node test/app-check.mjs --portable. Two independent processes, one Chrome
// profile and two actual browser downloads. Nothing reads a default library.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { bitmap, stop } from "./sync-fixtures.mjs";

async function peak(child) {
  try {
    if (process.platform === "win32") {
      return Number(execFileSync("powershell.exe", ["-NoProfile", "-Command",
        "(Get-Process -Id " + child.pid + ").PeakWorkingSet64"], { windowsHide: true }).toString().trim());
    }
    const status = await readFile("/proc/" + child.pid + "/status", "utf8");
    return Number(status.match(/VmHWM:\s*(\d+)/)[1]) * 1024;
  } catch { return "unavailable"; }
}

async function eventually(fn) {
  const end = Date.now() + 120000;
  while (Date.now() < end) {
    try { if (await fn()) return; } catch {}
    await sleep(100);
  }
  throw Error("Timed out waiting for fixture state");
}

export async function checkPortable({ binary, server, serverEnv, base, dataDir, cdp, evaluate, waitForExpression, freePort, waitFor }) {
  const root = await mkdtemp(path.join(os.tmpdir(), "grapho-exchange-"));
  const home = path.join(root, "Malbork", "docs");
  const away = path.join(root, "Pi", "different");
  const other = "http://127.0.0.1:" + await freePort();
  const secondData = path.join(root, "B");
  const config = path.join(root, "configB");
  const secondEnv = { ...serverEnv, GRAPHO_ADDR: new URL(other).host, GRAPHO_DATA_DIR: secondData,
    HOME: config, APPDATA: config, XDG_CONFIG_HOME: config,
    GRAPHO_PASSWORD_HASH: "$argon2id$v=19$m=19456,t=2,p=1$aGlzdG9yeS1maXh0dXJl$2HEWZojMYwhYnDqxR/kXh+1UVM0Qchz09ehNE2CQr+c" };
  let a = server, b, cookie = "";
  const start = env => spawn(binary, [], { env, cwd: root, windowsHide: true, stdio: "inherit" });
  const doc = id => "/api/documents/" + id;
  const upload = "/api/storage/import";
  const request = async (server, url, method = "GET", data, expected) => {
    const raw = Buffer.isBuffer(data);
    const response = await fetch(server + url, { method, headers: { origin: server,
      cookie: server === other ? cookie : "", "Content-Type": raw ? "application/octet-stream" : "application/json" },
      body: raw ? data : JSON.stringify(data) });
    if (expected ? response.status !== expected : !response.ok) {
      throw Error([url, response.status, (await response.text()).slice(0,600)].join(" "));
    }
    if (url.endsWith("/export")) return Buffer.from(await response.arrayBuffer());
    if (response.status !== 204) return response.json();
  };
  const save = async (server, id, patch) => {
    const { file_revision } = await request(server, doc(id));
    return request(server, doc(id), "PUT", { ...patch, file_revision });
  };
  const login = async () => {
    const r = await fetch(other + "/api/session", {method:"POST", headers:{"Content-Type":"application/json"},
      body: JSON.stringify({ password:"fixture-password" })});
    assert.equal(r.status, 204);
    cookie = r.headers.get("set-cookie").split(";")[0];
  };
  const js = code => evaluate(cdp, code);
  const wait = async code => {
    if (!await waitForExpression(cdp, code, process.argv.includes("--small") ? 10000 : 120000)) {
      throw Error(code + "\n" + await js("location.href + ' ' + document.body.innerText.slice(-700)"));
    }
  };
  let mobile = false;
  const viewport = async (server, width, theme) => {
    mobile = width === 390;
    await cdp.send("Emulation.setDeviceMetricsOverride", { width, height: mobile ? 800 : 920, deviceScaleFactor: 1, mobile });
    await cdp.send("Emulation.setTouchEmulationEnabled", {enabled: mobile});
    await cdp.send("Page.navigate", {url: server + "/storage"});
    await wait("location.origin === '" + server + "' && document.readyState==='complete'");
    if (await js("Boolean(document.getElementById('loginForm'))")) {
      await js("password.value = 'fixture-password';loginSubmit.click()");
    }
    await wait("document.getElementById('spaceAdd')?.hidden===false");
    await js("localStorage.setItem('grapho-theme','" + theme + "'); document.documentElement.dataset.theme='" + theme + "'");
  };
  const fits = async () => {
    assert(await js("document.documentElement.scrollWidth <= innerWidth+1 && transferDialog.scrollWidth<=transferDialog.clientWidth+1 && transferDialog.contains(document.activeElement) && transferSubmit.getBoundingClientRect().bottom<=innerHeight+1 && [...transferDialog.querySelectorAll('.transfer-scroll')].every(e=>e.scrollWidth<=e.clientWidth+1)"), "Review overflow or lost focus");
  };
  const press = async id => {
    const {x,y} = await js("(() => {const e=document.getElementById('" + id + "'); e.scrollIntoView({block:'center',behavior:'instant'}); const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2}})()");
    if (mobile) {
      await cdp.send("Input.dispatchTouchEvent",{type:"touchStart",touchPoints:[{x,y}]});
      await cdp.send("Input.dispatchTouchEvent",{type:"touchEnd",touchPoints:[]});
    } else {
      await js("document.getElementById('" + id + "').focus()");
      for (const type of ["keyDown","keyUp"]) await cdp.send("Input.dispatchKeyEvent", {type, key:"Enter",code:"Enter",windowsVirtualKeyCode:13, text:type==="keyDown"?"\r":undefined});
    }
  };
  const submit = async () => {
    await press("transferSubmit");
    await wait("!transferDialog.open || !transferCancel.disabled");
    if (!await js("transferError.hidden")) {
      const failures = cdp.events.filter(e => e.method === "Log.entryAdded" && e.params.entry.level === "error");
      assert.fail([await js("transferError.textContent"), ...failures.slice(-3).map(e => e.params.entry.text)].join("\n"));
    }
  };
  const download = async name => {
    const downloads = path.join(root,name);
    await mkdir(downloads);
    await cdp.send("Page.setDownloadBehavior",{behavior:"allow",downloadPath:downloads});
    await press("spaceExport");
    await wait("transferDialog.open");
    await fits();
    const before = Date.now();
    await submit();
    const file = path.join(downloads,"Malbork.grapho");
    await eventually(async () => (await readdir(downloads)).includes("Malbork.grapho"));
    const bytes = await readFile(file);
    console.log(name, bytes.length, "bytes", Date.now()-before, "ms browser export");
    return {file,bytes};
  };
  const preview = async file => {
    await press("spaceReceive");
    await wait("transferDialog.open");
    const {root} = await cdp.send("DOM.getDocument");
    const {nodeId} = await cdp.send("DOM.querySelector",{nodeId:root.nodeId,selector:"#transferFile"});
    await cdp.send("DOM.setFileInputFiles",{nodeId,files:[file]});
    await wait("!transferSubmit.disabled");
    await submit();
    await wait("transferReview.querySelector('summary')");
    await fits();
  };
  const measure = async (name, fn) => {
    const begin = Date.now();
    await fn();
    console.log(name, Date.now()-begin, "ms");
  };
  const board = randomUUID(), drawing = randomUUID(), removed = randomUUID(), unrelated = randomUUID();
  const thumb = bitmap(8,8);
  const oldImage = "data:image/png;base64," + bitmap(5,5).toString("base64");
  const backup = path.join(root,"backupB");
  const png = "data:image/png;base64," + thumb.toString("base64");
  const large = process.argv.includes("--small") ? png : "data:image/png;base64," + bitmap(2300,2200).toString("base64");
  const startEvent = cdp.events.length;
  try {
    b = start(secondEnv);
    await waitFor(other + "/api/health", 10000);
    for (const url of [upload, upload + "/" + randomUUID() + "/apply", "/api/storage/spaces/general/export"]) {
      assert.equal((await fetch(other + url, { method: "POST" })).status,401);
    }
    await login();
    await mkdir(home,{ recursive:true });
    await writeFile(path.join(home,"sentinel.txt"),"untouched");
    await writeFile(path.join(home,"quests.md"),"First quest");
    await writeFile(path.join(home,"npcs.md"),"## Keeper\n\nMeet the keeper.");
    const {spaces} = await request(base,"/api/storage/spaces","POST",{name:"Malbork",folder:home,import_markdown:true});
    const space = spaces[0].id;
    const index = async (root = dataDir) => JSON.parse(await readFile(path.join(root,"metadata.json"),"utf8"));
    const ids = Object.entries((await index()).documents);
    const quest = ids.find(([,m])=>m.filename==="quests.md")[0];
    const npc = ids.find(([,m])=>m.filename==="npcs.md")[0];
    const target = "/doc/" + npc + "#keeper";
    await request(base,doc(unrelated)+"/draft","PUT",{title:"Outside",content:"<p>unrelated secret</p>"});
    await save(base,npc,{content:'<h2>Keeper</h2><p><a href="/doc/'+quest+'">Quest</a></p>'});
    const rich = '<p><a href="'+base+target+'">Keeper</a> <a href="'+target+'">Local</a> <a href="https://example.org'+target+'">External</a> <a href="/doc/'+unrelated+'">Elsewhere</a></p>' +
        '<table><thead><tr><th>Label</th></tr></thead><tbody><tr><td><strong>Rich</strong></td></tr></tbody></table><img src="'+png+'" width="8" height="8" data-width="64">';
    await save(base,quest,{content:'<p>First image</p><img src="'+oldImage+'">'});
    let past = await request(base,doc(quest)+"/history");
    past = await request(base,doc(quest)+"/history","POST",{action:"save",name:"Removed image",token:past.token});
    const oldVersion=past.entries[0].id;
    await save(base,quest,{paper_width:780,content:rich});
    const sourceBody=await request(base,doc(quest));
    const h = doc(quest)+"/history";
    let versions = await request(base,h);
    versions = await request(base,h,"POST",{action:"save",name:"Before travel",token:versions.token});
    const named = versions.entries[0].id;
    await request(base,h,"POST",{action:"pin",version:named,pinned:true,token:versions.token});
    const boardSource = "# Tasks\n\n## First\n- Apple: [Keeper]("+base+target+")\n- Pear\n\n## Done\n";
    await request(base,doc(board)+"/board?draft=true&space="+space,"PUT",{markdown:boardSource});
    const image={id:randomUUID(),type:"image",start:[-15,0],end:[400,350],src:large,link:base+target,angle:0.25,flip_x:true};
    await request(base,doc(drawing)+"/drawing?draft=true&space="+space,"PUT",{title:"Map",version:19,elements:[image]});
    await request(base,doc(removed)+"/draft?space="+space,"PUT",{title:"Old page",content:"<p>Old text</p>"});
    await request(base,doc(removed),"DELETE");
    await request(base,"/api/spelling/words?space="+space,"POST",{word:"malbork"});
    await request(base,"/api/spelling/words","POST",{word:"unrelatedword"});
    const getPackage = host => request(host,"/api/storage/spaces/"+space+"/export","POST");
    console.log("Seeded independent origins");
    await viewport(base,1280,"dark");
    // A reply from a dirty editor on this origin must prevent the download.
    await js(`window.dirtyEditor = new BroadcastChannel("grapho-transfer");
      dirtyEditor.onmessage = ({ data }) => dirtyEditor.postMessage({ blocked: data.probe })`);
    await press("spaceExport");
    await press("transferSubmit");
    await wait("!transferError.hidden && transferError.textContent.includes('pending changes')");
    await js("dirtyEditor.close()");
    await press("transferCancel");
    await wait("!transferDialog.open");
    const outgoing = await download("outgoing");
    for (const value of ["unrelated secret","unrelatedword","sentinel.txt",base,home, "GRAPHO_PASSWORD"]) assert(!outgoing.bytes.includes(value),value);
    console.log("A peak working set (bytes)",await peak(a));
    await request(other,"/api/storage/backups","POST",{path:backup});
    if (outgoing.bytes.length > 1024*1024) {
      await request(other,"/api/storage/drawing-limit","PUT",{limit_mib:1});
      const rejected=await request(other,upload,"POST",outgoing.bytes,400);
      assert.match(rejected.error,/drawing limit/i);
      await request(other,"/api/storage/drawing-limit","PUT",{limit_mib:null});
    }
    await viewport(other,390,"light");
    await preview(outgoing.file);
    await press("transferCancel");
    await wait("!transferDialog.open");
    assert.deepEqual((await request(other,"/api/storage")).spaces,[]);
    assert.deepEqual(await readdir(secondData).then(files=>files.filter(f=>f.endsWith(".md"))),[]);
    await measure("Upload and preview",()=>preview(outgoing.file));
    assert(await js("transferReview.textContent.includes('out-of-Space')"));
    assert(!(await js("transferReview.textContent.includes('missing heading (#keeper)')")));
    assert.deepEqual((await request(other,"/api/storage")).spaces,[]);
    await js("transferFolder.value="+JSON.stringify(away)+";transferFolder.dispatchEvent(new Event('input'))");
    await submit();
    await fits();
    await measure("Import",submit);
    await wait("transferCancel.textContent==='Done'");
    await press("transferCancel");
    await stop(a);
    console.log("B peak working set after import (bytes)",await peak(b));
    const bIndex=await index(secondData);
    assert.equal(bIndex.spaces[space].folder,away);
    assert.deepEqual(Object.keys(bIndex.documents).sort(),[quest,npc,removed,board,drawing].sort());
    await eventually(async()=> (await index(backup)).documents[quest]);
    const mirrored=await index(backup);
    assert(!mirrored.documents[removed] && !mirrored.documents[quest].timeline && !mirrored.spaces[space].folder);
    assert.equal(await readFile(path.join(backup,quest+".md"),"utf8"),await readFile(path.join(away,"quests.md"),"utf8"));
    const body = await request(other,doc(quest));
    assert.equal(body.paper_width,780);
    assert.equal(body.content,sourceBody.content.replaceAll(base,""));
    assert(body.content.includes("https://example.org"+target));
    assert(body.content.includes('href="'+target+'"'));
    assert(body.content.includes("<table>") && /<(strong|b)>Rich<\//.test(body.content),body.content.slice(0,600));
    const [asset]=Object.keys(bIndex.documents[quest].images);
    assert.deepEqual(await readFile(path.join(away,asset)),thumb);
    assert.deepEqual(await request(other,"/api/spelling/words?space="+space),["malbork"]);
    const bm = await request(other,doc(board)+"/board");
    assert.equal(bm.markdown,boardSource.replace(base,""));
    const scene=await request(other,doc(drawing)+"/drawing?scene=true&version=19");
    assert(scene.elements[0].src===large);
    assert.equal(scene.elements[0].link,target);
    assert.equal(scene.elements[0].angle,0.25);
    assert(scene.elements[0].flip_x);
    const bh=await request(other,h);
    assert(bh.entries.some(r=>r.name==="Before travel" && r.pinned));
    const oldPreview=await request(other,h+"/"+oldVersion+"?token="+encodeURIComponent(bh.token));
    assert(oldPreview.html.includes(oldImage));
    await request(other,doc(drawing)+"/drawing","PUT",{title:"Map",version:19,elements:[{...scene.elements[0],end:[500,450]}]});
    // Follow the exported link out of the original rich document in Chrome.
    await cdp.send("Page.navigate",{url:other+"/doc/"+quest});
    await wait("document.querySelector('.m-link') && document.getElementById('paper').getAttribute('aria-busy')==='false'");
    await js("document.querySelector('.m-link').click()");
    await wait("!document.getElementById('linkPopover').hidden");
    assert.equal(await js("linkOpen.href"),other+target);
    await press("linkOpen");
    await wait("location.href==="+JSON.stringify(other+target));
    await wait("document.querySelector('.doc-line')?.textContent.includes('Keeper')");
    assert.equal(await js("location.hash"),"#keeper");
    await press("documentTitle");
    await cdp.send("Input.insertText",{text:"Mobile"});
    await eventually(async()=> (await request(other,doc(npc))).title.includes("Mobile"));
    await request(other,doc(board)+"/board","PUT",{file_revision:bm.file_revision,markdown:bm.markdown.replace("- Pear\n","").replace("## Done\n","## Done\n- Pear\n")});
    await request(other,doc(removed)+"/restore","POST");
    await save(other,quest,{content:body.content+"<p>Edited away</p>"});
    await viewport(other,390,"dark");
    const returned=await download("return");
    assert(returned.bytes.length<outgoing.bytes.length+32768,"An unchanged bitmap must be stored once across versions");
    a=start(serverEnv);
    await waitFor(base+"/api/health",15000);
    await viewport(base,1280,"light");
    await measure("Return preview",()=>preview(returned.file));
    assert.equal(await js("transferMode.value"),"update");
    assert(await js("['Renamed','Updated','Restored'].every(s=>transferReview.textContent.includes(s))"));
    await measure("Update",submit);
    await wait("transferCancel.textContent==='Done'");
    await press("transferCancel");
    assert((await request(base,doc(npc))).title.includes("Mobile"));
    assert((await request(base,doc(quest))).content.includes("Edited away"));
    assert.equal((await request(base,doc(removed))).title,"Old page");
    assert((await request(base,doc(board)+"/board")).markdown.endsWith("## Done\n- Pear\n"));
    const homeMap=await request(base,doc(drawing)+"/drawing?scene=true&version=19");
    assert.deepEqual(homeMap.elements[0].end,[500,450]);
    assert(homeMap.elements[0].src===large);
    assert.equal(homeMap.elements[0].link,target);
    console.log("A peak working set after return (bytes)",await peak(a));
    assert.deepEqual(await readFile(path.join(home,asset)),thumb);
    assert.equal((await index()).spaces[space].folder,home);
    assert.equal(await readFile(path.join(home,"sentinel.txt"),"utf8"),"untouched");
    const archived=await request(base,h);
    const historic=await request(base,h+"/"+named+"?token="+encodeURIComponent(archived.token));
    assert(historic.html.includes(png) && !historic.html.includes("Edited away"));
    assert(archived.entries.find(e=>e.id===named).pinned);
    assert((await request(base,"/api/documents/search?q=Edited%20away")).matches.some(r=>r.id===quest));
    const apply=(review,choices={},expected)=>request(base,upload+"/"+review.ticket+"/apply","POST",{token:review.token,choices},expected);
    const before=await index();
    const again=await request(base,upload,"POST",returned.bytes);
    assert(again.rows.every(row=>row.group==="unchanged"),JSON.stringify(again.rows));
    assert.deepEqual((await apply(again)).changed,[]);
    assert.deepEqual(await index(),before);
    assert.deepEqual(await request(base,h),archived);
    await cdp.send("Page.navigate",{url:base+"/doc/"+quest});
    await wait("document.querySelector('.m-link') && document.getElementById('paper').getAttribute('aria-busy')==='false'");
    await js("document.querySelector('.m-link').click()");
    await wait("!document.getElementById('linkPopover').hidden");
    assert.equal(await js("linkOpen.href"),base+target);
    await press("linkOpen");
    await wait("location.href==="+JSON.stringify(base+target));
    await wait("document.querySelector('.doc-line')?.textContent.includes('Keeper')");
    console.log("Round trip, editor, versions, dictionary and no-op passed");

    // Continue on the actual two installations and exchange points, including
    // the dedicated folders, protected second origin and backup mirror.
    if (process.argv.includes("--sync")) {
      const { checkSync } = await import("./sync-check.mjs");
      await checkSync({
        cdp, js, wait, viewport, press, request, save, index, startEvent,
        base, other, home, secondData, backup, space, quest, npc, removed, board, drawing, large,
        stopPC: () => stop(a),
        async startPC() {
          a = start(serverEnv);
          await waitFor(base + "/api/health", 15000);
        },
        async restartPi() {
          await stop(b);
          b = start(secondEnv);
          await waitFor(other + "/api/health", 15000);
          await login();
        },
      });
      return;
    }

    await save(base,quest,{content:"<p>Local quest</p>"});
    await save(other,quest,{content:body.content+"<p>Incoming quest</p>"});
    await request(other,doc(removed),"DELETE");
    await save(base,removed,{content:"<p>Local kept</p>"});
    await save(other,npc,{content:"<p>Incoming keeper</p>"});
    await request(other,doc(board)+"/board","PUT",{file_revision:(await request(other,doc(board)+"/board")).file_revision,markdown:"# Occupied\n\n## First\n- Changed\n"});
    await writeFile(path.join(home,"Occupied.md"),"not mine");
    const diverged=await getPackage(other);
    let review=await request(base,upload,"POST",diverged);
    const localName=(await index()).documents[npc].filename;
    await writeFile(path.join(home,localName),"External keeper");
    review=await apply(review,{},409);
    assert([npc,quest,removed,board].every(id=>review.rows.find(r=>r.id===id).group==="conflicting"),JSON.stringify(review.rows));
    const views=await request(base,upload+"/"+review.ticket+"/compare/"+npc);
    assert(views[0].html.includes("External keeper") && views[1].html.includes("Incoming keeper"));
    await request(base,upload+"/"+review.ticket,"DELETE");
    const file=path.join(root,"conflicts.grapho");
    await writeFile(file,diverged);
    await viewport(base,390,"dark");
    await preview(file);
    await js("transferForm.elements.namedItem('" + npc + "').closest('article').querySelector('button').click()");
    await wait("transferReview.querySelector('.history-content')?.querySelector('.history-diff, p')");
    await fits();
    const decisions = {[npc]:"incoming",[quest]:"both",[removed]:"local",[board]:"incoming"};
    await js("for(const s of transferReview.querySelectorAll('select')) s.value=("+JSON.stringify(decisions)+")[s.name]");
    await submit();
    await wait("transferCancel.textContent==='Done'");
    await press("transferCancel");
    await stop(a);
    a=start(serverEnv);
    await waitFor(base+"/api/health",15000);
    assert((await request(base,doc(quest))).content.includes("Local quest"));
    assert((await request(base,doc(npc))).content.includes("Incoming keeper"));
    assert((await request(base,doc(removed))).content.includes("Local kept"));
    const final=await index();
    const [copy]=Object.entries(final.documents).find(([,m])=>m.title==="quests (copy)");
    assert((await request(base,doc(copy))).content.includes("Incoming quest"));
    assert((await request(base,doc(copy)+"/history")).entries.some(r=>r.name==="Before travel" && r.pinned));
    assert.equal(await readFile(path.join(home,"Occupied.md"),"utf8"),"not mine");
    assert.notEqual(final.documents[board].filename,"Occupied.md");
    const nh=await request(base,doc(npc)+"/history");
    const external=nh.entries.find(r=>r.reason==="External edit");
    assert((await request(base,doc(npc)+"/history/"+external.id+"?token="+encodeURIComponent(nh.token))).html.includes("External keeper"));
    assert.deepEqual((await apply(await request(base,upload,"POST",diverged))).changed,[]);
    const prior=await request(base,upload,"POST",outgoing.bytes);
    assert(prior.rows.some(r=>r.group==="locally_changed"));
    await request(base,upload+"/"+prior.ticket,"DELETE");
    assert.deepEqual(await index(),final);
    const errors=cdp.events.slice(startEvent).filter(e=>e.method==="Runtime.exceptionThrown" ||
      e.method==="Log.entryAdded" && (e.params.entry.source==="security" || e.params.entry.level==="error"));
    assert.deepEqual(errors.map(e=>e.params.entry?.text || e.params.exceptionDetails?.text),[]);
    console.log("Restart, stale external edit, conflicts, collision, cancel and browser errors passed");
  } finally {
    await stop(a);
    await stop(b);
    await rm(root,{recursive:true,force:true,maxRetries:5});
  }
}
