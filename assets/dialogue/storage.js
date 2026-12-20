'use strict';

async function dialogueStore(name, mode, operation) {
  let db;
  try {
    db = await new Promise((resolve, reject) => {
      const request = indexedDB.open('grapho.dialogue.' + name, 1);
      request.onupgradeneeded = () => request.result.createObjectStore(name);
      request.onerror = () => reject(request.error);
      request.onblocked = () => {
        request.onsuccess = () => request.result.close();
        reject();
      };
      request.onsuccess = () => resolve(request.result);
    });
    return await new Promise((resolve, reject) => {
      const tx = db.transaction(name, mode);
      const request = operation(tx.objectStore(name));
      tx.oncomplete = () => resolve(mode === 'readonly' ? request.result : true);
      tx.onabort = () => reject(tx.error);
    });
  } catch {
    // Storage may be full or disabled, for example in private browsing.
    return mode === 'readonly' ? null : false;
  } finally {
    db?.close();
  }
}

function dialogueDrafts(prefix, key) {
  const store = (mode, operation) => dialogueStore('drafts', mode, operation);
  let pending = null;

  // Keep the normal path synchronous so a last keystroke survives navigation.
  // After a quota failure serialize IndexedDB writes, including cleanup, so
  // a late transaction can never replace a newer snapshot or revive a saved one.
  function write(draft) {
    if (!pending) {
      try {
        if (!draft) {
          localStorage.removeItem(key);
          return Promise.resolve(true);
        }
        const value = JSON.stringify(draft);
        localStorage.setItem(key, value);
        if (localStorage.getItem(key) === value) return Promise.resolve(true);
      } catch {
        if (!draft) return Promise.resolve(false);
      }
    }
    pending = Promise.resolve(pending).then(async () => {
      const ok = await store('readwrite', db => draft ? db.put({ ...draft, key }, key) : db.delete(key));
      if (ok) {
        try { localStorage.removeItem(key); } catch { /* IndexedDB is authoritative. */ }
      }
      return ok;
    });
    return pending;
  }

  function local() {
    const drafts = [];
    try {
      for (const id of Object.keys(localStorage)) {
        if (id === key || !id.startsWith(prefix)) continue;
        try {
          const value = localStorage.getItem(id);
          drafts.push({ ...JSON.parse(value), key: id, value });
        } catch { /* Ignore damaged records. */ }
      }
    } catch { /* IndexedDB may still be available. */ }
    return drafts;
  }

  async function backups() {
    const all = await store('readonly', db => db.getAll(IDBKeyRange.bound(prefix, prefix + '\uffff')));
    return (all || []).filter(draft => draft.key !== key);
  }

  // An older tab might have edited the offered draft since this tab opened.
  async function remove(draft) {
    if (draft.value !== undefined) {
      try {
        if (localStorage.getItem(draft.key) === draft.value) localStorage.removeItem(draft.key);
        return true;
      } catch { return false; }
    }
    return store('readwrite', db => {
      const request = db.get(draft.key);
      request.onsuccess = () => {
        const current = request.result;
        if (current?.modified === draft.modified && current.text === draft.text) db.delete(draft.key);
      };
      return request;
    });
  }

  return { write, local, backups, remove };
}
