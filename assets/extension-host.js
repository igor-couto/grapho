// Shared by the library and trusted document editors. Everything runs on the
// current Grapho origin, with its normal session and protected document routes.
(() => {
  "use strict";

  let observeSync;

  async function request(url, data, timeoutMs = 30000) {
    // Keep local recovery available if a mobile connection silently stalls,
    // including browsers that do not yet support AbortSignal.timeout.
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const response = await fetch(url, {
        cache: "no-store",
        signal: controller.signal,
        ...(data === undefined ? {} : {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(data),
        }),
      });
      const result = await response.json().catch(() => null);
      if (!response.ok || result === null) {
        const message = response.status === 401 ? "Please sign in again." :
          result?.error || "Could not read the response from Grapho.";
        throw Object.assign(new Error(message), { status: response.status });
      }
      if (url.startsWith("/api/documents/")) observeSync?.(response);
      return result;
    } finally {
      clearTimeout(timeout);
    }
  }

  const scope = space => space ? "?space=" + encodeURIComponent(space) : "";
  const endpoint = (kind, id) => "/api/documents/" + encodeURIComponent(id) +
    "/extension/" + encodeURIComponent(kind);

  function uuid() {
    if (crypto.randomUUID) return crypto.randomUUID();
    // Local HTTP on a phone still provides getRandomValues.
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    return Array.from(bytes, (n, i) =>
      ([4, 6, 8, 10].includes(i) ? "-" : "") + n.toString(16).padStart(2, "0")).join("");
  }

  window.GraphoHost = Object.freeze({
    uuid,
    manifests: () => request("/api/extensions/manifest", undefined, 15000),
    read: (kind, id) => request(endpoint(kind, id)),
    save: (kind, id, update, space) => request(endpoint(kind, id) + scope(space), update),
    list: (kind, space) => request("/api/extensions/" + encodeURIComponent(kind) + "/documents" + scope(space)),
    appearance: (kind, space, settings) => request("/api/extensions/" + encodeURIComponent(kind) + "/appearance" + scope(space), settings),
    library: space => "/" + scope(space),
    async watchTransfers(options) {
      const { watchTransfers } = await import("./transfer-events.js");
      observeSync = watchTransfers(options);
    },
    async history({ button, prepare }) {
      const { openHistory } = await import("./history.js");
      return openHistory(button, prepare);
    },
  });
})();
