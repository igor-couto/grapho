'use strict';

// The graph owns undo and recovery snapshots. Grapho owns the document ID,
// Space, file revision and version history. Serialize saves so each edit
// starts with the revision acknowledged by the previous request.
function dialogueSession(editor) {
  let id = location.pathname.split('/').pop();
  let space = new URLSearchParams(location.search).get('space');
  let revision, timer, pending, attempt, conflict = false, restoredRevision;

  async function open() {
    await GraphoHost.watchTransfers({
      documentId: () => id,
      scope: () => space || 'general',
      revision: () => revision,
      busy: () => pending || conflict || editor.dirty() || editor.busy(),
      conflict() {
        clearTimeout(timer);
        if (!conflict) restoredRevision = revision;
        conflict = true;
        if (editor.dirty()) showConflict();
        else editor.status('Newer server version. Reopen to see changes.', true);
      },
    });
    if (location.pathname.startsWith('/dialogue/new/')) return null;
    const entry = await GraphoHost.read('dialogue', id);
    space = entry.space_id;
    revision = entry.file_revision;
    return entry;
  }

  const list = () => GraphoHost.list('dialogue', space || 'general');
  const create = (newId, doc) => GraphoHost.save('dialogue', newId, doc, space);
  const library = () => GraphoHost.library(space);

  function changed() {
    clearTimeout(timer);
    if (!editor.dirty()) return;
    if (conflict) return showConflict();
    timer = setTimeout(flush, 850);
  }

  function showConflict() {
    editor.status('Newer server version.', true, { label: 'Keep a copy', run: () => flush(true) });
  }

  function signIn() {
    for (const name of ['status', 'node-status']) {
      const link = document.createElement('a');
      link.href = '/login';
      link.target = '_blank';
      link.rel = 'noopener';
      link.textContent = 'Sign in';
      document.getElementById(name).append(' ', link);
    }
  }

  // A dropped response can leave the retry one revision behind. Compare
  // content instead of JSON key order before accepting the stored snapshot.
  function equivalent(a, b) {
    if (a === b) return true;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Array.isArray(a) !== Array.isArray(b)) return false;
    const keys = Object.keys(a);
    return keys.length === Object.keys(b).length && keys.every(k => Object.hasOwn(b, k) && equivalent(a[k], b[k]));
  }

  async function write() {
    const snapshot = editor.snapshot();
    const update = JSON.parse(snapshot);
    const prior = attempt;
    attempt = {snapshot, update};
    editor.status('Saving…');
    try {
      let entry, acknowledged = snapshot;
      try {
        entry = revision == null ? await create(id, update) :
          await GraphoHost.save('dialogue', id, {...update, file_revision: revision});
      } catch (error) {
        if (error.status !== 409) throw error;
        try { entry = await GraphoHost.read('dialogue', id); }
        catch (readError) {
          // A removed document is still a conflict. Allow saving a new copy.
          throw readError.status === 404 ? error : readError;
        }
        const match = [attempt, prior].find(sent => sent && entry.title === sent.update.title &&
          equivalent(sent.update.body, entry.body));
        if (!match) throw error;
        acknowledged = match.snapshot;
      }
      attempt = null;
      space = entry.space_id;
      revision = entry.file_revision;
      if (location.pathname !== '/doc/' + id) history.replaceState(null, '', '/doc/' + id);
      editor.saved(acknowledged, entry);
      return true;
    } catch (error) {
      clearTimeout(timer);
      if (error.status === 409) {
        restoredRevision = revision;
        conflict = true;
        showConflict();
      } else if (error.status === 401) {
        editor.status(error.message, true);
        signIn();
      } else {
        editor.status(error.message, true, { label: 'Retry', run: () => flush() });
        if (snapshot !== editor.snapshot()) changed();
      }
      return false;
    }
  }

  async function flush(manual = false) {
    if (pending && !await pending) return false;
    if (!editor.dirty()) return true;
    if (conflict) {
      if (!manual || !confirm('Grapho has newer edits. Save your changes as a separate dialogue and keep both?')) {
        showConflict();
        return false;
      }
      id = GraphoHost.uuid();
      revision = null;
      conflict = false;
      attempt = null;
      history.replaceState(null, '', '/dialogue/new/' + id + (space ? '?space=' + encodeURIComponent(space) : ''));
      editor.copy();
    }
    clearTimeout(timer);
    if (!pending) pending = write().finally(() => { pending = null; });
    return pending;
  }

  async function showHistory() {
    try {
      await GraphoHost.history({
        button: document.getElementById('version-history'),
        async prepare() {
          if (!await flush() || editor.dirty()) return null;
          return {id, revision};
        },
      });
    } catch (error) { editor.status(error.message, true); }
  }

  window.addEventListener('online', () => flush());
  window.addEventListener('focus', () => {
    if (editor.dirty() && document.querySelector('#status a')) flush();
  });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden && editor.dirty()) flush();
  });
  window.addEventListener('pageshow', event => { if (event.persisted && !editor.dirty()) location.reload(); });

  return {
    open, list, create, library, changed, flush, showHistory,
    restore(baseRevision) {
      restoredRevision = baseRevision;
      conflict = (baseRevision ?? null) !== (revision ?? null);
    },
    // Reopening a stale draft twice must never rebase it onto the newer file.
    get draftRevision() { return conflict ? restoredRevision : revision; },
    get id() { return id; },
    get space() { return space || 'general'; },
    get revision() { return revision; },
    get writing() { return !!pending; },
  };
}
