// Manual transfers and sync both invalidate saved views. Notifications are
// best effort. The store still checks the editor's revision on every save.
let channel, stream, onTransfer, onStatus;
let enabled = false;
let checkOnConnect = false;
let lastChange;

function receive(data) {
  if (typeof data.active === "boolean") setActive(data.active);
  if (enabled && data.change != null) {
    // A commit can fall between the initial document or library read and
    // opening the stream, including when another tab takes over the lock.
    if (!data.changed?.length && lastChange != null && lastChange !== data.change) {
      data = { ...data, refresh: true, missed: true };
    }
    lastChange = data.change;
  }
  // The initial exchange can commit before Storage gets its confirmation.
  // Existing tabs recheck once the subscription covers subsequent commits.
  if (data.starting) checkOnConnect = true;
  if (data.status && checkOnConnect) {
    checkOnConnect = false;
    data = { ...data, refresh: true };
  }
  if (data.status) onStatus?.();
  if (data.probe || data.refresh || data.manual || data.changed?.length) onTransfer?.(data);
}

function listen() {
  if (channel || !window.BroadcastChannel) return;
  channel = new BroadcastChannel("grapho-transfer");
  channel.onmessage = ({ data }) => receive(data);
}

function publish(data) {
  channel?.postMessage(data);
  receive(data);
}

// Keep one same-origin event stream across tabs where possible. One per tab
// could use up all of the browser's HTTP/1 connections and prevent saving.
function subscribe() {
  if (!enabled || stream || !window.EventSource) return;
  stream = new AbortController();
  const { signal } = stream;
  function connect() {
    if (signal.aborted) return;
    return new Promise(resolve => {
      const source = new EventSource("/api/sync/events");
      source.onmessage = event => publish(JSON.parse(event.data));
      source.onerror = () => {
        // A terminal response (including 204 after disconnect) stops retries.
        // A temporary outage is handled by EventSource using Last-Event-ID.
        if (source.readyState === EventSource.CLOSED) publish({ active: false });
      };
      signal.addEventListener("abort", () => {
        source.close();
        resolve();
      }, { once: true });
    });
  }
  if (channel && navigator.locks) {
    navigator.locks.request("grapho-sync-events", { signal }, connect).catch(() => {
      if (!signal.aborted) connect();
    });
  } else connect();
}

function unsubscribe() {
  stream?.abort();
  stream = null;
  checkOnConnect = false;
  lastChange = null;
}

function setActive(active) {
  if (active === enabled) return;
  enabled = active;
  if (active) subscribe();
  else unsubscribe();
}

export function syncActive() {
  return enabled;
}

window.addEventListener("pagehide", unsubscribe);
window.addEventListener("pageshow", event => {
  if (!event.persisted || !enabled) return;
  subscribe();
  receive({ refresh: true, status: true });
});

// Storage can activate already-open tabs without any background discovery.
export function watchSync(active, refresh) {
  onStatus = refresh;
  listen();
  if (active !== enabled) publish({ active, starting: active });
}

export function watchTransfers({ documentId, busy, scope, revision, conflict, refresh = () => location.reload() }) {
  listen();
  onTransfer = async data => {
    if (!documentId) return data.probe ? undefined : refresh();
    const id = documentId();
    if (!id) return;
    if (data.probe) {
      if (busy() && (!data.space || !scope || data.space === scope())
          && (!data.ids || data.ids.includes(id))) {
        channel.postMessage({ blocked: data.probe });
      }
      return;
    }
    if (data.refresh && !data.changed?.includes(id)) {
      // The server missed events during a reconnect. Check the revision
      // without downloading the live drawing or replacing a draft.
      const observed = revision();
      if (!observed) {
        // The stream can beat decoding the first document or loading its fonts.
        if (data.missed && !busy()) refresh();
        return;
      }
      try {
        const response = await fetch("/api/documents/" + encodeURIComponent(id) + "/history");
        if (response.status !== 404 && (!response.ok || (await response.json()).revision === observed)) return;
      } catch {
        return;
      }
      // A newer save or an editor switch can overtake this lookup.
      if (documentId() !== id || revision() !== observed) return;
    } else if (!data.changed.includes(id)) return;
    if (busy()) conflict();
    else refresh();
  };
  // Inspect the normal listing/open/save response. An unpaired installation
  // makes no request to a sync endpoint, even during startup.
  return response => {
    if (!enabled && response.headers.get("X-Grapho-Sync") === "1") {
      lastChange = response.headers.get("X-Grapho-Sync-Change");
      setActive(true);
    }
  };
}

export async function checkEditors(space, ids) {
  if (!window.BroadcastChannel) return;
  const channel = new BroadcastChannel("grapho-transfer");
  const probe = Math.random().toString();
  let blocked = false;
  channel.onmessage = ({ data }) => { if (data.blocked === probe) blocked = true; };
  channel.postMessage({ probe, space, ids });
  await new Promise(resolve => setTimeout(resolve, 220));
  channel.close();
  if (blocked) throw Error("An editor in this browser has pending changes. Save or download your edits and resolve any conflicts first.");
}

export function refreshTabs(changed) {
  if (!window.BroadcastChannel) return;
  const channel = new BroadcastChannel("grapho-transfer");
  channel.postMessage({ changed, manual: true });
  channel.close();
}
