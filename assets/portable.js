import { headingAnchors } from "./doc/model.js";
import { checkEditors, refreshTabs } from "./transfer-events.js";

const get = id => document.getElementById("transfer" + id);
const dialog = get("Dialog");
const submit = get("Submit");
const cancel = get("Cancel");
const space = get("Space");
const file = get("File");
const mode = get("Mode");
const folder = get("Folder");
const content = get("Review");
const error = get("Error");
const progress = get("Progress");
const message = get("Message");
const scroll = dialog.querySelector(".transfer-scroll");
const endpoint = "/api/storage/import";
const groups = {
  conflicting: "Conflicting", deleted: "Deleted", restored: "Restored", added: "Added",
  updated: "Updated", renamed: "Renamed", locally_changed: "Locally changed", unchanged: "Unchanged",
};
const choices = {
  local: "Keep local", incoming: "Use incoming", both: "Keep both", skip: "Skip", copy: "Import a copy",
};
let exporting, preview, running, complete, needsReview;

function node(tag, text) {
  const item = document.createElement(tag);
  item.textContent = text;
  return item;
}

function status(label, event) {
  progress.hidden = !label;
  progress.removeAttribute("value");
  message.textContent = label;
  if (event?.lengthComputable) {
    progress.max = event.total;
    progress.value = event.loaded;
    message.textContent += " " + Math.floor(event.loaded * 100 / event.total) + "%";
  }
}

function transfer(path, body) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", path);
    if (body instanceof File) {
      xhr.upload.onprogress = event => status("Uploading", event);
      xhr.upload.onload = () => status("Checking files and version history…");
    } else {
      xhr.setRequestHeader("Content-Type", "application/json");
      body = JSON.stringify(body);
    }
    xhr.onerror = () => reject(Error("Connection lost. Check Storage and review the package again before retrying."));
    xhr.onload = () => {
      try {
        if (xhr.status === 401) throw Error("Sign in again and reopen Storage.");
        const result = JSON.parse(xhr.response);
        if (xhr.status === 409 && result.rows) return resolve({ stale: result });
        if (xhr.status !== 200) throw Error(result.error || "Choose a valid .grapho file.");
        resolve(result);
      } catch (e) {
        reject(e instanceof SyntaxError ? Error("Unexpected response. Check server and proxy upload limits.") : e);
      }
    };
    xhr.send(body);
  });
}

function updateAction() {
  submit.hidden = complete;
  submit.textContent = exporting ? "Export Space" : !preview || needsReview ? "Review" : "Apply changes";
  submit.disabled = running || (!exporting && !preview && !file.files.length);
  cancel.disabled = running;
  cancel.textContent = complete ? "Done" : "Cancel";
  for (const control of scroll.querySelectorAll("input,select")) control.disabled = running;
}

function show(outbound) {
  exporting = outbound;
  running = complete = needsReview = false;
  preview = null;
  get("Form").reset();
  error.hidden = true;
  status("");
  content.replaceChildren();
  get("Title").textContent = outbound ? "Export Space" : "Import Space";
  get("Notice").textContent = outbound
    ? "Only saved changes are included. Finish edits on every device first. The unencrypted file includes deleted pages, images and full version history."
    : "Choose a trusted .grapho file. Review its history and deleted pages before applying. Back up your library and finish open edits first.";
  for (const id of ["ModeLabel", "FolderLabel"]) get(id).hidden = true;
  get("SpaceLabel").hidden = !outbound;
  get("FileLabel").hidden = outbound;
  listSpaces(space, true);
  updateAction();
  dialog.showModal();
  (outbound ? space : file).focus();
}

export function listSpaces(select, general = false) {
  select.replaceChildren();
  if (general) select.add(new Option("General", "general"));
  for (const row of document.querySelectorAll("#spaceList [data-space-id]")) {
    const option = new Option(row.querySelector(".storage-space-name").textContent, row.dataset.spaceId);
    option.disabled = !row.querySelector(".backup-state").hidden;
    select.add(option);
  }
  if (general && select.length > 1 && !select.options[1].disabled) select.selectedIndex = 1;
}

function rowDetails(row, loadComparison, mode) {
  const entry = node("article", "");
  entry.append(node("strong", row.filename));
  if (row.local && row.local !== row.incoming) entry.append(node("p", "Local · " + row.local));
  if (row.incoming) entry.append(node("p", "Incoming · " + row.incoming));
  if (row.reason) entry.append(node("p", row.reason));
  if (row.copy_filename) entry.append(node("p", "Extra copy · " + row.copy_filename));
  if (row.local && row.choices.includes("both")) {
    const compare = node("button", "Compare versions");
    compare.type = "button";
    compare.className = "text-button";
    compare.onclick = async () => {
      compare.disabled = true;
      const panel = node("div", "Loading comparison…");
      panel.className = "history-content";
      panel.tabIndex = 0;
      entry.append(panel);
      try {
        const data = await loadComparison(row.id);
        const { showTransferComparison } = await import("./history.js");
        panel.replaceChildren();
        await showTransferComparison(panel, data[0], data[1]);
        panel.focus();
        compare.remove();
      } catch (e) {
        panel.textContent = e.message;
        compare.disabled = false;
      }
    };
    entry.append(compare);
  }
  if (row.choices.length && mode !== "preview") {
    const label = node("label", "Resolution for " + row.filename);
    label.className = "field";
    const select = node("select", "");
    select.name = row.id;
    select.required = true;
    select.oninvalid = () => { select.closest("details").open = true; };
    select.add(new Option("Choose a resolution", ""));
    for (const key of row.choices) {
      select.add(new Option(mode === "resolve" && key === "incoming" ? "Use remote" : choices[key], key));
    }
    label.append(select);
    entry.append(label);
  }
  return entry;
}

function review(result) {
  needsReview = false;
  preview = result;
  get("FileLabel").hidden = true;
  get("ModeLabel").hidden = !result.matched;
  get("FolderLabel").hidden = !result.new_space;
  get("Title").textContent = result.name;
  get("Notice").textContent = (result.new_space ? "Import as a new Space" : "Update existing Space") +
    " · " + result.rows.length + " documents · " + result.words + " new dictionary words. " +
    (result.matched && result.new_space ? "An independent copy gets new IDs. " : "") +
    (result.new_space ? "" : "Files stay in " + (result.folder || "the main data folder") + ". ");
  renderReview(content, result, async id => {
    const response = await fetch(endpoint + "/" + result.ticket + "/compare/" + id);
    const data = await response.json();
    if (!response.ok) throw Error(data.error);
    return data;
  });
  scroll.scrollTop = 0;
  scroll.focus();
}

// Both a manual archive and a paired peer use the server's Space review.
export function renderReview(content, result, loadComparison, mode = "import") {
  content.replaceChildren();
  for (const warning of result.warnings) content.append(node("p", warning));
  const headings = new Map();
  for (const [source, id, hash] of result.links.targets) {
    if (!headings.has(id)) {
      const blocks = (result.links.titles[id] || []).map(text => ({ type: "h1", runs: [{ text }] }));
      headings.set(id, new Set(headingAnchors(blocks)));
    }
    let anchor = hash;
    try { anchor = decodeURIComponent(hash); } catch { /* malformed fragment */ }
    if (!headings.get(id).has(anchor)) content.append(node("p", source + " links to a missing heading (#" + anchor + ")."));
  }
  for (const [key, title] of Object.entries(groups)) {
    const rows = result.rows.filter(row => row.group === key);
    if (!rows.length) continue;
    const section = node("details", "");
    section.open = ["conflicting", "deleted", "restored"].includes(key);
    section.append(node("summary", title + " (" + rows.length + ")"));
    if (key === "conflicting") section.append(node("p", mode === "preview"
      ? "These documents stay separate until you review the conflicts. Other documents sync automatically."
      : "Keep both leaves the local document at its original link. Both versions remain in history. Deleted versions appear in Recently deleted."));
    if (key === "deleted") section.append(node("p", "These pages will go to Recently deleted."));
    if (key === "locally_changed") section.append(node("p", mode !== "import"
      ? "Send local changes to the other server." : "Keep the work on this server."));
    for (const row of rows) section.append(rowDetails(row, loadComparison, mode));
    content.append(section);
  }
}

async function run(action) {
  if (running) return;
  error.hidden = true;
  running = true;
  updateAction();
  try {
    await action();
  } catch (e) {
    error.textContent = e.message;
    error.hidden = false;
  } finally {
    running = false;
    status("");
    updateAction();
    if (complete) cancel.focus();
    else if (document.activeElement === document.body) scroll.focus();
  }
}

async function download() {
  status("Preparing saved files and history…");
  await checkEditors(space.value);
  // A browser can exhaust temporary storage while spooling an XHR blob.
  // Build small blobs as the stream arrives and release the JS buffers.
  const response = await fetch("/api/storage/spaces/" + space.value + "/export", {
    method: "POST", redirect: "error",
  });
  if (response.status === 401) throw Error("Sign in again and reopen Storage.");
  if (!response.ok) {
    const result = await response.json().catch(() => null);
    throw Error(result?.error || "Export failed. Check Storage and try again.");
  }
  const total = response.headers.has("Content-Encoding") ? 0 : Number(response.headers.get("Content-Length"));
  const reader = response.body.getReader();
  const parts = [];
  let chunks = [], buffered = 0, loaded = 0, percent = -1;
  status("Downloading");
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    loaded += value.byteLength;
    buffered += value.byteLength;
    if (buffered >= 1024 * 1024) {
      parts.push(new Blob(chunks));
      chunks = [];
      buffered = 0;
    }
    if (total && Math.floor(loaded * 100 / total) !== percent) {
      percent = Math.floor(loaded * 100 / total);
      status("Downloading", { lengthComputable: true, loaded, total });
    }
  }
  if (total && loaded !== total) throw Error("Incomplete download. Check the connection and try again.");
  if (chunks.length) parts.push(new Blob(chunks));
  const blob = new Blob(parts, { type: "application/octet-stream" });
  const link = node("a", "");
  link.href = URL.createObjectURL(blob);
  link.download = space.selectedOptions[0].text.replace(/[<>:"/\\|?*]/g, "_") + ".grapho";
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 60000);
  dialog.close();
}

function options() {
  return { fork: mode.value === "fork", folder: get("FolderLabel").hidden ? null : folder.value.trim() || null };
}

async function receive() {
  if (!preview) {
    status("Uploading…");
    review(await transfer(endpoint, file.files[0]));
    return;
  }
  const route = endpoint + "/" + preview.ticket;
  if (needsReview) {
    status("Reviewing destination…");
    review(await transfer(route, options()));
    return;
  }
  status("Rechecking files and applying changes…");
  await checkEditors(null, preview.rows.map(row => row.id));
  const resolutions = Object.fromEntries([...content.querySelectorAll("select")].map(s => [s.name, s.value]));
  const result = await transfer(route + "/apply", { ...options(), token: preview.token, choices: resolutions });
  if (result.stale) {
    review(result.stale);
    throw Error("The destination changed. Review the refreshed list and apply again.");
  }
  complete = true;
  preview = null;
  get("ModeLabel").hidden = get("FolderLabel").hidden = true;
  get("Title").textContent = result.name;
  get("Notice").textContent = (result.created ? "Space imported. " : "Review complete. ") +
    result.changed.length + " documents written, " + result.kept + " kept local, " + result.skipped + " skipped.";
  content.replaceChildren(node("p", "Open Version history from a document’s menu for earlier and alternate versions. Recover deleted pages from Recently deleted in the library."));
  for (const name of result.copies) content.append(node("p", "Extra copy · " + name));
  scroll.scrollTop = 0;
  if (result.created || result.changed.length || result.words) {
    refreshTabs(result.changed);
    document.dispatchEvent(new Event("grapho-import"));
  }
}

function destinationChanged() {
  needsReview = true;
  get("FolderLabel").hidden = preview.matched && mode.value !== "fork";
  content.replaceChildren(node("p", "Review the new destination before applying."));
  updateAction();
}

document.getElementById("spaceExport").onclick = () => show(true);
document.getElementById("spaceReceive").onclick = () => show(false);
file.onchange = updateAction;
folder.oninput = mode.onchange = destinationChanged;
cancel.onclick = () => dialog.close();
dialog.oncancel = event => { if (running) event.preventDefault(); };
dialog.onclose = () => {
  if (preview) fetch(endpoint + "/" + preview.ticket, { method: "DELETE" }).catch(() => {});
  preview = null;
  file.value = "";
};
get("Form").onsubmit = event => {
  event.preventDefault();
  run(exporting ? download : receive);
};
