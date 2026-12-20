// All requests here are to this Grapho server. Only the server contacts a peer.
import { listSpaces, renderReview } from "./portable.js";
import { watchSync } from "./transfer-events.js";

const get = id => document.getElementById("sync" + id);
const dialog = get("Dialog");
const scroll = dialog.querySelector(".transfer-scroll");
const submit = get("Submit");
const cancel = get("Cancel");
const setup = get("Setup");
const space = get("Space");
const connections = get("Connections");
const review = get("Review");
const status = get("Status");
const api = "/api/sync";
let request, preview, invitation, expiry, action, busy, refreshing;

function node(tag, value, className = "") {
  const el = document.createElement(tag);
  el.className = className;
  el.textContent = value;
  return el;
}

function post(name, body) {
  return request(api + "/" + name, { method: "POST", redirect: "error", body });
}

function localName(id) {
  const row = document.querySelector('#spaceList [data-space-id="' + CSS.escape(id) + '"]');
  return row?.querySelector(".storage-space-name").textContent || id;
}

function actionButton(label, name, onClick) {
  const button = node("button", label, "text-button");
  button.type = "button";
  button.dataset.action = name;
  button.onclick = onClick;
  return button;
}

function connection(peer) {
  const row = document.createElement("article");
  row.dataset.syncId = peer.id;
  row.dataset.syncSpace = peer.space;
  const state = peer.paused ? "Paused" : peer.running ? "Syncing" : peer.retry_at ? "Retry scheduled"
    : peer.error ? "Needs attention" : peer.pending ? "Changes pending" : peer.conflicts ? "Review needed"
    : peer.last_success ? "Sync enabled" : "Waiting for first sync";
  const last = peer.last_success ? new Date(peer.last_success).toLocaleString() : "Never";
  row.append(node("strong", localName(peer.space) + " · " + state, "storage-space-name"),
    node("p", peer.remote_name + " · " + (peer.endpoint || "Server " + peer.remote_instance), "backup-path"),
    node("p", "Last successful sync · " + last + (peer.pending && state !== "Changes pending" ? " · Changes pending" : ""), "storage-status"));
  if (peer.error) row.append(node("p", peer.error, "storage-status is-error"));
  if (!peer.endpoint && peer.pending && !peer.paused) {
    row.append(node("p", "Waiting for the other server to connect.", "storage-status"));
  }
  if (peer.retry_at && !peer.paused) {
    row.append(node("p", "Next retry · " + new Date(peer.retry_at).toLocaleString(), "storage-status"));
  }
  if (peer.conflicts) {
    row.append(node("p", peer.conflicts + (peer.conflicts === 1 ? " conflict." : " conflicts.") +
      (!peer.endpoint ? " Review conflicts on the server that started sync." : peer.paused ? " Resume to review." : ""), "storage-status"));
  }
  const actions = node("div", "", "space-transfers");
  const command = (label, name) => actionButton(label, name, async event => {
    const button = event.currentTarget;
    if (button.hasAttribute("aria-busy")) return;
    button.setAttribute("aria-busy", "true");
    status.textContent = "";
    try {
      await post(name, { id: peer.id });
      await refresh();
    } catch (e) {
      status.textContent = e.userMessage;
    } finally {
      button.removeAttribute("aria-busy");
    }
  });
  if (!peer.paused && peer.endpoint) actions.append(command("Sync now", "now"));
  actions.append(peer.paused ? command("Resume", "resume") : command("Pause", "pause"));
  if (peer.conflicts && peer.endpoint && !peer.paused) {
    actions.append(actionButton("Review conflicts", "review", () => reviewConflicts(peer)));
  }
  actions.append(actionButton("Disconnect", "disconnect", () => disconnect(peer)));
  row.append(actions);
  return row;
}

export function configure(send, peers) {
  request = send;
  const current = connections.contains(document.activeElement) && document.activeElement;
  const rows = peers.map(connection);
  const activated = invitation && peers.find(peer => peer.id === invitation.id);
  if (activated) {
    if (activated.space !== invitation.space) document.dispatchEvent(new Event("grapho-import"));
    forgetInvitation("Connected. The pairing code is no longer valid.");
  }
  if (invitation) {
    const row = node("article", "Pairing pending for " + invitation.name + ". ", "storage-status");
    row.append(actionButton("Check pairing", "check", refresh),
      actionButton("Revoke code", "cancel", () => revoke().catch(e => { status.textContent = e.userMessage; })));
    rows.push(row);
  }
  connections.replaceChildren(...rows);
  if (current) {
    const id = current.closest("article").dataset.syncId;
    const row = rows.find(row => row.dataset.syncId === id);
    const name = current.dataset.action;
    const next = name === "pause" ? "resume" : name === "resume" ? "pause" : name;
    (row?.querySelector('[data-action="' + name + '"]') || row?.querySelector('[data-action="' + next + '"]') || row?.querySelector("button")
      || document.getElementById("spaceSync")).focus({ preventScroll: true });
  }
  // An invitation alone must not subscribe this browser or any other tab.
  watchSync(peers.length > 0, refresh);
}

async function refresh() {
  // Ignore responses overtaken by a newer notification or a manual action.
  const latest = refreshing = request(api);
  try {
    const peers = await latest;
    if (latest === refreshing) configure(request, peers);
  } catch (e) {
    status.textContent = e.userMessage;
  }
}

function show(title, notice, label, onSubmit) {
  get("Title").textContent = title;
  get("Notice").textContent = notice;
  get("Message").textContent = "";
  get("Error").hidden = true;
  setup.disabled = setup.hidden = true;
  get("Invitation").hidden = review.hidden = true;
  get("Identities").replaceChildren();
  submit.hidden = !onSubmit;
  submit.textContent = label;
  submit.className = "button button-primary";
  cancel.textContent = onSubmit ? "Cancel" : "Done";
  action = onSubmit;
  if (!dialog.open) dialog.showModal();
  scroll.scrollTop = 0;
  scroll.focus();
}

function identify(label, name, space, instance) {
  get("Identities").append(node("strong", label + " · " + name),
    node("p", "Space " + space), node("p", "Server " + instance));
}

function identifyPair(peer) {
  identify("Local", localName(peer.space), peer.space, peer.instance);
  identify(peer.endpoint || "Remote", peer.remote_name, peer.remote_space, peer.remote_instance);
}

function disconnect(peer) {
  show("Disconnect Spaces?", "Sync stops. Both servers keep their local documents, deleted pages and history." +
    (peer.endpoint ? " If the other server is offline, disconnect there too to revoke access." : ""),
    "Disconnect", async () => {
      const result = await post("disconnect", { id: peer.id });
      dialog.close();
      status.textContent = result?.warning || "Disconnected. Both local copies are preserved.";
      await refresh();
    });
  identifyPair(peer);
  submit.className = "button button-danger";
  cancel.focus();
}

function forgetInvitation(message) {
  clearTimeout(expiry);
  invitation = null;
  get("Invite").value = "";
  if (!get("Invitation").hidden && dialog.open) {
    show("Pairing code", message, "");
    cancel.focus();
  }
}

async function revoke() {
  await post("cancel", { id: invitation.id });
  forgetInvitation("Pairing code revoked.");
  await refresh();
}

async function invite() {
  const { code, ...info } = await post("invite", { space: space.value });
  invitation = info;
  show("Pairing code", "On the other server, choose Sync Spaces and enter this server’s address and code. Check these IDs before confirming. The code expires in 10 minutes.", "");
  identify(location.origin, info.name, info.space, info.instance);
  get("Invitation").hidden = false;
  get("Invite").value = code;
  get("Invite").select();
  clearTimeout(expiry);
  expiry = setTimeout(() => {
    forgetInvitation("The code expired. Create a new code to try again.");
    refresh();
  }, 600000);
  await refresh();
}

function showReview({ status: peer, review: data }, pairing) {
  const id = peer.id;
  preview = id;
  show(pairing ? "Confirm pairing" : "Review conflicts", pairing
    ? "Verify both servers and Space IDs. Saved changes, history and deletions will sync in both directions."
    : "Your choices will sync to the other server. Earlier versions remain in history.",
    pairing ? "Confirm pairing" : "Apply resolutions", async () => {
      const body = { id, token: data.token };
      if (!pairing) body.choices = Object.fromEntries([...review.querySelectorAll("select")].map(s => [s.name, s.value]));
      try {
        await post(pairing ? "confirm" : "resolve", body);
      } catch (e) {
        // A confirmation consumes its preview. Reopen to get fresh heads
        // rather than resubmitting an old decision after a concurrent edit.
        await refresh();
        show(pairing ? "Check pairing" : "Check changes", pairing
          ? "Check the connection in Storage. If it isn’t listed, create a new code and preview again."
          : "Review the latest changes before applying any resolutions.", "");
        throw e;
      }
      preview = null;
      dialog.close();
      if (pairing && peer.space !== peer.remote_space) document.dispatchEvent(new Event("grapho-import"));
      await refresh();
    });
  identifyPair(peer);
  review.hidden = false;
  renderReview(review, data, doc => request(api + "/" + id + "/compare/" + doc), pairing ? "preview" : "resolve");
  if (data.words) review.prepend(node("p", "New dictionary words · " + data.words));
  if (!data.rows.length) review.prepend(node("p", "No document changes."));
  if (pairing && peer.space !== peer.remote_space) {
    review.prepend(node("p", "The empty Space will adopt the other Space’s ID. If both are empty, they will use the local Space ID."));
  }
  if (!pairing && !data.rows.some(row => row.choices.length)) {
    action = null;
    submit.hidden = true;
    cancel.textContent = "Done";
    get("Notice").textContent = "No conflicts need a decision. Sync will continue automatically.";
    refresh();
  }
}

function reviewConflicts(peer) {
  show("Review conflicts", "", "");
  run(async () => showReview(await post("review", { id: peer.id }), false), "Comparing versions.");
}

async function connect() {
  const code = get("Code").value.trim();
  get("Code").value = "";
  const endpoint = get("Endpoint").value.trim();
  showReview(await post("preview", { space: space.value, endpoint, code }), true);
}

function modeChanged() {
  const incoming = get("Mode").value === "invite";
  get("Peer").disabled = get("Peer").hidden = incoming;
  get("Hint").textContent = incoming
    ? "Use an empty Space to receive a new copy, or choose a Space you already transferred. Only give the code to a server you trust."
    : "On the other server, open Sync Spaces and choose Create a pairing code for the Space you want to connect.";
  if (incoming) get("Code").value = "";
  submit.textContent = incoming ? "Create code" : "Preview";
  action = incoming ? invite : connect;
}

export function open(send) {
  request = send;
  status.textContent = "";
  if (!isSecureContext) {
    show("Sync Spaces", "Open Grapho over HTTPS or from localhost before using a pairing code.", "");
    return;
  }
  get("Form").reset();
  listSpaces(space);
  const connected = [...connections.querySelectorAll("[data-sync-id]")].map(row => row.dataset.syncSpace);
  for (const option of space.options) if (connected.includes(option.value)) option.disabled = true;
  space.selectedIndex = [...space.options].findIndex(option => !option.disabled);
  if (!space.value) {
    show("Sync Spaces", "You need an available, unpaired Space. You can create an empty one to receive a copy.", "New Space", () => {
      dialog.close();
      document.getElementById("spaceAdd").click();
    });
    return;
  }
  show("Sync Spaces", "Each server keeps a local copy. Pair only servers you trust with every version, image and deleted page in this Space.", "Preview", connect);
  setup.hidden = setup.disabled = false;
  modeChanged();
  get("Mode").focus();
}

async function run(fn, message) {
  if (!fn || busy) return;
  busy = true;
  get("Message").textContent = message;
  get("Error").hidden = true;
  scroll.focus({ preventScroll: true });
  setup.disabled = cancel.disabled = submit.disabled = get("Revoke").disabled = true;
  try {
    await fn();
  } catch (e) {
    get("Error").textContent = e.userMessage || "Sync failed. Reopen this dialog to try again.";
    get("Error").hidden = false;
  } finally {
    get("Message").textContent = "";
    setup.disabled = setup.hidden;
    busy = cancel.disabled = submit.disabled = get("Revoke").disabled = false;
  }
}

get("Copy").onclick = async () => {
  get("Invite").select();
  try {
    await navigator.clipboard.writeText(get("Invite").value);
    get("Message").textContent = "Code copied.";
  } catch {
    get("Message").textContent = "Copy the selected code manually.";
  }
};
get("Mode").onchange = modeChanged;
get("Revoke").onclick = () => run(revoke, "Revoking code.");
get("Form").onsubmit = event => {
  event.preventDefault();
  run(action, action === connect ? "Checking the remote Space and version history." : "Saving.");
};
cancel.onclick = () => dialog.close();
dialog.oncancel = event => { if (busy) event.preventDefault(); };
dialog.onclose = () => {
  if (invitation && !get("Invitation").hidden) refresh();
  if (preview) post("cancel", { id: preview }).catch(e => { status.textContent = e.userMessage; });
  preview = null;
  review.replaceChildren();
  get("Invite").value = get("Code").value = "";
  get("Identities").replaceChildren();
  if (!dialog.open && (document.activeElement === document.body || dialog.contains(document.activeElement))) {
    document.getElementById("spaceSync").focus();
  }
};
