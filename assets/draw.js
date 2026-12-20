import { watchTransfers } from "./transfer-events.js";
import { createDrawingTools } from "./draw-tools.js";
import { createDrawingStyle } from "./draw-style.js";
import { createDrawingImageActions } from "./draw-image.js";
import { DRAWING_CLIPBOARD_TYPE, decodeDrawingClipboard, drawingClipboardRoundTrips, drawingClipboardText, encodeDrawingClipboard } from "./draw-clipboard.js";
import { prepareClipboardImage, prepareDrawingImage } from "./doc/image.js";

const DEFAULT_TITLE = "Untitled drawing";
const DEFAULT_BACKGROUND = { pattern: "dots", color: null, patternColor: null };
const SCENE_VERSION = 19;
const HISTORY_LIMIT = 100;
const library = document.getElementById("drawingLibraryLink");
const titleInput = document.getElementById("drawingTitle");
const canvas = document.getElementById("drawingCanvas");
const ink = document.getElementById("drawingInk");
const undo = document.getElementById("drawingUndo");
const redo = document.getElementById("drawingRedo");
const status = document.getElementById("drawingStatus");
const errorNotice = document.getElementById("drawingError");
const errorMessage = document.getElementById("drawingErrorMessage");
const toolbar = document.getElementById("drawingToolbar");
const toolButtons = [...toolbar.querySelectorAll("[data-draw-tool]")];
const addImageButton = document.getElementById("drawingAddImage");
const imageInput = document.getElementById("drawingImageInput");
const imageError = document.getElementById("drawingImageError");
const moreButton = document.getElementById("drawingMore");
const moreMenu = document.getElementById("drawingMoreMenu");
const actionButtons = [...moreMenu.querySelectorAll("[data-draw-action]")];
const contextMenu = document.getElementById("drawingContextMenu");
const contextButtons = [...contextMenu.querySelectorAll("[data-draw-context]")];
const backgroundDialog = document.getElementById("drawingBackgroundDialog");
const backgroundForm = backgroundDialog.querySelector("form");
const backgroundOptions = backgroundForm.elements.namedItem("background");
const backgroundColor = backgroundForm.elements.namedItem("color");
const patternColor = backgroundForm.elements.namedItem("patternColor");
const toolbarButtons = [...toolbar.querySelectorAll("[data-draw-tool], #drawingAddImage, #drawingMore")];
const id = location.pathname.split("/").at(-1);
const endpoint = "/api/documents/" + encodeURIComponent(id) + "/drawing";
const params = new URLSearchParams(location.search);
const space = params.get("space");
const query = params.get("q");
const libraryParams = new URLSearchParams();
if (space) libraryParams.set("space", space);
if (query) {
  libraryParams.set("q", query);
  libraryParams.set("from", id);
}
if (libraryParams.size) library.search = libraryParams.toString();

let isDraft = location.pathname.startsWith("/draw/new/");
let loaded = false;
let title = DEFAULT_TITLE;
let elements = [];
let background = DEFAULT_BACKGROUND;
let backgroundDraft;
const undoHistory = [];
const redoHistory = [];
let savedTitle = DEFAULT_TITLE;
let savedElements = [];
let savedBackground = DEFAULT_BACKGROUND;
let savePromise = null;
let imageImport = null;
let fileRevision;
let fileConflict = false;
let pastedPayload = null;
let pasteCount = 0;
// The last drawing payload this page wrote to the clipboard. The system
// clipboard is the real source for a paste, but reading it needs permission
// and a secure origin, so the menu can fall back to what the page just copied.
let lastClipboardPayload = null;
let contextOpener = null;
let saveTimer;

const tools = createDrawingTools({
  canvas, ink,
  getElements: () => elements,
  commit: commitEdit,
  isReady: () => loaded,
  styleFor: type => shapeStyle.styleFor(type),
  onContextChange: updateControls,
  onToolChange: showActiveTool,
  onDraftChange: () => {
    syncUnloadGuard();
    updateSaveStatus();
  },
});
const shapeStyle = createDrawingStyle({
  ink, getTool: tools.getTool, getElements: () => elements, selectedElements: tools.selectedElements, commit: commitEdit,
  updatePreview: tools.paintLinePreview,
  getEditingText: tools.getEditingText,
  setEditingTextStyle: tools.setEditingTextStyle,
  onImageAction: createDrawingImageActions({
    duplicate: tools.duplicateSelection,
    remove: tools.removeSelection,
    replace: image => commitEdit(elements.map(element => element.id === image.id ? image : element)),
  }),
});

titleInput.addEventListener("input", () => {
  title = titleInput.value.trim().replace(/\s+/g, " ") || DEFAULT_TITLE;
  updatePageTitle();
  queueSave();
});
titleInput.addEventListener("blur", () => { titleInput.value = title; });
titleInput.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.isComposing) titleInput.blur();
});

undo.addEventListener("click", () => changeHistory(false));
redo.addEventListener("click", () => changeHistory(true));
for (const button of toolButtons) {
  button.addEventListener("click", () => activateTool(button.dataset.drawTool));
}

addImageButton.addEventListener("click", () => {
  imageError.hidden = true;
  imageInput.click();
});
imageInput.addEventListener("change", () => {
  const file = imageInput.files[0];
  imageInput.value = "";
  importImage(file);
});

canvas.addEventListener("dragover", event => {
  const transfer = event.dataTransfer;
  if (!transfer?.types.includes("Files")) return;
  event.preventDefault();
  transfer.dropEffect = loaded && !imageImport ? "copy" : "none";
});
canvas.addEventListener("drop", event => {
  const transfer = event.dataTransfer;
  if (!transfer?.types.includes("Files")) return;
  event.preventDefault();
  if (!loaded || imageImport) return;
  if (transfer.files.length > 1) {
    showImageError("Drop one image at a time.");
    return;
  }
  importImage(transfer.files[0], tools.imagePlacement(event));
});

document.addEventListener("copy", event => {
  if (!acceptsDrawingCommand(event) || !event.clipboardData) return;
  if (!writeDrawingSelection(event.clipboardData)) return;
  event.preventDefault();
});

document.addEventListener("cut", event => {
  if (!acceptsDrawingCommand(event) || !event.clipboardData) return;
  // A cut deletes the objects, so it only goes ahead when the payload a paste
  // reads back rebuilds every one of them. Locked objects are left out: they
  // stay in the scene and in the selection, never on the clipboard.
  const elements = tools.selectedElements().filter(element => !element.locked);
  if (!writeDrawingSelection(event.clipboardData, true, elements)) return;
  event.preventDefault();
  tools.removeSelection();
});

function writeDrawingSelection(clipboard, requireRoundTrip = false, selected = tools.selectedElements()) {
  // A DOM text selection, such as in the title field, keeps the browser's copy.
  if (document.getSelection()?.isCollapsed === false) return false;
  if (!selected.length) return false;
  const payload = encodeDrawingClipboard(selected);
  if (!payload) return false;
  // Check before touching the clipboard or the scene, so a refused cut leaves
  // both alone. A copy still writes the plain-text and picture flavors when the
  // private one would not read back.
  if (requireRoundTrip && !drawingClipboardRoundTrips(payload, selected.length)) {
    return false;
  }
  clipboard.setData(DRAWING_CLIPBOARD_TYPE, payload);
  const text = drawingClipboardText(selected);
  if (text) clipboard.setData("text/plain", text);
  // A copied picture also has to leave Draw as a picture: the rich editor
  // understands an embedded <img>. The private type above keeps the drawing
  // object's crop and turn for a paste back into a drawing.
  if (selected.length === 1 && selected[0].type === "image") {
    const image = document.createElement("img");
    image.src = selected[0].src;
    image.alt = selected[0].alt;
    clipboard.setData("text/html", image.outerHTML);
  }
  // A new copy starts a new paste run, and the menu can paste it back even when
  // the browser will not let the page read the system clipboard.
  lastClipboardPayload = payload;
  pastedPayload = null;
  pasteCount = 0;
  return true;
}

document.addEventListener("paste", event => {
  if (!acceptsDrawingCommand(event) || !event.clipboardData || imageImport) return;
  if (pasteDrawingPayload(event.clipboardData.getData(DRAWING_CLIPBOARD_TYPE))) {
    event.preventDefault();
    return;
  }
  const image = prepareClipboardImage(event.clipboardData);
  if (!image) return;
  event.preventDefault();
  importPreparedImage(image);
});

function pasteDrawingPayload(payload) {
  const elements = decodeDrawingClipboard(payload);
  if (!elements) return false;
  // Pasting the same selection again steps down and right instead of putting
  // every copy on the same spot.
  if (payload === pastedPayload) pasteCount += 1;
  else {
    pastedPayload = payload;
    pasteCount = 1;
  }
  lastClipboardPayload = payload;
  activateTool("select");
  imageError.hidden = true;
  tools.pasteElements(elements, 16 * pasteCount);
  return true;
}

function importImage(file, placement) {
  if (!file || !loaded || imageImport) return;
  importPreparedImage(prepareDrawingImage(file), placement);
}

async function importPreparedImage(preparation, placement) {
  imageError.hidden = true;
  imageImport = preparation.then(image => {
    activateTool("select");
    tools.addImage(image, placement);
  }).catch(error => {
    showImageError(error.message);
  });
  syncUnloadGuard();
  updateControls();
  updateSaveStatus();
  await imageImport;
  imageImport = null;
  syncUnloadGuard();
  updateControls();
  updateSaveStatus();
}

function showImageError(message) {
  imageError.textContent = message;
  imageError.hidden = false;
}

function showActiveTool(name) {
  shapeStyle.update();
  for (const button of toolButtons) {
    button.setAttribute("aria-pressed", String(button.dataset.drawTool === name));
  }
}

function activateTool(name) {
  if (!loaded) return;
  tools.setTool(name);
  closeMenu();
  closeContextMenu();
}

function runAction(action) {
  if (action === "select-all") {
    activateTool("select");
    tools.selectAll();
  } else if (action === "duplicate") {
    tools.duplicateSelection();
  } else if (action === "delete") {
    tools.removeSelection();
  } else if (action === "history") {
    tools.finishText();
    tools.finishLine();
    import("./history.js").then(({ openHistory }) => openHistory(moreButton, async () => {
      await imageImport;
      while (savePromise || hasChanges()) {
        if (!await saveDrawing()) return null;
      }
      return isDraft ? null : { id, revision: fileRevision };
    }));
  } else if (action === "background") {
    backgroundDraft = { ...background };
    backgroundOptions.value = background.pattern;
    updateBackgroundColorFields();
    backgroundDialog.showModal();
    backgroundDialog.querySelector("input:checked").focus();
  }
}

function closeMenu() {
  moreMenu.hidden = true;
  moreButton.setAttribute("aria-expanded", "false");
}

function openMenu() {
  closeContextMenu();
  moreMenu.hidden = false;
  moreButton.setAttribute("aria-expanded", "true");
  actionButtons.find(button => !button.disabled)?.focus();
}

moreButton.addEventListener("click", () => {
  if (moreMenu.hidden) openMenu();
  else closeMenu();
});
for (const button of actionButtons) {
  button.addEventListener("click", () => {
    closeMenu();
    moreButton.focus({ preventScroll: true });
    runAction(button.dataset.drawAction);
  });
}
document.getElementById("drawingBackgroundCancel").addEventListener("click", () => backgroundDialog.close());
document.getElementById("drawingBackgroundResetColors").addEventListener("click", () => {
  backgroundDraft.color = null;
  backgroundDraft.patternColor = null;
  updateBackgroundColorFields();
});
for (const input of [backgroundColor, patternColor]) {
  input.addEventListener("input", () => {
    backgroundDraft[input.name] = input.value;
    renderBackgroundColors(backgroundDialog, backgroundDraft);
  });
}
backgroundForm.addEventListener("submit", () => {
  const next = { ...backgroundDraft, pattern: backgroundOptions.value };
  if (sameBackground(next, background)) return;
  recordEdit({ background: true, before: background, after: next });
  applyBackground(next);
});
document.addEventListener("pointerdown", event => {
  if (!moreMenu.contains(event.target) && !moreButton.contains(event.target)) closeMenu();
  if (!contextMenu.contains(event.target)) closeContextMenu();
});
toolbar.addEventListener("focusout", event => {
  if (!toolbar.contains(event.relatedTarget)) closeMenu();
});
toolbar.addEventListener("focusin", event => {
  if (toolbarButtons.includes(event.target)) setToolbarTabStop(event.target);
});
function setToolbarTabStop(target) {
  for (const button of toolbarButtons) button.tabIndex = button === target ? 0 : -1;
}

toolbar.addEventListener("keydown", event => {
  const inMenu = !moreMenu.hidden;
  if (event.key === "Escape" && inMenu) {
    event.preventDefault();
    closeMenu();
    moreButton.focus();
    return;
  }
  if (event.key === "ArrowDown" && event.target === moreButton && !inMenu) {
    event.preventDefault();
    openMenu();
    return;
  }
  const buttons = (inMenu ? actionButtons : toolbarButtons).filter(button => !button.disabled);
  const index = buttons.indexOf(event.target);
  if (index < 0) return;
  const direction = inMenu ? ["ArrowUp", "ArrowDown"] : ["ArrowLeft", "ArrowRight"];
  let next;
  if (event.key === direction[0]) next = (index + buttons.length - 1) % buttons.length;
  else if (event.key === direction[1]) next = (index + 1) % buttons.length;
  else if (event.key === "Home") next = 0;
  else if (event.key === "End") next = buttons.length - 1;
  else return;
  event.preventDefault();
  buttons[next].focus();
});

// The canvas context menu: the everyday object actions in one place, plus the
// two that only Draw has (mirroring and locking). A right click selects the
// object under the pointer first, the way the editor's picture menu does.
function canReadClipboard() {
  return Boolean(navigator.clipboard?.read);
}

function updateContextMenu() {
  const selected = tools.selectedElements();
  const unlocked = selected.filter(element => !element.locked);
  const allLocked = selected.length > 0 && unlocked.length === 0;
  for (const button of contextButtons) {
    const action = button.dataset.drawContext;
    if (action === "lock") {
      button.textContent = allLocked ? "Unlock" : "Lock";
      button.disabled = !selected.length;
    } else if (action === "paste") {
      button.disabled = !lastClipboardPayload && !canReadClipboard();
    } else if (action === "copy") {
      button.disabled = !selected.length;
    } else {
      // Cut, duplicate, flip, and delete change the objects or the scene, and
      // never touch a locked object.
      button.disabled = !unlocked.length;
    }
  }
}

function openContextMenu(x, y) {
  closeMenu();
  contextOpener = document.activeElement;
  contextMenu.hidden = false;
  updateContextMenu();
  const margin = 8;
  const { width, height } = contextMenu.getBoundingClientRect();
  const below = y + height + margin <= innerHeight || y - height - margin < margin;
  const left = Math.max(margin, Math.min(x, innerWidth - width - margin));
  const top = below
    ? Math.min(y, innerHeight - height - margin)
    : Math.max(margin, y - height - 4);
  contextMenu.dataset.side = below ? "below" : "above";
  contextMenu.style.left = Math.round(left) + "px";
  contextMenu.style.top = Math.round(Math.max(margin, top)) + "px";
  const first = contextButtons.find(button => !button.disabled);
  // With nothing available the menu itself takes focus, so Escape can close it.
  (first ?? contextMenu).focus({ preventScroll: true });
}

function closeContextMenu(restoreFocus = false) {
  if (contextMenu.hidden) return;
  contextMenu.hidden = true;
  const opener = contextOpener;
  contextOpener = null;
  if (restoreFocus && opener?.isConnected) opener.focus({ preventScroll: true });
}

function performClipboardCommand(command) {
  // The page's own copy and cut handlers run against this synthetic event, so
  // the payload is built in one place. The system clipboard is written beside
  // it because a synthetic event cannot reach the operating system.
  const clipboardData = new DataTransfer();
  const event = new ClipboardEvent(command, { clipboardData, bubbles: true, cancelable: true });
  document.dispatchEvent(event);
  if (!event.defaultPrevented) return false;
  writeSystemClipboard(clipboardData);
  return true;
}

async function writeSystemClipboard(clipboardData) {
  if (!navigator.clipboard?.write || typeof ClipboardItem === "undefined") return;
  const items = {};
  for (const type of clipboardData.types) items[type] = new Blob([clipboardData.getData(type)], { type });
  try {
    await navigator.clipboard.write([new ClipboardItem(items)]);
  } catch {
    // Some browsers refuse a private clipboard type. The standard flavours are
    // still worth writing, so the copy at least leaves Draw.
    const standard = {};
    for (const [type, blob] of Object.entries(items)) {
      if (type !== DRAWING_CLIPBOARD_TYPE) standard[type] = blob;
    }
    if (!Object.keys(standard).length) return;
    try {
      await navigator.clipboard.write([new ClipboardItem(standard)]);
    } catch {
      // The menu's paste still has the payload this page keeps in memory.
    }
  }
}

async function pasteFromMenu() {
  let payload = null;
  try {
    if (canReadClipboard()) {
      for (const item of await navigator.clipboard.read()) {
        if (!item.types.includes(DRAWING_CLIPBOARD_TYPE)) continue;
        payload = await (await item.getType(DRAWING_CLIPBOARD_TYPE)).text();
        break;
      }
    }
  } catch {
    // Reading the clipboard can need a permission the page does not have.
  }
  if (payload && pasteDrawingPayload(payload)) return true;
  return lastClipboardPayload ? pasteDrawingPayload(lastClipboardPayload) : false;
}

function runContextAction(action) {
  if (action === "copy" || action === "cut") {
    performClipboardCommand(action);
  } else if (action === "paste") {
    pasteFromMenu();
  } else if (action === "duplicate") {
    tools.duplicateSelection();
  } else if (action === "flip-horizontal") {
    tools.flipSelection("horizontal");
  } else if (action === "flip-vertical") {
    tools.flipSelection("vertical");
  } else if (action === "lock") {
    tools.setLocked(tools.selectedElements().some(element => !element.locked));
  } else if (action === "delete") {
    tools.removeSelection();
  }
}

canvas.addEventListener("contextmenu", event => {
  event.preventDefault();
  if (!loaded) return;
  activateTool("select");
  tools.selectAt(event);
  openContextMenu(event.clientX, event.clientY);
});

for (const button of contextButtons) {
  button.addEventListener("click", () => {
    const action = button.dataset.drawContext;
    closeContextMenu();
    runContextAction(action);
  });
}

contextMenu.addEventListener("keydown", event => {
  if (event.key === "Escape") {
    event.preventDefault();
    closeContextMenu(true);
    return;
  }
  const buttons = contextButtons.filter(button => !button.disabled);
  const index = buttons.indexOf(event.target);
  if (index < 0) return;
  let next;
  if (event.key === "ArrowUp") next = (index + buttons.length - 1) % buttons.length;
  else if (event.key === "ArrowDown") next = (index + 1) % buttons.length;
  else if (event.key === "Home") next = 0;
  else if (event.key === "End") next = buttons.length - 1;
  else return;
  event.preventDefault();
  buttons[next].focus();
});

contextMenu.addEventListener("focusout", event => {
  if (!contextMenu.contains(event.relatedTarget)) closeContextMenu();
});
canvas.addEventListener("wheel", () => closeContextMenu(), { passive: true });
window.addEventListener("resize", () => closeContextMenu());

function acceptsDrawingCommand(event) {
  return loaded && !event.defaultPrevented
    && !event.target.closest?.("input, textarea, select, [contenteditable=true]") && !document.querySelector("dialog[open]");
}

document.addEventListener("keydown", (event) => {
  if (!acceptsDrawingCommand(event) || event.isComposing || event.altKey || !moreMenu.hidden || !contextMenu.hidden) return;
  const key = event.key.toLowerCase();
  if (event.ctrlKey || event.metaKey) {
    if (key === "z" || (key === "y" && !event.shiftKey)) {
      event.preventDefault();
      changeHistory(key === "y" || event.shiftKey);
    } else if (!event.shiftKey && (key === "a" || (key === "d" && tools.hasSelection()))) {
      event.preventDefault();
      runAction(key === "a" ? "select-all" : "duplicate");
    }
    return;
  }
  if (event.shiftKey) return;
  if (key === "enter" && !event.target.closest?.("button, a") && tools.finishLine()) {
    event.preventDefault();
    // A finished line is a finished tool use, like a released shape drag.
    activateTool("select");
    return;
  }
  const button = toolbarButtons.find(button => button.getAttribute("aria-keyshortcuts")?.toLowerCase() === key);
  if (button) {
    event.preventDefault();
    if (button !== addImageButton || !event.repeat) button.click();
  } else if (key === "escape") {
    event.preventDefault();
    tools.cancel();
    activateTool("select");
    tools.clearSelection();
  } else if ((key === "delete" || key === "backspace") && tools.hasSelection()) {
    event.preventDefault();
    tools.removeSelection();
  }
});

document.getElementById("drawingRetry").addEventListener("click", () => {
  if (loaded) saveDrawing();
  else loadDrawing();
});

document.getElementById("drawingDownloadEdits").addEventListener("click", async () => {
  tools.finishText();
  tools.finishLine();
  await imageImport;
  // The live file contains just the scene. Its title belongs in the filename.
  const { title: name, ...scene } = drawingSnapshot();
  const url = URL.createObjectURL(new Blob([JSON.stringify(scene)], { type: "application/json" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name.replace(/[\\/:*?"<>|]/g, "_") + " unsaved.drawing.json";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
});

library.addEventListener("click", async (event) => {
  if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
  tools.finishText();
  tools.finishLine();
  if (!imageImport && !savePromise && !hasChanges()) return;
  event.preventDefault();
  await imageImport;
  while (savePromise || hasChanges()) {
    if (!await saveDrawing()) return;
  }
  location.assign(library.href);
});

loadDrawing();

function commitEdit(next) {
  // Unchanged elements keep their identity. A pencil stroke typically adds
  // just one reference to history, regardless of the number of earlier strokes.
  let start = 0;
  while (start < elements.length && start < next.length && elements[start] === next[start]) start++;
  if (start === elements.length && start === next.length) return false;
  let end = elements.length;
  let nextEnd = next.length;
  while (end > start && nextEnd > start && elements[end - 1] === next[nextEnd - 1]) {
    end--;
    nextEnd--;
  }
  const before = elements.slice(start, end);
  const after = next.slice(start, nextEnd);
  recordEdit({ start, before, after });
  applyScene(next);
  return true;
}

function recordEdit(edit) {
  undoHistory.push(edit);
  if (undoHistory.length > HISTORY_LIMIT) undoHistory.shift();
  redoHistory.length = 0;
}

function changeHistory(forward) {
  if (tools.cancel()) return;
  const edit = (forward ? redoHistory : undoHistory).pop();
  if (!edit) return;
  (forward ? undoHistory : redoHistory).push(edit);
  if (edit.background) {
    applyBackground(forward ? edit.after : edit.before);
    return;
  }
  const remove = forward ? edit.before : edit.after;
  const insert = forward ? edit.after : edit.before;
  applyScene(elements.slice(0, edit.start).concat(insert, elements.slice(edit.start + remove.length)), true);
}

function applyBackground(next) {
  background = next;
  renderBackground();
  updateControls();
  queueSave();
}

function renderBackground() {
  canvas.dataset.background = background.pattern;
  renderBackgroundColors(canvas.parentElement, background);
}

function renderBackgroundColors(target, { color, patternColor }) {
  target.style.setProperty("--drawing-background-color", color ?? "");
  target.style.setProperty("--drawing-pattern-color", patternColor ?? "");
}

function updateBackgroundColorFields() {
  const theme = getComputedStyle(document.documentElement);
  backgroundColor.value = backgroundDraft.color ?? theme.getPropertyValue("--paper").trim();
  patternColor.value = backgroundDraft.patternColor ?? theme.getPropertyValue("--line-strong").trim();
  renderBackgroundColors(backgroundDialog, backgroundDraft);
}

function sameBackground(first, second) {
  return first.pattern === second.pattern && first.color === second.color && first.patternColor === second.patternColor;
}

function applyScene(next, fitViewport = false) {
  elements = next;
  if (fitViewport) tools.fitViewport(true);
  tools.render();
  updateControls();
  queueSave();
}

function updateControls() {
  shapeStyle.update();
  undo.disabled = !undoHistory.length;
  redo.disabled = !redoHistory.length;
  moreButton.disabled = !loaded;
  addImageButton.disabled = !loaded || Boolean(imageImport);
  if ((moreButton.disabled && moreButton.tabIndex === 0) ||
      (addImageButton.disabled && addImageButton.tabIndex === 0)) {
    setToolbarTabStop(toolButtons.find(button => button.getAttribute("aria-pressed") === "true"));
  }
  for (const button of toolButtons) button.disabled = !loaded;
  const unlocked = tools.selectedElements().filter(element => !element.locked);
  for (const button of actionButtons) {
    const action = button.dataset.drawAction;
    button.disabled = !loaded || (action === "select-all"
      ? !elements.length
      : action !== "history" && action !== "background" && !unlocked.length);
  }
}

async function loadDrawing() {
  showError("");
  updateControls();
  try {
    if (!isDraft) {
      const drawing = await requestDrawing(endpoint + "?scene=true&version=" + SCENE_VERSION);
      title = savedTitle = drawing.title;
      elements = drawing.elements;
      savedElements = elements;
      background = savedBackground = {
        pattern: drawing.background ?? DEFAULT_BACKGROUND.pattern,
        color: drawing.background_color?.toLowerCase() ?? null,
        patternColor: drawing.pattern_color?.toLowerCase() ?? null,
      };
      // Pencil-only drawings have always allowed undoing strokes after reopening.
      // In a mixed scene, stacking order cannot reconstruct its edit history.
      if (elements.every(element => element.type === "pencil")) {
        const first = Math.max(0, elements.length - HISTORY_LIMIT);
        for (let i = first; i < elements.length; i++) {
          undoHistory.push({ start: i, before: [], after: [elements[i]] });
        }
      }
      status.textContent = "Saved";
    }
    renderBackground();
    titleInput.disabled = false;
    titleInput.value = title;
    updatePageTitle();
    loaded = true;
    tools.fitViewport();
    tools.render();
    updateControls();
    setToolbarTabStop(toolButtons.find(button => button.getAttribute("aria-pressed") === "true"));
  } catch (error) {
    showError(error.message);
  } finally {
    document.getElementById("drawingMain").removeAttribute("aria-busy");
  }
}

function updatePageTitle() {
  document.title = title + " - Grapho";
}

function hasChanges() {
  if (title !== savedTitle || !sameBackground(background, savedBackground) || elements.length !== savedElements.length) return true;
  return elements !== savedElements && elements.some((element, index) => element !== savedElements[index]);
}

function protectChanges(event) {
  event.preventDefault();
  event.returnValue = true;
}

function syncUnloadGuard() {
  if (hasChanges() || savePromise || imageImport || tools.hasPendingText() || tools.hasPendingLine()) {
    window.addEventListener("beforeunload", protectChanges);
  } else {
    window.removeEventListener("beforeunload", protectChanges);
  }
}

function updateSaveStatus() {
  if (!errorNotice.hidden) status.textContent = "Unsaved";
  else if (imageImport) status.textContent = "Adding image.";
  else if (tools.hasPendingText()) status.textContent = "Editing text";
  else if (tools.hasPendingLine()) status.textContent = "Drawing line";
  else if (savePromise || hasChanges()) status.textContent = "Saving…";
  else status.textContent = isDraft ? "" : "Saved";
}

function queueSave() {
  window.clearTimeout(saveTimer);
  syncUnloadGuard();
  if (savePromise || fileConflict) return;
  if (hasChanges()) {
    saveTimer = window.setTimeout(saveDrawing, 350);
  } else {
    showError("");
  }
  updateSaveStatus();
}

function drawingSnapshot() {
  return {
    title,
    version: SCENE_VERSION,
    elements,
    background: background.pattern,
    background_color: background.color ?? undefined,
    pattern_color: background.patternColor ?? undefined,
  };
}

function saveDrawing() {
  window.clearTimeout(saveTimer);
  if (savePromise) return savePromise;
  if (!hasChanges()) return Promise.resolve(true);
  if (fileConflict) return Promise.resolve(false);
  status.textContent = "Saving…";
  savePromise = persistDrawing(drawingSnapshot(), background);
  syncUnloadGuard();
  return savePromise;
}

async function persistDrawing(drawing, savedBackgroundSnapshot) {
  const target = new URL(endpoint, location.origin);
  if (isDraft) {
    target.searchParams.set("draft", "true");
    if (space && space !== "general") target.searchParams.set("space", space);
  }

  let saved = false;
  try {
    savedTitle = await requestDrawing(target, drawing);
    savedElements = drawing.elements;
    savedBackground = savedBackgroundSnapshot;
    if (fileConflict) return false;
    if (title === drawing.title) {
      title = savedTitle;
      if (document.activeElement !== titleInput) titleInput.value = title;
      updatePageTitle();
    }
    if (isDraft) {
      history.replaceState(null, "", "/doc/" + id + location.search + location.hash);
      isDraft = false;
    }
    showError("");
    saved = true;
  } catch (error) {
    status.textContent = "Unsaved";
    if (fileConflict || error.status === 412 || (!isDraft && error.status === 404)) pauseForChange();
    else showError(error.message);
  } finally {
    savePromise = null;
    syncUnloadGuard();
    if (saved) queueSave();
  }
  return saved;
}

async function requestDrawing(target, drawing) {
  let response;
  try {
    response = await fetch(target, drawing && {
      method: "PUT",
      headers: { "Content-Type": "application/json", ...(fileRevision && { "X-Grapho-Revision": fileRevision }) },
      body: JSON.stringify(drawing),
    });
  } catch {
    throw new Error("Couldn't reach Grapho. Check that the server is still running.");
  }
  if (!response.ok) {
    const error = await response.json().catch(() => null);
    if (response.status === 413) throw new Error(error?.error || "This drawing is too large to save.");
    const failure = new Error(error?.error || (drawing ? "Couldn't save this drawing." : "Couldn't open this drawing."));
    failure.status = response.status;
    throw failure;
  }
  observeSync(response);
  const value = await response.json();
  fileRevision = response.headers.get("x-grapho-revision");
  return value;
}

function showError(message) {
  errorMessage.textContent = message;
  errorNotice.hidden = !message;
}

function pauseForChange() {
  fileConflict = true;
  window.clearTimeout(saveTimer);
  document.getElementById("drawingRetry").hidden = true;
  document.getElementById("drawingDownloadEdits").hidden = false;
  const saved = document.getElementById("drawingOpenDisk");
  saved.href = "/doc/" + id;
  saved.hidden = false;
  showError("The saved drawing changed. Autosave is paused. Your edits are still in this tab.");
  updateSaveStatus();
}

const observeSync = watchTransfers({
  documentId: () => id,
  revision: () => fileRevision,
  busy: () => hasChanges() || savePromise || fileConflict || imageImport || tools.hasPendingText() ||
    tools.hasPendingLine() || canvas.matches(":active") || document.querySelector("dialog[open]"),
  conflict: pauseForChange,
});
