import { watchTransfers } from "./transfer-events.js";
import { bindBoardDrag } from "./board-drag.js";
import { changeBoardCard, parseBoard, removeBoardCard, renderBoardMarkdown, setBoardHeading } from "./board-markdown.js";
import { inlineToRuns } from "./doc/markdown.js";
import { serializeRuns } from "./doc/model.js";
import { extensionEnabled, loadExtensions, onExtensionsChange } from "./extensions.js";

const STARTER = [
  "# Untitled board",
  "",
  "## To do",
  "- First card: Click its title to edit or drag the card to another column.",
  "",
  "## In progress",
  "",
  "## Done",
  "",
].join("\n");

const library = document.getElementById("boardLibraryLink");
const title = document.getElementById("boardTitle");
const titleInput = document.getElementById("boardTitleInput");
const actions = document.getElementById("boardActions");
const mode = document.getElementById("boardMode");
const addColumn = document.getElementById("boardAddColumn");
const errorNotice = document.getElementById("boardError");
const errorMessage = document.getElementById("boardErrorMessage");
const retry = document.getElementById("boardRetry");
const downloadEdits = document.getElementById("boardDownloadEdits");
const openDisk = document.getElementById("boardOpenDisk");
const view = document.getElementById("boardView");
const description = document.getElementById("boardDescription");
const toolbar = document.getElementById("boardToolbar");
const searchInput = document.getElementById("boardSearch");
const columns = document.getElementById("boardColumns");
const empty = document.getElementById("boardEmpty");
const editor = document.getElementById("boardEditor");
const enableHint = document.getElementById("boardEnableHint");
const source = document.getElementById("boardSource");
const itemDialog = document.getElementById("boardItemDialog");
const itemHeading = document.getElementById("boardItemHeading");
const itemTitle = document.getElementById("boardItemTitle");
const cardFields = document.getElementById("boardCardFields");
const cardDescription = document.getElementById("boardCardDescription");
const deleteDialog = document.getElementById("boardCardDeleteDialog");
const deleteDescription = document.getElementById("boardCardDeleteDescription");
const deleteCancel = document.getElementById("boardCardDeleteCancel");
const deleteForm = document.getElementById("boardCardDeleteForm");

const id = location.pathname.split("/").at(-1);
const endpoint = "/api/documents/" + encodeURIComponent(id) + "/board";
const params = new URLSearchParams(location.search);
const libraryParams = new URLSearchParams();
const space = params.get("space");
const query = params.get("q");
if (space) libraryParams.set("space", space);
if (query) {
  libraryParams.set("q", query);
  libraryParams.set("from", id);
}
if (libraryParams.size) library.search = libraryParams.toString();

let isDraft = location.pathname.startsWith("/board/new/");
let loaded = false;
let editing = false;
let savePromise = null;
let saveTimer;
let savedSource = "";
let savedTitle = "Untitled board";
let fileRevision;
let fileConflict = false;
let lineEnding = "\n";
let board;
let itemEdit;
let cardDelete;
const cancelCardDrag = bindBoardDrag(columns, moveCard);

mode.addEventListener("click", () => setMode(!editing, true));
retry.addEventListener("click", () => loaded ? saveBoard() : loadBoard());
downloadEdits.addEventListener("click", () => {
  const url = URL.createObjectURL(new Blob([source.value.replaceAll("\n", lineEnding)], {
    type: "text/markdown;charset=utf-8",
  }));
  const link = document.createElement("a");
  link.href = url;
  link.download = "board-unsaved.md";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
});
source.addEventListener("input", queueSave);
searchInput.addEventListener("input", applyFilter);
searchInput.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && searchInput.value) {
    event.preventDefault();
    searchInput.value = "";
    applyFilter();
  }
});
library.addEventListener("click", async (event) => {
  if (event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey
      || (!savePromise && !hasChanges())) return;
  event.preventDefault();
  while (savePromise || hasChanges()) {
    if (!await saveBoard()) return;
  }
  location.assign(library.href);
});
title.addEventListener("click", () => {
  titleInput.value = board.title || savedTitle;
  title.hidden = true;
  titleInput.hidden = false;
  titleInput.focus();
  titleInput.select();
});
titleInput.addEventListener("blur", () => finishTitleEdit(true));
titleInput.addEventListener("keydown", (event) => {
  if (event.isComposing || !["Enter", "Escape"].includes(event.key)) return;
  event.preventDefault();
  finishTitleEdit(event.key === "Enter");
  title.focus();
});
addColumn.addEventListener("click", () => openColumn("Add column", -1, "", addColumn));
itemTitle.addEventListener("input", () => itemTitle.setCustomValidity(""));
document.getElementById("boardItemCancel").addEventListener("click", () => itemDialog.close());
document.getElementById("boardItemForm").addEventListener("submit", acceptItem);
itemDialog.addEventListener("close", () => {
  itemEdit?.returnFocus?.focus();
  itemEdit = null;
});
closeOnBackdropClick(itemDialog);
deleteCancel.addEventListener("click", () => deleteDialog.close());
deleteForm.addEventListener("submit", acceptCardDelete);
deleteDialog.addEventListener("close", () => {
  cardDelete?.returnFocus?.focus();
  cardDelete = null;
});
closeOnBackdropClick(deleteDialog);
document.addEventListener("keydown", (event) => {
  if (document.querySelector("dialog[open]")) return;
  if (
    loaded && (event.ctrlKey || event.metaKey) && !event.altKey && !event.shiftKey
    && event.key.toLowerCase() === "s"
  ) {
    event.preventDefault();
    saveBoard();
    return;
  }
  // "/" reaches the card filter, the same key the library search uses. The
  // rendered board is the only place the field exists, so Markdown mode and a
  // board without columns keep the key for themselves.
  if (event.key === "/" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey
      && loaded && !editing && !toolbar.hidden && !isTypingTarget(event.target)) {
    event.preventDefault();
    searchInput.focus();
  }
});
onExtensionsChange(() => {
  if (loaded && mode.hidden === extensionEnabled("boards")) setMode(editing);
});

// Only a press and release that both land on the backdrop close the dialog.
// A text selection dragged out of a field ends with a click reported on the
// dialog itself, and that must not throw the card being edited away.
function closeOnBackdropClick(dialog) {
  let backdropPress = false;
  dialog.addEventListener("pointerdown", (event) => {
    backdropPress = event.button === 0 && event.target === dialog;
  });
  dialog.addEventListener("pointerup", (event) => {
    if (backdropPress && event.target === dialog) dialog.close();
    backdropPress = false;
  });
}

const more = document.getElementById("boardMore");
const menu = document.getElementById("boardMoreMenu");
const versions = document.getElementById("boardHistory");
function setMenu(open) {
  menu.hidden = !open;
  more.setAttribute("aria-expanded", String(open));
  if (open) versions.focus();
}
more.addEventListener("click", () => setMenu(menu.hidden));
document.addEventListener("pointerdown", event => {
  if (!menu.hidden && !more.parentElement.contains(event.target)) setMenu(false);
});
menu.addEventListener("keydown", event => {
  if (event.key === "Escape") {
    setMenu(false);
    more.focus();
  }
});
versions.addEventListener("click", async () => {
  setMenu(false);
  finishTitleEdit(true);
  const { openHistory } = await import("./history.js");
  openHistory(more, async () => {
    while (savePromise || hasChanges()) {
      if (!await saveBoard()) return null;
    }
    return isDraft || fileConflict ? null : { id, revision: fileRevision };
  });
});

loadBoard();

async function loadBoard() {
  const switches = loadExtensions();
  try {
    if (isDraft) {
      source.value = STARTER;
    } else {
      const response = await requestBoard(endpoint);
      source.value = response.markdown;
      savedTitle = response.title;
      fileRevision = response.file_revision;
      lineEnding = response.markdown.match(/\r\n?|\n/)?.[0] ?? "\n";
    }
    savedSource = source.value;
    loaded = true;
    actions.hidden = false;
    showError("");
    // Choose the first view with the server's switch already known, so an
    // enabled board does not flash its Markdown source on the way in.
    await switches;
    setMode(false);
  } catch (error) {
    showError(error.message);
  }
}

function setMode(edit, focus = false) {
  cancelCardDrag();
  finishTitleEdit(true);
  const enabled = extensionEnabled("boards");
  const modeHadFocus = document.activeElement === mode;
  editing = edit || !enabled;
  mode.hidden = !enabled;
  title.disabled = editing;
  addColumn.hidden = editing;
  if (editing && itemDialog.open) itemDialog.close();
  if (editing && deleteDialog.open) deleteDialog.close();
  enableHint.hidden = enabled;
  mode.textContent = editing ? "View board" : "Edit Markdown";
  editor.hidden = !editing;
  view.hidden = editing;
  updateTitle(editing ? "" : renderBoard());
  if ((focus || modeHadFocus) && editing) source.focus();
  else if (focus) mode.focus();
}

function updateTitle(heading) {
  title.innerHTML = serializeRuns(inlineToRuns(heading).map(({ href, ...run }) => run));
  if (!title.textContent.trim()) title.textContent = savedTitle;
  document.title = title.textContent + " - Grapho";
}

function finishTitleEdit(commit) {
  if (titleInput.hidden) return;
  const name = titleInput.value.trim();
  titleInput.hidden = true;
  title.hidden = false;
  if (!commit || !name || name === (board.title || savedTitle)) return;

  source.value = setBoardHeading(source.value, 1, board.titleLine, name);
  board = parseBoard(source.value);
  updateTitle(board.title);
  queueSave();
}

function hasChanges() {
  return source.value !== savedSource && (!isDraft || Boolean(source.value.trim()));
}

function syncUnloadGuard() {
  if (hasChanges() || savePromise) window.addEventListener("beforeunload", protectChanges);
  else window.removeEventListener("beforeunload", protectChanges);
}

function queueSave() {
  window.clearTimeout(saveTimer);
  syncUnloadGuard();
  if (savePromise || fileConflict) return;
  if (hasChanges()) saveTimer = window.setTimeout(saveBoard, 350);
  else showError("");
}

function protectChanges(event) {
  event.preventDefault();
  event.returnValue = true;
}

function pauseForChange() {
  fileConflict = true;
  window.clearTimeout(saveTimer);
  retry.hidden = true;
  downloadEdits.hidden = false;
  openDisk.hidden = false;
  openDisk.href = "/doc/" + id;
  showError("The saved board changed. Autosave is paused. Your edits are still in this tab.");
}

function saveBoard() {
  window.clearTimeout(saveTimer);
  if (savePromise) return savePromise;
  if (!loaded || !hasChanges()) return Promise.resolve(true);
  if (fileConflict) return Promise.resolve(false);
  savePromise = persistBoard(source.value);
  syncUnloadGuard();
  return savePromise;
}

async function persistBoard(markdown) {
  const target = new URL(endpoint, location.origin);
  if (isDraft) {
    target.searchParams.set("draft", "true");
    if (space && space !== "general") target.searchParams.set("space", space);
  }

  let saved = false;
  try {
    const response = await requestBoard(target, markdown.replaceAll("\n", lineEnding));
    savedSource = markdown;
    savedTitle = response.title;
    fileRevision = response.file_revision;
    if (fileConflict) return false;
    if (isDraft) {
      history.replaceState(null, "", "/doc/" + id + location.search + location.hash);
      isDraft = false;
    }
    updateTitle(editing ? "" : board.title);
    showError("");
    saved = true;
  } catch (error) {
    if (fileConflict || error.status === 412 || (!isDraft && error.status === 404)) pauseForChange();
    else showError(error.message);
  } finally {
    savePromise = null;
    syncUnloadGuard();
    if (saved && hasChanges()) queueSave();
  }
  return saved;
}

async function requestBoard(target, markdown) {
  let response;
  try {
    response = await fetch(target, {
      method: markdown === undefined ? "GET" : "PUT",
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: markdown === undefined ? undefined : JSON.stringify({ markdown, file_revision: fileRevision }),
    });
  } catch {
    throw new Error("Couldn't reach Grapho. Check that the server is still running.");
  }
  if (response.status === 401) {
    const next = location.pathname + location.search + location.hash;
    if (markdown === undefined) location.assign("/login?" + new URLSearchParams({ next }));
    throw new Error("Your session ended. Sign in from another tab and try again.");
  }
  if (!response.ok) {
    const result = await response.json().catch(() => null);
    const error = new Error(result?.error || "Grapho couldn't access this board.");
    error.status = response.status;
    throw error;
  }
  observeSync(response);
  const result = await response.json();
  result.file_revision ??= response.headers.get("x-grapho-revision");
  return result;
}

function showError(message) {
  if (errorMessage.textContent !== message) errorMessage.textContent = message;
  errorNotice.hidden = !message;
}

function renderBoard() {
  board = parseBoard(source.value);
  description.innerHTML = renderBoardMarkdown(board.description);
  description.hidden = !board.description;
  empty.hidden = board.columns.length > 0;
  toolbar.hidden = board.columns.length === 0;
  columns.hidden = board.columns.length === 0;
  const fragment = document.createDocumentFragment();
  board.columns.forEach((column, index) => fragment.append(renderColumn(column, index)));
  columns.replaceChildren(fragment);
  applyFilter();
  return board.title;
}

function renderColumn(column, index) {
  const section = document.createElement("section");
  section.className = "board-column";
  section.dataset.column = index;

  const heading = document.createElement("h2");
  const titleButton = boardButton("board-heading-button", plainTitle(column.title));
  titleButton.title = "Rename column";
  titleButton.addEventListener("click", () => {
    const current = board.columns[index];
    openColumn("Rename column", current.start, current.title, titleButton, index);
  });
  heading.append(titleButton);
  const addCard = boardButton("board-add-card", "+ Add card");
  addCard.addEventListener("click", () => openCard(index, board.columns[index].cards.length, addCard));
  section.append(heading, addCard);
  if (column.description) section.append(markdownElement(column.description));

  const list = document.createElement("ul");
  list.className = "board-card-list";
  list.setAttribute("role", "list");
  for (const [position, card] of column.cards.entries()) {
    const item = document.createElement("li");
    item.className = "board-card";
    item.dataset.card = position;
    const cardTitle = document.createElement("h3");
    const name = plainTitle(card.title);
    const edit = boardButton("board-heading-button", name || "Untitled card");
    item.addEventListener("click", (event) => {
      if (!event.target.closest("a, .board-card-delete")) openCard(index, position, edit);
    });
    cardTitle.append(edit);
    const grip = document.createElement("span");
    grip.className = "board-card-grip";
    grip.setAttribute("aria-hidden", "true");
    grip.innerHTML = '<svg viewBox="0 0 20 20" fill="currentColor"><circle cx="7" cy="5" r="1.2"/><circle cx="13" cy="5" r="1.2"/><circle cx="7" cy="10" r="1.2"/><circle cx="13" cy="10" r="1.2"/><circle cx="7" cy="15" r="1.2"/><circle cx="13" cy="15" r="1.2"/></svg>';
    item.append(cardTitle, grip, cardDeleteButton(index, position, name));
    if (card.description) item.append(markdownElement(card.description));
    list.append(item);
  }
  section.append(list);
  // Kept on every column so an active filter can explain an empty one without
  // adding and removing nodes while the writer types.
  const noMatches = document.createElement("p");
  noMatches.className = "board-column-empty";
  noMatches.textContent = "No matching cards";
  noMatches.hidden = true;
  section.append(noMatches);
  return section;
}

// The card filter is local and synchronous: typing hides or shows the cards
// already on the page and never changes the Markdown or queues a save. It
// searches the text the card shows, so **bold** text matches "bold", and every
// render re-applies it because a save or a drag replaces the card elements.
function applyFilter() {
  const query = searchQuery();
  for (const column of columns.children) {
    let matches = 0;
    for (const card of column.querySelectorAll(".board-card")) {
      const match = cardMatches(card, query);
      if (card.hidden !== !match) card.hidden = !match;
      if (match) matches += 1;
    }
    const noMatches = column.querySelector(".board-column-empty");
    if (noMatches) noMatches.hidden = !query || matches > 0;
  }
}

function searchQuery() {
  return searchInput.value.trim().replace(/\s+/g, " ").toLowerCase();
}

function cardMatches(card, query) {
  if (!query) return true;
  const title = card.querySelector("h3")?.textContent ?? "";
  const details = card.querySelector(".board-markdown")?.textContent ?? "";
  return (title + " " + details).replace(/\s+/g, " ").toLowerCase().includes(query);
}

function isTypingTarget(target) {
  return target instanceof Element
    && Boolean(target.closest("input, textarea, select, [contenteditable='true']"));
}

function boardButton(className, label) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = className;
  button.textContent = label;
  button.setAttribute("aria-haspopup", "dialog");
  return button;
}

function cardDeleteButton(column, position, name) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "board-card-delete";
  button.title = "Delete card";
  button.setAttribute("aria-haspopup", "dialog");
  button.setAttribute("aria-label", name.trim() ? "Delete card: " + name.trim() : "Delete card");
  button.innerHTML = '<svg viewBox="0 0 24 24" fill="none" aria-hidden="true"><path d="M5 7h14M9 7V4.8h6V7M7 7l.8 12.2h8.4L17 7M10 11v4.5M14 11v4.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>';
  button.addEventListener("click", () => openCardDelete(column, position, button));
  return button;
}

function plainTitle(value) {
  return inlineToRuns(value).map((run) => run.text).join("");
}

function openColumn(heading, line, value, returnFocus, column) {
  itemEdit = { line, value, returnFocus, column };
  showItemDialog(heading, value);
}

function openCard(column, position, returnFocus) {
  itemEdit = { column, position, returnFocus };
  const card = board.columns[column].cards[position];
  cardDescription.value = card?.description ?? "";
  showItemDialog(card ? "Edit card" : "Add card", card?.title ?? "");
}

function openCardDelete(column, position, returnFocus) {
  const card = board.columns[column]?.cards[position];
  if (!card) return;
  cardDelete = { column, position, returnFocus };
  const name = plainTitle(card.title).trim();
  deleteDescription.textContent = name
    ? `“${name}” will be removed from this board.`
    : "This untitled card will be removed from this board.";
  deleteDialog.showModal();
  deleteCancel.focus();
}

function acceptCardDelete(event) {
  event.preventDefault();
  const pending = cardDelete;
  const card = pending && board.columns[pending.column]?.cards[pending.position];
  if (!pending || !card) {
    deleteDialog.close();
    return;
  }
  applyBoardSource(removeBoardCard(source.value, card));
  pending.returnFocus = nextCardFocus(pending.column, pending.position);
  deleteDialog.close();
}

// The deleted card's button is gone, so focus moves to whatever now sits in
// its place: the next card's delete button, or the column's own controls. A
// filter can hide that card, so only cards still on screen can take focus.
function nextCardFocus(column, position) {
  const section = columns.children[column];
  if (!section) return null;
  const visible = [...section.querySelectorAll(".board-card:not([hidden])")];
  const next = visible.find((card) => Number(card.dataset.card) >= position) ?? visible.at(-1);
  return next?.querySelector(".board-card-delete")
    ?? section.querySelector(".board-add-card")
    ?? section.querySelector(".board-heading-button");
}

function showItemDialog(heading, value) {
  itemHeading.textContent = heading;
  itemTitle.value = value;
  itemTitle.setCustomValidity("");
  cardFields.hidden = itemEdit.line !== undefined;
  itemDialog.showModal();
  itemTitle.select();
}

function acceptItem(event) {
  event.preventDefault();
  const name = itemTitle.value.trim();
  if (!name) {
    itemTitle.setCustomValidity("Enter a title.");
    itemTitle.reportValidity();
    return;
  }

  if (itemEdit.line !== undefined) {
    if (name !== itemEdit.value) {
      applyBoardSource(setBoardHeading(source.value, 2, itemEdit.line, name));
      if (itemEdit.column !== undefined) {
        itemEdit.returnFocus = columns.children[itemEdit.column]?.querySelector("h2 button");
      }
    }
  } else {
    const { column: columnIndex, position } = itemEdit;
    const column = board.columns[columnIndex];
    const card = column.cards[position];
    const details = cardDescription.value.trim();
    if (card?.title !== name || card.description !== details) {
      const before = column.cards[position + 1];
      applyBoardSource(changeBoardCard(source.value, card, column, before, { title: name, description: details }));
      itemEdit.returnFocus = columns.children[columnIndex]?.querySelectorAll(".board-card h3 button")[position];
    }
  }
  itemDialog.close();
}

function applyBoardSource(markdown) {
  if (source.value === markdown) return;
  source.value = markdown;
  updateTitle(renderBoard());
  queueSave();
}

function moveCard(fromColumn, fromCard, toColumn, before) {
  const card = board.columns[fromColumn].cards[fromCard];
  const column = board.columns[toColumn];
  const markdown = changeBoardCard(source.value, card, column, column.cards[before]);
  if (markdown === source.value) return null;
  let position = before ?? column.cards.length;
  if (fromColumn === toColumn && fromCard < position) position--;
  applyBoardSource(markdown);
  return columns.children[toColumn].querySelector(`.board-card[data-card="${position}"]`);
}

function markdownElement(markdown) {
  const element = document.createElement("div");
  element.className = "board-markdown";
  element.innerHTML = renderBoardMarkdown(markdown);
  return element;
}

const observeSync = watchTransfers({
  documentId: () => id,
  revision: () => fileRevision,
  busy: () => hasChanges() || savePromise || fileConflict || itemDialog.open ||
    !titleInput.hidden || columns.classList.contains("is-dragging"),
  conflict: pauseForChange,
});
