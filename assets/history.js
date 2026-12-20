// Loaded only when an editor opens Version history. No editable document,
// autosave listeners or live links are mounted in a preview.
import { parseBoard } from "./board-markdown.js";

function node(tag, text, className) {
  const element = document.createElement(tag);
  if (text != null) element.textContent = text;
  if (className) element.className = className;
  return element;
}

function button(text, action, primary = false) {
  const control = node("button", text, "button " + (primary ? "button-primary" : "button-quiet"));
  control.type = "button";
  control.addEventListener("click", action);
  return control;
}

function question(title, detail, action, value) {
  const dialog = node("dialog", null, "history-question");
  dialog.setAttribute("aria-labelledby", "historyQuestion");
  const heading = node("h3", title);
  heading.id = "historyQuestion";
  const form = node("form");
  const cancel = button("Cancel", () => dialog.close());
  const accept = node("button", action, "button button-primary");
  const input = node("input");
  form.append(heading);
  if (detail) form.append(node("p", detail));
  if (value !== undefined) {
    input.placeholder = "Version name";
    input.setAttribute("aria-label", input.placeholder);
    input.value = value;
    input.maxLength = 100;
    input.required = action !== "Rename";
    form.append(input);
  }
  const actions = node("div", null, "history-actions");
  actions.append(cancel, accept);
  form.append(actions);
  dialog.append(form);
  document.body.append(dialog);
  form.addEventListener("submit", event => {
    event.preventDefault();
    if (input.required && !input.value.trim()) return input.focus();
    dialog.close("accept");
  });
  dialog.showModal();
  if (value === undefined) cancel.focus();
  else input.select();
  return new Promise(resolve => dialog.addEventListener("close", () => {
    dialog.remove();
    resolve(dialog.returnValue === "accept" ? input.value.trim() : null);
  }, { once: true }));
}

export async function openHistory(trigger, flush) {
  if (document.querySelector(".version-history")) return;
  const dialog = node("dialog", null, "version-history");
  dialog.setAttribute("aria-labelledby", "historyTitle");
  const header = node("header");
  const heading = node("h2", "Version history");
  heading.id = "historyTitle";
  const close = button("Close", () => dialog.close());
  const save = button("Save named version", () => nameVersion(null), true);
  save.disabled = true;
  header.append(heading, save, close);
  const message = node("p", "Saving pending edits…", "history-message");
  message.setAttribute("role", "status");
  const layout = node("div", null, "history-layout");
  const list = node("nav");
  list.setAttribute("aria-label", "Versions");
  const panel = node("section");
  panel.setAttribute("aria-label", "Version preview");
  layout.append(list, panel);
  dialog.append(header, message, layout);
  document.body.append(dialog);
  let base, listing, selected, current, version, comparing = false, writing = false;
  let requestNumber = 0;
  let controller;
  dialog.addEventListener("cancel", event => { if (writing) event.preventDefault(); });
  dialog.addEventListener("close", () => {
    controller?.abort();
    dialog.remove();
    trigger.focus({ preventScroll: true });
  });
  dialog.showModal();

  function report(error) {
    if (error.name !== "AbortError") message.textContent = error.message;
  }

  async function request(url, options = {}) {
    const response = await fetch(url, options);
    if (!response.ok) {
      const problem = await response.json().catch(() => null);
      throw new Error(problem?.error || "Could not read version history. Reopen the document and try again.");
    }
    return response.json();
  }

  function renderList() {
    const offset = list.scrollTop;
    list.replaceChildren();
    const rows = [...listing.entries];
    if (listing.pending || !rows.length) {
      rows.unshift({ id: "current", at: listing.updated_at, title: listing.title,
        reason: listing.pending ? "Saved edits since the latest checkpoint" : "No checkpoints yet" });
    }
    for (const [i, entry] of rows.entries()) {
      const row = node("button");
      row.type = "button";
      row.dataset.version = entry.id;
      const label = [entry.number && "v" + entry.number, i === 0 && "Current",
        entry.pinned && "Pinned"].filter(Boolean).join(" · ");
      const source = entry.restored_from && rows.find(r => r.id === entry.restored_from);
      row.append(node("strong", label), node("span", entry.name || entry.title),
        node("time", new Date(entry.at).toLocaleString()),
        node("small", entry.reason + (source ? " from v" + source.number : "")));
      if (entry.summary) row.append(node("small", entry.summary));
      row.setAttribute("aria-pressed", String(entry.id === selected?.id));
      row.addEventListener("click", () => select(entry));
      list.append(row);
    }
    list.scrollTop = offset;
  }

  async function change(payload) {
    if (writing) return;
    writing = true;
    close.disabled = save.disabled = true;
    layout.inert = true;
    message.textContent = "Saving…";
    try {
      const editor = await flush();
      if (!editor || editor.revision !== listing.revision) {
        throw new Error("The editor has changed. Close history and check your edits first.");
      }
      listing = await request(base, { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...payload, token: listing.token }) });
      if (payload.action === "restore") {
        location.reload();
        return;
      }
      message.textContent = "";
      if (payload.action === "save") {
        requestNumber++;
        controller?.abort();
        selected = version = current = null;
        list.scrollTop = 0;
        renderList();
        introduction();
      } else {
        selected = listing.entries.find(r => r.id === selected.id);
        renderList();
        await renderPanel();
      }
    } catch (error) {
      report(error);
    } finally {
      layout.inert = false;
      writing = close.disabled = save.disabled = false;
      (list.querySelector('[aria-pressed="true"]') || list.firstChild)?.focus();
    }
  }

  async function nameVersion(entry) {
    const name = await question(entry ? "Name v" + entry.number : "Save named version",
      entry ? "Clear the name to remove it." : "Create a checkpoint of your saved work.",
      entry ? "Rename" : "Save", entry?.name || "");
    if (name !== null) change({ action: entry ? "rename" : "save", name, version: entry?.id });
  }

  async function restore() {
    const number = listing.entries.length + (listing.pending ? 2 : 1);
    const kind = version.extension || version.kind;
    const detail = "Replace “" + listing.title + "” (" + listing.filename + ") with the " + kind +
      " “" + version.title + "” (" + version.filename + ")" +
      (kind === "dialogue" ? ", including all replies, rules and node positions. " : ", including its content, images and layout. ") +
      (version.collision ? "A title or filename overlaps another file. Grapho will use the filename shown above and will leave other files alone. " : "") +
      (listing.pending ? "Saved edits will first become v" + (number - 1) + ". " : "") +
      "All versions, links and the current Space (“" + listing.space + "”) will be kept. The result will be active.";
    if (await question("Restore v" + selected.number + " as v" + number + "?", detail, "Restore") !== null) {
      change({ action: "restore", version: selected.id, filename: version.filename, collision: version.collision });
    }
  }

  function introduction() {
    const count = listing.entries.length;
    const hint = node("div", null, "history-hint");
    hint.append(node("h3", listing.title), node("p", count === 1 ? "1 checkpoint" : count + " checkpoints"),
      node("p", count ? "Select a version to preview it or compare it with your saved work."
        : "Save a named version now, or keep writing. Grapho will keep the original before the next edit."));
    panel.replaceChildren(hint);
  }

  async function select(entry, compare = false) {
    const sequence = ++requestNumber;
    controller?.abort();
    controller = new AbortController();
    const load = id => request(base + "/" + id + "?token=" + encodeURIComponent(listing.token), { signal: controller.signal });
    if (selected?.id !== entry.id) version = null;
    selected = entry;
    comparing = compare;
    for (const row of list.children) row.setAttribute("aria-pressed", String(row.dataset.version === entry.id));
    panel.replaceChildren(node("p", "Loading preview…"));
    try {
      const data = version || await load(entry.id);
      if (sequence !== requestNumber) return;
      version = data;
      if (compare && !current) current = await load("current");
      if (sequence !== requestNumber) return;
      await renderPanel();
      if (compare || !list.contains(document.activeElement)) panel.querySelector("button")?.focus({ preventScroll: true });
    } catch (error) {
      if (sequence === requestNumber) panel.replaceChildren(node("p", error.message));
    }
  }

  async function renderPanel() {
    const actions = node("div", null, "history-actions");
    const isCurrent = !selected.number || (!listing.pending && selected.id === listing.entries[0].id);
    if (!isCurrent) actions.append(button(comparing ? "Preview" : "Compare with current", () => select(selected, !comparing)));
    actions.append(button("Download", () => download(version, selected)));
    if (selected.number) {
      actions.append(button("Name", () => nameVersion(selected)),
        button(selected.pinned ? "Unpin" : "Pin", () => change({ action: "pin", version: selected.id, pinned: !selected.pinned })));
      if (!isCurrent) actions.append(button("Restore", restore, true));
    }
    const content = node("div", null, "history-content");
    content.tabIndex = 0;
    panel.replaceChildren(actions, content);
    const label = selected.number ? "v" + selected.number : "Current";
    content.append(node("h3", label + " · " + version.title));
    if (comparing) content.append(node("p", "Compared with current · " + current.title));
    if (version.kind === "extension") {
      extensionView(content, version, comparing ? current : null);
      if (version.extension === "dialogue") {
        content.append(node("p", "Download saves a .dialogue.json file. Open Files in a dialogue to import it.", "history-help"));
      }
    } else if (version.kind === "drawing") {
      await drawings(content, comparing ? [version, current] : [version], label);
    } else if (comparing) {
      if (version.kind === "board" && current.kind === "board") {
        boardChanges(content, version, current);
      } else {
        documentChanges(content, version, current);
      }
      if (version.width !== current.width) {
        content.append(node("p", "Paper width changed from " + (version.width || "default") + " to " + (current.width || "default") + "."));
      }
    } else if (version.kind === "board") {
      boardView(content, version.markdown);
    } else {
      const preview = node("div", null, "history-paper");
      if (version.width) preview.style.maxWidth = version.width + "px";
      preview.append(safeFragment(version.html));
      content.append(preview);
    }
  }

  try {
    const editor = await flush();
    if (!editor) throw new Error("Save your document first. Resolve any pending edits and try again.");
    base = "/api/documents/" + editor.id + "/history";
    listing = await request(base);
    if (listing.revision !== editor.revision) throw new Error("The saved document has changed. Reopen it to see the latest history.");
    save.disabled = false;
    message.textContent = "";
    renderList();
    introduction();
    list.firstChild.focus();
  } catch (error) {
    report(error);
  }
}

function safeFragment(html) {
  const template = document.createElement("template");
  template.innerHTML = html; // server-sanitized, inert until links are removed
  for (const link of template.content.querySelectorAll("a")) link.removeAttribute("href");
  for (const image of template.content.querySelectorAll("img")) {
    if (!/^data:image\/(png|jpeg|webp|gif|avif);base64,/.test(image.getAttribute("src"))) image.remove();
  }
  return template.content;
}

function download(data, entry) {
  const drawing = data.kind === "drawing";
  const extension = data.kind === "extension";
  const suffix = extension ? "." + data.extension + ".json" : drawing ? ".drawing.json" : ".md";
  let body = extension ? JSON.stringify(data.body, null, 2) : drawing ? JSON.stringify(data.scene) : data.markdown;
  if (data.kind === "document" && data.html.includes("<img")) {
    // Managed images are rendered in source order. Inline the original
    // bitmaps in a standalone download, leaving the live Markdown alone.
    const images = [...safeFragment(data.html).querySelectorAll("img")];
    const references = /(!\[[^\n]*?\]\(|<img [^>]*?src=")([a-f0-9-]{36}-[a-f0-9]{64}\.(?:png|jpg|webp|gif|avif))(?=\)|")/gi;
    body = body.replace(references, (match, prefix) => {
      const image = images.shift();
      return image ? prefix + image.getAttribute("src") : match;
    });
  }
  const url = URL.createObjectURL(new Blob([body], { type: drawing || extension ? "application/json" : "text/markdown;charset=utf-8" }));
  const link = node("a");
  link.href = url;
  link.download = data.title.replace(/[\\/:*?"<>|]/g, "_") + (entry.number ? " v" + entry.number : "") + suffix;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 30000);
}


// Work from the selected version toward the current version. Cap the middle
// matrix so comparing two unrelated books cannot lock up the editor.
export function wordDiff(before, after) {
  const tokens = text => text.replace(/data:image\/[^\s)]*/gi, "[image]")
    .replace(/[\da-f-]{36}-[\da-f]{64}\.(png|jpg|webp|gif|avif)/gi, name => "[image " + name.slice(37, 45) + "]")
    .match(/\s+|[\p{L}\p{M}\p{N}_]+|[^\s]/gu) || [];
  const a = tokens(before), b = tokens(after);
  let start = 0, end = a.length, stop = b.length;
  while (start < end && a[start] === b[start]) start++;
  while (end > start && stop > start && a[end - 1] === b[stop - 1]) { end--; stop--; }
  const parts = [];
  function push(kind, text) {
    if (!text) return;
    if (parts.at(-1)?.kind === kind) parts.at(-1).text += text;
    else parts.push({ kind, text });
  }
  push("span", a.slice(0, start).join(""));
  const width = stop - start + 1, height = end - start + 1;
  if (width * height > 1000000) {
    push("del", a.slice(start, end).join(""));
    push("ins", b.slice(start, stop).join(""));
  } else {
    const table = new Uint32Array(width * height);
    for (let i = height - 2; i >= 0; i--) {
      for (let j = width - 2; j >= 0; j--) {
        const k = i * width + j;
        table[k] = a[i + start] === b[j + start] ? 1 + table[k + width + 1] : Math.max(table[k + 1], table[k + width]);
      }
    }
    let i = start, j = start;
    while (i < end || j < stop) {
      const k = (i - start) * width + j - start;
      if (i < end && j < stop && a[i] === b[j]) { push("span", a[i++]); j++; }
      else if (j === stop || (i < end && table[k + width] >= table[k + 1])) push("del", a[i++]);
      else push("ins", b[j++]);
    }
  }
  push("span", a.slice(end).join(""));
  return parts;
}

function changes(target, before, after) {
  if (before === after) return target.append(node("p", "No text changes."));
  const diff = node("div", null, "history-diff");
  for (const { kind, text } of wordDiff(before, after)) diff.append(node(kind, text));
  target.append(diff);
}

function documentChanges(target, before, after, first = "Previous image", second = "Current image") {
  // Compare the writing as it appears on the page. Pictures have their own
  // visual comparison, with no attachment paths mixed into the words.
  function read(data) {
    const page = safeFragment(data.html);
    const images = [...page.querySelectorAll("img")];
    for (const image of images) image.remove();
    for (const el of page.querySelectorAll("p, h1, h2, h3, li, pre, blockquote, tr, br")) el.after("\n");
    for (const cell of page.querySelectorAll("td, th")) cell.after("\t");
    return { text: page.textContent.trim(), images };
  }
  const left = read(before), right = read(after);
  if (left.text === right.text && !left.images.length && !right.images.length) {
    // Surface changed links and formatting when the visible words match.
    changes(target, before.markdown, after.markdown);
  } else {
    changes(target, left.text, right.text);
  }
  for (let i = 0; i < Math.max(left.images.length, right.images.length); i++) {
    const old = left.images[i], next = right.images[i];
    if (old?.isEqualNode(next || null)) continue;
    const pictures = node("div", null, "history-pictures");
    for (const image of [old, next]) {
      if (!image) continue;
      const frame = node("figure");
      const label = image === old ? first : second;
      frame.append(node("figcaption", label + (image.alt ? " · " + image.alt : "")), image);
      pictures.append(frame);
    }
    target.append(pictures);
  }
}

function boardView(target, markdown) {
  const board = parseBoard(markdown.replace(/data:image\/[^\s)]*/gi, "[image]"));
  if (board.description) target.append(node("p", board.description));
  for (const column of board.columns) {
    target.append(node("h4", column.title));
    if (column.description) target.append(node("p", column.description));
    const cards = node("ol");
    for (const card of column.cards) {
      const item = node("li", card.title);
      if (card.description) item.append(node("p", card.description));
      cards.append(item);
    }
    target.append(cards);
  }
  if (!board.columns.length) target.append(node("p", "No columns"));
}

export function boardLines(markdown) {
  const board = parseBoard(markdown.replace(/data:image\/[^\s)]*/gi, "[image]"));
  const lines = [board.description];
  for (const [i, column] of board.columns.entries()) {
    lines.push("Column " + (i + 1) + " · " + column.title, column.description);
    for (const [j, card] of column.cards.entries()) {
      lines.push(column.title + " / Card " + (j + 1) + " · " + card.title, card.description);
    }
  }
  return lines.filter(Boolean);
}

function boardChanges(target, before, after) {
  const left = boardLines(before.markdown), right = boardLines(after.markdown);
  const removed = left.filter(line => !right.includes(line));
  const added = right.filter(line => !left.includes(line));
  if (!removed.length && !added.length) {
    changes(target, left.join("\n"), right.join("\n"));
    return;
  }
  for (const line of removed) target.append(node("del", line, "history-change"));
  for (const line of added) target.append(node("ins", line, "history-change"));
}

// Match by stable node ID so adding a branch doesn't shift the whole script.
// Keep the rules and layout separate from the lines a writer is reviewing.
export function dialogueSections({ data, ...file }) {
  const { nodes, entity, start, ...settings } = data;
  const sections = new Map();
  const fields = (record, prefix = "") => Object.entries(record)
    .map(([name, value]) => prefix + name + " · " + JSON.stringify(value));
  sections.set(null, {
    text: (entity || "Unnamed speaker") + " · Start at " + start,
    details: [...fields(file, "File · "), ...fields(settings)].join("\n"),
  });
  for (const { id, speaker, text, variants = [], choices, ...other } of nodes) {
    const lines = [speaker ? speaker + " · " + text : text];
    const details = fields(other);
    function add(label, text, extra) {
      lines.push(label + " · " + text);
      details.push(...fields(extra, label + " · "));
    }
    variants.forEach(({ text, ...extra }, i) => add("Variant " + (i + 1), text, extra));
    choices.forEach(({ text, next, ...extra }, i) => add("Reply " + (i + 1), text + " → " + (next ?? "End"), extra));
    sections.set(id, { text: lines.join("\n"), details: details.join("\n") });
  }
  return sections;
}

// Keep unchanged replies and game rules out of the way. When rows were
// inserted or removed, retain the whole node for alignment and context.
function dialogueChanges(target, before = "", after = "") {
  const a = before.split("\n"), b = after.split("\n");
  if (a.length !== b.length) return changes(target, before, after);
  const changed = (_, i) => a[i] !== b[i];
  changes(target, a.filter(changed).join("\n"), b.filter(changed).join("\n"));
}

function extensionView(target, before, after) {
  if (before.extension !== "dialogue" || (after && after.extension !== "dialogue")) {
    const source = item => JSON.stringify(item.body ?? item.markdown ?? item.scene, null, 2);
    if (after) changes(target, source(before), source(after));
    else target.append(node("p", before.text || source(before)));
    return;
  }
  const left = dialogueSections(before.body);
  const right = after ? dialogueSections(after.body) : new Map();
  let shown = 0;
  for (const id of new Set([...left.keys(), ...right.keys()])) {
    const a = left.get(id), b = right.get(id);
    if (after && a?.text === b?.text && a?.details === b?.details) continue;
    shown++;
    const group = node("div", null, "history-dialogue");
    const label = id ?? "Conversation";
    group.append(node("h4", label + (!after ? "" : !a ? " · Added" : !b ? " · Removed" : "")));
    if (after) {
      if (a?.text !== b?.text) dialogueChanges(group, a?.text, b?.text);
      if (a?.details !== b?.details && (a?.details || b?.details)) {
        const details = node("div", null, "history-rules");
        dialogueChanges(details, a?.details, b?.details);
        group.append(details);
      }
    } else {
      group.append(node("p", a.text, "history-diff"));
      if (a.details) {
        const details = node("details", null, "history-rules");
        details.append(node("summary", "Details"), node("p", a.details));
        group.append(details);
      }
    }
    target.append(group);
  }
  if (!shown) target.append(node("p", "No dialogue changes."));
}

export async function showTransferComparison(target, local, incoming) {
  if (local.kind === "extension" || incoming.kind === "extension") {
    extensionView(target, local, incoming);
  } else if (local.kind === "drawing" && incoming.kind === "drawing") {
    await drawings(target, [local, incoming], "Local", "Incoming");
  } else if (local.kind === "board" && incoming.kind === "board") {
    boardChanges(target, local, incoming);
  } else {
    documentChanges(target, local, incoming, "Local image", "Incoming image");
  }
  if (local.width !== incoming.width) {
    target.append(node("p", "Paper width changes from " + (local.width || "default") + " to " + (incoming.width || "default") + "."));
  }
}

async function drawings(target, versions, label, second = "Current") {
  const { elementWorldBounds, renderElement } = await import("./draw-geometry.js");
  let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
  for (const { scene } of versions) {
    for (const element of scene.elements) {
      const box = elementWorldBounds(element);
      left = Math.min(left, box.left);
      top = Math.min(top, box.top);
      right = Math.max(right, box.right);
      bottom = Math.max(bottom, box.bottom);
    }
  }
  const view = isFinite(left) ? [left - 32, top - 32, right - left + 64, bottom - top + 64] : [0, 0, 1000, 1000];
  const grid = node("div", null, "history-scenes");
  target.append(grid);
  for (const [i, { scene }] of versions.entries()) {
    const figure = node("figure");
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", "drawing-background-preview");
    svg.setAttribute("viewBox", view.join(" "));
    svg.dataset.background = scene.background || "dots";
    if (scene.background_color) svg.style.setProperty("--drawing-background-color", scene.background_color);
    if (scene.pattern_color) svg.style.setProperty("--drawing-pattern-color", scene.pattern_color);
    const ink = document.createElementNS(svg.namespaceURI, "g");
    ink.setAttribute("class", "drawing-ink");
    for (const element of scene.elements) {
      // Clip paths share the page's ID space with the live drawing.
      ink.append(renderElement({ ...element, id: "history-" + i + "-" + element.id }));
    }
    svg.append(ink);
    figure.append(node("figcaption", (i ? second : label) + " · " + scene.elements.length + (scene.elements.length === 1 ? " object" : " objects")), svg);
    grid.append(figure);
  }
}
