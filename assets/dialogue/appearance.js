'use strict';

// Keep previews out of the dialogue's save, undo and recovery paths.
function dialogueAppearance(session) {
  const view = document.getElementById('viewport');
  const button = document.getElementById('graph-settings');
  const dialog = document.getElementById('appearance');
  const form = dialog.querySelector('form');
  const fields = form.elements;
  const error = form.querySelector('[role=alert]');
  const defaults = {theme: 'graphite', background: 'dots', color: null, pattern: null};
  const channel = window.BroadcastChannel && new BroadcastChannel('grapho.dialogue.appearance');
  let saved, draft, saving = false, loading = 0;

  function paint(settings) {
    view.dataset.palette = settings.theme;
    view.dataset.background = settings.background;
    const palette = getComputedStyle(view);
    const color = settings.color ?? palette.getPropertyValue('--bg-deep').trim();
    const pattern = settings.pattern ?? palette.getPropertyValue('--line-strong').trim();
    for (const element of [view, dialog]) {
      element.style.setProperty('--drawing-background-color', color);
      element.style.setProperty('--drawing-pattern-color', pattern);
    }
    fields.color.value = color;
    fields.pattern.value = pattern;
    fields.pattern.disabled = settings.background === 'plain';
  }

  function preview(settings) {
    draft = {...settings};
    fields.theme.value = draft.theme;
    fields.background.value = draft.background;
    paint(draft);
  }

  async function load() {
    const request = ++loading;
    const space = session.space;
    try {
      const settings = await GraphoHost.appearance('dialogue', space);
      if (request !== loading || session.space !== space) return;
      saved = settings;
      if (!dialog.open) paint(saved);
    } finally {
      if (request === loading) button.disabled = false;
    }
  }

  button.onclick = async () => {
    error.textContent = '';
    if (!saved) {
      button.disabled = true;
      try { await load(); }
      catch {
        error.textContent = 'Could not load settings. Showing defaults.';
      }
    }
    preview(saved || defaults);
    dialog.showModal();
  };
  form.oninput = ({target}) => {
    draft[target.name] = target.value;
    paint(draft);
  };
  document.getElementById('appearance-reset').onclick = () => preview(defaults);
  document.getElementById('appearance-cancel').onclick = () => dialog.close();
  dialog.oncancel = event => { if (saving) event.preventDefault(); };
  dialog.onclose = () => paint(saved || defaults);
  form.onsubmit = async event => {
    event.preventDefault();
    if (saving) return;
    const space = session.space;
    saving = form.inert = true;
    error.textContent = '';
    try {
      const settings = await GraphoHost.appearance('dialogue', space, draft);
      ++loading;
      saved = settings;
      dialog.close();
      channel?.postMessage(space);
    } catch (reason) {
      error.textContent = 'Settings were not saved. ' + reason.message;
    } finally {
      saving = form.inert = false;
    }
  };

  // A failed preference read must never prevent editing the document.
  const refresh = () => load().catch(() => {});
  if (channel) channel.onmessage = event => {
    if (event.data === session.space) refresh();
  };
  refresh();
}
