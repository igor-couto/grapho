'use strict';

const byId = id => document.getElementById(id);
const model = DialogueModel;
const preview = byId('playtest');
const nodeEditor = byId('node-editor');
const checks = byId('checks');
const search = byId('search');
const filesDialog = byId('files');
const title = byId('title');
const compact = matchMedia('(max-width: 780px)');
const library = new Map();
const past = [], future = [];
let data, selected, filename, drafts;
let chosen, routeIndex, saved, previous, typing, recovery;
let draftWrite, libraryError;
let dirty = false, importing = false;

const server = dialogueSession({
  status: setStatus,
  dirty: () => dirty,
  busy: () => importing || document.querySelector('dialog[open]') || byId('viewport').matches(':active'),
  snapshot: () => previous,
  saved(text, entry) {
    saved = text;
    filename ||= JSON.parse(previous).body.filename;
    status(saved === previous ? (entry.body.draft ? 'Draft saved' : 'Saved') : 'Unsaved changes');
    if (dirty) server.changed();
  },
  copy() {
    const old = drafts;
    drafts = recoveryStore();
    title.value = documentTitle().slice(0, 193).trimEnd() + ' (copy)';
    filename = uniqueName(exportName(), true);
    previous = serialize();
    saved = null;
    past.length = future.length = 0;
    status('Unsaved changes');
    draftWrite.then(ok => { if (ok) old.write(null); });
    // The original document now belongs in cross-dialogue search.
    refreshLibrary().catch(error => { libraryError = error.message; });
  },
});

function recoveryStore() {
  const prefix = 'grapho.dialogue.draft.1.' + server.id + '.';
  return dialogueDrafts(prefix, prefix + GraphoHost.uuid());
}

const filenameKey = name => name.normalize('NFC').toLowerCase();
const documentTitle = () => title.value.trim().replace(/\s+/gu, ' ') || 'Untitled dialogue';

function uniqueName(preferred, copy = false) {
  const taken = new Set([...library.values()].map(item => filenameKey(item.name)));
  if (copy) taken.add(filenameKey(preferred));
  let candidate = preferred;
  let stem = preferred.slice(0, -5);
  for (let n = 2; taken.has(filenameKey(candidate)); n++) {
    const suffix = '-' + n + '.json';
    while (new TextEncoder().encode(stem + suffix).length > 200) stem = Array.from(stem).slice(0, -1).join('');
    candidate = stem + suffix;
  }
  return candidate;
}

function exportName() {
  if (filename) return filename;
  const preferred = model.filename({entity: data.entity.trim() || title.value.trim()});
  try { return uniqueName(DialogueExchange.filename(preferred)); }
  catch { return uniqueName('dialogue.json'); }
}

function serialize(issues = model.checks(data)) {
  const body = {
    version: 1, filename: exportName(), profile: DialogueProfiles.current(),
    draft: issues.some(issue => issue.error), data,
  };
  return JSON.stringify({title: documentTitle(), body});
}

function loadSnapshot(documentData) {
  const {body} = documentData;
  data = model.inspect(body.data);
  DialogueProfiles.apply(body.profile);
  title.value = documentData.title;
  filename = body.filename;
}

const findNode = id => data.nodes.find(n => n.id === id);
const draw = () => graph.render(data, selected, chosen, routeIndex);
const graph = new DialogueGraph(byId('viewport'), byId('paper'), {
  select(id, reply, route) {
    editNode(id, false, reply, route);
  },
  move(id, position) {
    const entry = findNode(id);
    if (!entry || entry.position.x === position.x && entry.position.y === position.y) return;
    entry.position = position;
    changed();
  },
  connect(id, index, destination, position) {
    const entry = findNode(id);
    const reply = entry?.choices[index];
    if (!reply) return draw();
    if (destination && findNode(destination)) {
      reply.next = destination;
      changed();
      selectNode(id, false, index);
    } else if (position) addNode(reply, position);
    else draw();
  },
  zoom(value) { byId('zoom-reset').textContent = `${Math.round(value * 100)}%`; },
});

function setStatus(message, error = false, action) {
  for (const id of ['status', 'node-status']) {
    const target = byId(id);
    target.textContent = message;
    target.classList.toggle('error', error);
    if (action) target.append(' ', button(action.label, action.run));
  }
}

function rememberDraft() {
  const write = drafts.write(dirty ? {
    text: previous, modified: Date.now(), name: title.value, id: selected.id, chosen, routeIndex,
    revision: server.draftRevision,
  } : null);
  draftWrite = write;
  write.then(ok => {
    if (!ok && dirty && write === draftWrite && !byId('status').classList.contains('error')) {
      setStatus('Recovery unavailable. Export before closing.', true);
    }
  });
  return write;
}

function status(message) {
  // Undo during an in-flight write may itself require another write.
  dirty = previous !== saved || Boolean(!message && server.writing);
  byId('version-history').hidden = server.revision == null;
  document.title = documentTitle() + ' · Grapho';
  byId('undo').disabled = !past.length;
  byId('redo').disabled = !future.length;
  setStatus(message || (dirty ? 'Unsaved changes' : 'Saved'));
  rememberDraft();
  if (!message) server.changed();
}

function snapshot() {
  return { text: previous, id: selected.id, chosen, routeIndex };
}

// One undo for a continuous burst of typing. Graph and structural edits stand alone.
function changed(upgrade = false) {
  if (upgrade) model.upgrade(data);
  const issues = model.checks(data);
  const text = serialize(issues);
  if (text === previous) return;
  const field = document.activeElement;
  const now = performance.now();
  const editing = field?.matches('textarea, input:not([type]), input[type="text"], input[type="number"]');
  if (!editing || !typing || typing.field !== field || now - typing.time > 1000) {
    past.push(snapshot());
    if (past.length > 100) past.shift();
  }
  typing = editing ? { field, time: now } : null;
  future.length = 0;
  previous = text;
  status();
  draw();
  renderChecks(issues);
}

function rewind(from, to) {
  if (!from.length) return;
  const field = document.activeElement;
  const conversation = nodeEditor.dataset.page === 'conversation';
  const metadataOpen = byId('metadata').open;
  to.push(snapshot());
  const point = from.pop();
  loadSnapshot(JSON.parse(point.text));
  previous = point.text;
  byId('entity-name').value = data.entity;
  selectNode(point.id, false, point.chosen, point.routeIndex);
  if (nodeEditor.open) {
    if (conversation) editConversation();
    else {
      renderEditor();
      byId('metadata').open = metadataOpen;
      const target = field.dataset?.index != null ?
        byId('choices').querySelector(`textarea[data-index="${field.dataset.index}"]`) :
        field.closest('#node-fields') ? field : byId('route').querySelector('textarea[aria-label="Player reply"]');
      (target || byId('node-title')).focus();
    }
  }
  status();
}

function install(entry, draft) {
  if (entry) loadSnapshot(entry);
  else {
    data = model.create();
    DialogueProfiles.apply(DialogueProfiles.inherit([...library.values()].map(item => item.body)));
    title.value = '';
    filename = '';
  }
  past.length = future.length = 0;
  const layout = DialogueGraph.layout(data);
  data.nodes.forEach(entry => { entry.position ??= layout.get(entry.id); });
  previous = serialize();
  if (!draft) saved = previous;
  byId('metadata').open = false;
  selectNode(draft?.id ?? data.start, false, draft?.chosen, draft?.routeIndex);
  if (draft) {
    server.restore(draft.revision);
    status();
  } else status(!entry ? 'New dialogue' : entry.body.draft ? 'Draft saved' : 'Saved');
  frameStart(Boolean(draft));
}

async function refreshLibrary() {
  const entries = await server.list();
  library.clear();
  libraryError = '';
  for (const {id, title, body} of entries) {
    if (id === server.id) continue;
    const source = {id, name: body.filename, title, body};
    try { source.data = model.inspect(body.data); }
    catch (error) { source.error = error.message; }
    library.set(id, source);
  }
  byId('scope').options[1].textContent = 'This Space · ' + (library.size + 1);
  if (search.open) renderSearch();
  return entries;
}

async function start() {
  try {
    const entry = await server.open();
    dialogueAppearance(server);
    // A damaged neighbour or a failed list must not block opening a document.
    try { await refreshLibrary(); }
    catch (error) { libraryError = error.message; }
    drafts = recoveryStore();
    install(entry);
    for (const control of [title, byId('exchange')]) control.disabled = false;
    for (const panel of document.querySelectorAll('[inert]')) panel.inert = false;
    offerRecovery();
    document.fonts.ready.then(draw);
    const hash = new URLSearchParams(location.hash.slice(1));
    if (hash.has('node') && findNode(hash.get('node'))) {
      const point = {id: hash.get('node')};
      for (const key of ['replyIndex', 'variantIndex', 'openingIndex', 'routeIndex']) {
        const value = Number(hash.get(key));
        if (hash.has(key) && Number.isSafeInteger(value) && value >= 0) point[key] = value;
      }
      history.replaceState(null, '', location.pathname);
      reveal(point);
    }
  } catch (error) {
    setStatus(error.message, true);
    const retry = button('Try again', () => location.reload());
    byId('status').append(' ', retry);
  }
}

async function navigate(url) {
  if (await server.flush() && !dirty) location.assign(url);
  else if (search.open) byId('coverage').textContent = byId('status').textContent;
}

function frameStart(restored) {
  const view = byId('viewport');
  graph.setZoom(1);
  if (!view.clientHeight || compact.matches || restored || data.nodes.length === 1) return centerSelected();
  // Keep the opening and its immediate neighbours readable on a tall graph.
  const bounds = graph.graph.getCellsBBox(graph.graph.getElements());
  const scale = Math.min((view.clientWidth - 68) / bounds.width, (view.clientHeight - 84) / bounds.height);
  if (scale >= .8) return graph.fit();
  const columns = Math.max(1, Math.floor((view.clientWidth + 40) / 335));
  const span = Math.min(bounds.width, (columns - 1) * (DialogueGraph.width + 110) + DialogueGraph.width);
  graph.setZoom(Math.min(1, (view.clientWidth - 56) / span));
  const half = view.clientHeight / graph.zoom / 2;
  const x = Math.min(bounds.x + bounds.width - span / 2, selected.position.x + span / 2);
  graph.center(Math.max(x, bounds.x + DialogueGraph.width / 2),
    Math.max(bounds.y + half - 40, selected.position.y + Math.min(half, DialogueGraph.height(selected) / 2)));
}

function centerSelected() {
  if (!byId('viewport').clientHeight) return;
  const half = byId('viewport').clientHeight / graph.zoom / 2;
  const dy = Math.min(DialogueGraph.height(selected) / 2, Math.max(50, half - 14));
  let y = selected.position.y + dy;
  if (!compact.matches) {
    const bounds = graph.graph.getCellsBBox(graph.graph.getElements());
    if (bounds?.height > 2 * half) {
      y = Math.max(bounds.y + half - 40, Math.min(y, bounds.y + bounds.height - half + 40));
    }
  }
  graph.center(selected.position.x + DialogueGraph.width / 2, y);
}

function selectNode(id, center = false, index, route = -1) {
  selected = findNode(id) || findNode(data.start) || data.nodes[0];
  chosen = index < 0 || selected.choices[index] ? index : undefined;
  routeIndex = route;
  typing = null;
  draw();
  renderChecks();
  if (center) {
    if (graph.overview) graph.setZoom(1);
    centerSelected();
  }
}

// Some keyboards resize the page, others shrink or pan just the visual viewport.
// Fit the dialog to the visible area and scroll only its body, never the graph.
const nodeBody = byId('node-body');
let editorFrame;
function scheduleEditorLayout() {
  if (!nodeEditor.open || editorFrame) return;
  editorFrame = requestAnimationFrame(() => {
    editorFrame = null;
    if (!nodeEditor.open) return;
    const view = window.visualViewport;
    const height = view?.height ?? innerHeight;
    nodeEditor.style.setProperty('--view-top', (view?.offsetTop ?? 0) + 'px');
    nodeEditor.style.setProperty('--view-height', height + 'px');
    nodeEditor.toggleAttribute('data-short', height < 260);

    // Let long replies scroll internally once the whole field can no longer fit.
    const body = nodeBody.getBoundingClientRect();
    const gap = Math.min(8, Math.max(0, (body.height - 44) / 2));
    const available = Math.max(44, body.height - 2 * gap);
    nodeBody.style.setProperty('--field-height', available + 'px');
    const field = document.activeElement;
    if (!nodeBody.contains(field) || !field.matches('input, textarea, select')) return;
    const row = field.closest('.choice')?.getBoundingClientRect();
    const bounds = row && row.height <= available ? row : field.getBoundingClientRect();
    if (bounds.bottom > body.bottom - gap) nodeBody.scrollTop += bounds.bottom - body.bottom + gap;
    else if (bounds.top < body.top + gap) nodeBody.scrollTop -= body.top + gap - bounds.top;
    if (field.tagName === 'TEXTAREA' && field.selectionStart === field.value.length) {
      field.scrollTop = field.scrollHeight;
    }
  });
}
window.visualViewport?.addEventListener('resize', scheduleEditorLayout);
window.visualViewport?.addEventListener('scroll', scheduleEditorLayout);
window.addEventListener('resize', scheduleEditorLayout);
// Crossing into the phone layout should keep the selected card reachable.
// Preserve a deliberate overview and ordinary panning inside either layout.
compact.addEventListener('change', () => requestAnimationFrame(() => {
  if (compact.matches && selected && !graph.fitted && !graph.overview) centerSelected();
}));
nodeBody.addEventListener('focusin', scheduleEditorLayout);
nodeBody.addEventListener('input', scheduleEditorLayout);
new ResizeObserver(scheduleEditorLayout).observe(nodeBody);

// Selection belongs to the graph. Only an explicit edit opens the writing surface.
function showPage(id, focus) {
  for (const page of ['node-fields', 'route', 'conversation']) byId(page).hidden = page !== id;
  nodeEditor.dataset.page = id;
  if (!nodeEditor.open) nodeEditor.showModal();
  nodeBody.scrollTop = 0;
  (focus || byId('node-title')).focus({ preventScroll: true });
  scheduleEditorLayout();
}

function editConversation() {
  byId('node-title').textContent = 'Conversation';
  byId('node-key').textContent = '';
  byId('entity-name').value = data.entity;
  byId('filename').value = exportName();
  profileLabel();
  byId('openings').textContent = `Opening rules${data.openings?.length ? ' · ' + data.openings.length : ''}`;
  showPage('conversation', byId('entity-name'));
}

function editNode(id, center = false, index, route = -1) {
  selectNode(id, center, index, route);
  renderEditor();
}

function writeNode(id) {
  editNode(id, true);
  byId('line').focus();
}

function closeEditor() {
  if (!nodeEditor.open) return;
  // Commit blur-based fields (node ID and reply ID) on Escape as well as Done.
  document.activeElement?.blur();
  nodeEditor.close();
  typing = null;
  byId('viewport').focus({ preventScroll: true });
  server.flush();
}

function nodeHeading() {
  byId('node-title').textContent = chosen === -2 ? 'Conversation' :
    selected.speaker?.trim() || data.entity.trim() || 'Unnamed speaker';
  byId('node-key').textContent = chosen === -2 ? '' : selected.id + (selected.id === data.start ? ' · Start' : '');
}

function renderEditor() {
  nodeHeading();
  byId('metadata').open = false;
  byId('node-id').value = selected.id;
  byId('speaker').value = selected.speaker ?? '';
  byId('speaker').placeholder = data.entity;
  byId('line').value = selected.text;
  byId('note').value = selected.note ?? '';
  byId('set-start').disabled = selected.id === data.start;
  byId('delete-node').disabled = data.nodes.length === 1;
  byId('variants').textContent = `Line variants${selected.variants?.length ? ' · ' + selected.variants.length : ''}`;
  byId('route').replaceChildren();
  if (chosen !== undefined) {
    DialogueBranches.render(byId('route'), data, selected, chosen, routeIndex, {
      library: [...library.values()].filter(item => item.body.profile.id === DialogueProfiles.current().id)
        .map(item => item.data).filter(Boolean),
      changed,
      route(index) { routeIndex = index; draw(); },
      find: openSearch,
      back() {
        const origin = chosen;
        if (origin === -2) {
          selectNode(selected.id);
          editConversation();
          byId('openings').focus();
          return;
        }
        editNode(selected.id);
        (origin === -1 ? byId('variants') : byId('choices').children[origin].querySelector('.reply-rules')).focus();
      },
      jump(id) { editNode(id, true); },
      newAnswer(index, route = -1) { addNode(answer(index, route)); },
      remove() {
        if (!confirm('Remove this reply and its outcomes? Connected nodes will stay in place.')) return;
        selected.choices.splice(chosen, 1);
        changed();
        editNode(selected.id);
      },
      duplicate() {
        const reply = structuredClone(selected.choices[chosen]);
        if (data.version === 2) reply.id = model.replyId(data);
        selected.choices.splice(chosen + 1, 0, reply);
        changed();
        editNode(selected.id, false, chosen + 1);
        focusReply();
      },
    });
    showPage('route');
  } else {
    renderChoices();
    showPage('node-fields');
  }
}

function button(label, action) {
  const element = document.createElement('button');
  element.type = 'button';
  element.textContent = label;
  element.addEventListener('click', action);
  return element;
}

function renderChoices() {
  const cards = selected.choices.map((reply, index) => {
    const card = document.createElement('div');
    card.className = 'choice';
    const text = document.createElement('textarea');
    text.rows = 1;
    text.setAttribute('aria-label', `Reply ${index + 1}`);
    text.value = reply.text;
    text.placeholder = 'Write a player reply…';
    text.title = 'Shift+Enter adds a reply. Ctrl+Enter follows this reply or creates a new line.';
    text.oninput = () => { reply.text = text.value; changed(); };
    text.dataset.index = index;
    const number = document.createElement('span');
    number.textContent = index + 1;
    number.setAttribute('aria-hidden', 'true');
    const destination = document.createElement('select');
    destination.setAttribute('aria-label', `Reply ${index + 1} default destination`);
    destination.title = reply.routes?.length ? 'Fallback if no alternate answer matches' : 'Default answer';
    destination.add(new Option('End conversation', ''));
    destination.add(new Option('+ New connected node…', ':add'));
    if (reply.next && !findNode(reply.next)) destination.add(new Option('Missing · ' + reply.next, reply.next));
    for (const entry of data.nodes) destination.add(new Option(entry.id, entry.id));
    destination.value = reply.next ?? '';
    const jump = button('', () => continueFrom(index));
    jump.className = 'icon-only follow-reply';
    function updateJump() {
      jump.disabled = !findNode(reply.next);
      jump.title = jump.disabled ? 'No connected node' : 'Go to ' + reply.next;
      jump.setAttribute('aria-label', jump.title);
    }
    updateJump();
    destination.onchange = () => {
      if (destination.value === ':add') return addNode(reply);
      reply.next = destination.value || null;
      updateJump();
      changed();
    };
    const rules = reply.when || reply.effects?.length || reply.routes?.length;
    const edit = button('Rules…', () => editNode(selected.id, false, index));
    edit.className = rules ? 'reply-rules configured' : 'reply-rules';
    edit.title = 'Edit reply, conditions, alternate answers and effects';
    edit.setAttribute('aria-label', `Edit reply ${index + 1} and rules`);
    card.append(number, text, destination, jump, edit);
    return card;
  });
  if (!cards.length) {
    const note = document.createElement('p');
    note.textContent = 'With no replies, this node ends the conversation.';
    cards.push(note);
  }
  byId('choices').replaceChildren(...cards);
}

function reveal({ id, replyIndex, routeIndex, openingIndex, variantIndex }) {
  const index = openingIndex != null ? -2 : variantIndex != null ? -1 : replyIndex;
  if (checks.open) checks.close();
  editNode(id, true, index, routeIndex ?? openingIndex ?? variantIndex);
  const target = index == null ? byId('line') :
    byId('route').querySelector('textarea[aria-label="Player reply"]') || byId('route').querySelector('.br-heading button');
  const path = byId('route').querySelector('details[data-route][open] summary');
  (path ?? target)?.focus();
}

function renderChecks(issues = model.checks(data)) {
  const invalid = issues.some(issue => issue.error);
  for (const id of ['preview', 'node-play']) {
    byId(id).disabled = invalid;
    byId(id).title = invalid ? 'Resolve errors in Checks to play' : 'Play dialogue';
  }
  for (const id of ['check-count', 'node-checks']) {
    byId(id).textContent = issues.length ? `Checks · ${issues.length}` : 'Checks';
    byId(id).classList.toggle('error', invalid);
  }
  byId('node-checks').hidden = !issues.length;
  const items = issues.map(issue => {
    const item = document.createElement('li');
    item.className = issue.error ? 'error' : '';
    if (issue.id || issue.openingIndex != null) item.append(button(issue.message, () => reveal(issue)));
    else if (issue.field === 'entity') {
      item.append(button(issue.message, () => { checks.close(); editConversation(); }));
    } else item.textContent = issue.message;
    return item;
  });
  if (!items.length) {
    const item = document.createElement('li');
    item.textContent = 'No issues found.';
    items.push(item);
  }
  byId('issues').replaceChildren(...items);
}

function answer(index, route) {
  const reply = selected.choices[index];
  return route >= 0 ? reply.routes?.[route] : reply;
}

function focusReply() {
  byId('route').querySelector('textarea[aria-label="Player reply"]')?.focus();
}

function continueFrom(index, route = -1) {
  const path = answer(index, route);
  if (!path) return;
  if (!path.next) return addNode(path);
  if (findNode(path.next)) {
    writeNode(path.next);
  } else setStatus('Choose a valid destination for this reply.', true);
}

function addNode(path, point) {
  const position = point ?? { x: selected.position.x + DialogueGraph.width + 66, y: selected.position.y };
  if (!point) {
    while (data.nodes.some(entry => Math.abs(entry.position.x - position.x) < DialogueGraph.width + 24
      && position.y < entry.position.y + DialogueGraph.height(entry) + 24
      && position.y + DialogueGraph.height({ choices: [] }) + 24 > entry.position.y)) position.y += 50;
  }
  const entry = model.addNode(data, position);
  if (path) path.next = entry.id;
  typing = null;
  changed();
  writeNode(entry.id);
}

function deleteNode(shortcut = false) {
  if (!selected) return;
  if (data.nodes.length < 2) {
    setStatus('A dialogue needs at least one node.');
    return;
  }
  const warning = selected.story_opening ? 'Story scripts may still address this ID. ' : '';
  if ((!shortcut || warning) && !confirm(`${warning}Delete “${selected.id}”? Incoming paths will end and its opening rules will be removed.`)) return;
  closeEditor();
  model.removeNode(data, selected);
  changed();
  selectNode(data.start, true);
}

function openSearch(value = '', browse = false) {
  byId('query').value = value;
  search.showModal();
  if (!browse || byId('scope').selectedIndex !== 0) byId('query').focus();
  renderSearch();
  byId('matches').scrollTop = 0;
}

function renderSearch() {
  const query = byId('query').value.trim().toLowerCase().replaceAll('_', ' ');
  const groups = new Map([['Checks', []], ['Changes', []], ['Dialogue', []]]);
  const sources = [{ name: title.value || model.filename(data), data }];
  const scope = byId('scope').selectedIndex;
  if (scope > 0) {
    for (const other of library.values()) {
      if (other.data) sources.push(other);
    }
  }
  const skipped = scope > 0 && [...library.values()].filter(item => item.error).length;
  byId('coverage').textContent = scope > 0 && libraryError ? libraryError :
    skipped ? skipped + ' unreadable files skipped.' : '';
  const host = byId('matches');
  host.replaceChildren();
  if (!query) {
    // Let phone users jump by line, even in a very dense fitted graph.
    if (scope === 0 && graph.touch.matches) {
      for (const node of data.nodes) {
        const row = button('', () => {
          search.close();
          editNode(node.id, true);
        });
        const id = document.createElement('small');
        id.textContent = node.id;
        const line = document.createElement('span');
        line.textContent = node.text.trim() || 'Untitled line';
        row.append(id, line);
        host.append(row);
      }
    }
    return;
  }
  for (const source of sources) {
    const doc = source.data;
    const match = (kind, point, value, label) => {
      if (value == null) return;
      const string = typeof value === 'string' ? value : JSON.stringify(value);
      if (!string.toLowerCase().replaceAll('_', ' ').includes(query)) return;
      const path = [source.name, point.id, label].filter(Boolean).join(' · ');
      const line = button('', async () => {
        if (doc !== data) {
          const params = new URLSearchParams({ ...point, node: point.id });
          return navigate('/doc/' + source.id + '#' + params);
        }
        search.close();
        reveal(point);
      });
      const heading = document.createElement('small');
      heading.textContent = path;
      line.append(heading, typeof value === 'string' ? value : String(value.type ?? 'Unknown rule').replaceAll('_', ' ') + ' · ' +
        Object.entries(value).filter(([k]) => k !== 'type').map(([,v]) => v).join(' '));
      groups.get(kind).push(line);
    };
    function rules(target, point, label) {
      function visit(group) {
        if (!group) return;
        if (group.all || group.any) (group.all || group.any).forEach(visit);
        else match('Checks', point, group, label);
      }
      visit(target.when);
      target.effects?.forEach(effect => match('Changes', point, effect, label));
    }
    doc.openings?.forEach((opening, openingIndex) => {
      const point = { id: opening.next, openingIndex };
      rules(opening, point, `Opening ${openingIndex + 1}`);
      match('Dialogue', point, opening.next, `Opening ${openingIndex + 1}`);
    });
    for (const node of doc.nodes) {
      const id = node.id;
      match('Dialogue', {id}, [node.speaker || doc.entity, id, node.text, node.note].filter(Boolean).join(' · '), '');
      node.variants?.forEach((variant, variantIndex) => {
        const label = `Variant ${variantIndex + 1}`;
        rules(variant, {id, variantIndex}, label);
        match('Dialogue', {id, variantIndex}, variant.text, label);
      });
      node.choices.forEach((reply, replyIndex) => {
        const point = { id, replyIndex }, label = `Reply ${replyIndex + 1}`;
        match('Dialogue', point, [reply.text, reply.id, reply.next].filter(Boolean).join(' · '), label);
        rules(reply, point, label);
        reply.routes?.forEach((route, routeIndex) => {
          const title = `${label} · Answer ${routeIndex + 1}`;
          rules(route, { ...point, routeIndex }, title);
          match('Dialogue', { ...point, routeIndex }, route.next, title);
        });
      });
    }
  }
  for (const [label, rows] of groups) {
    if (!rows.length) continue;
    const heading = document.createElement('h3');
    heading.textContent = `${label} · ${rows.length}`;
    host.append(heading, ...rows);
  }
  if (!host.children.length) host.textContent = 'No matches.';
}

byId('find').onclick = () => openSearch('', graph.touch.matches);
byId('close-search').onclick = () => search.close();
byId('query').oninput = byId('scope').onchange = renderSearch;
function profileLabel() {
  byId('profile-name').textContent = DialogueProfiles.name();
  byId('reset-profile').hidden = DialogueProfiles.current() === 'generic';
}

function changeProfile(profile) {
  DialogueProfiles.apply(profile);
  profileLabel();
  changed();
}

byId('choose-profile').onclick = () => byId('profile-input').click();
byId('reset-profile').onclick = () => changeProfile('generic');
byId('profile-input').onchange = async event => {
  const file = event.target.files[0];
  event.target.value = '';
  if (!file) return;
  try { changeProfile(await DialogueProfiles.read(file)); }
  catch (error) { setStatus(error.message, true); }
};

title.oninput = () => changed();
title.onkeydown = event => {
  if (event.key === 'Enter') {
    event.preventDefault();
    title.blur();
    server.flush();
  }
};
byId('filename').onchange = event => {
  try {
    const name = DialogueExchange.filename(event.target.value.trim());
    if ([...library.values()].some(entry => filenameKey(entry.name) === filenameKey(name))) {
      throw Error('A dialogue in this Space already uses that filename.');
    }
    filename = name;
    changed();
  } catch (error) { setStatus(error.message, true); }
  event.target.value = exportName();
};

function save(download = false) {
  if (download) return exportFile();
  if (server.revision == null && !dirty) {
    saved = null;
    status();
  }
  return server.flush(true);
}

function showFiles() {
  byId('export-name').textContent = exportName();
  byId('export-status').textContent = byId('import-summary').textContent = '';
  byId('confirm-import').hidden = byId('open-imported').hidden = true;
  filesDialog.showModal();
}

function exportFile() {
  try {
    const name = DialogueExchange.download(JSON.parse(previous).body);
    const message = 'Download requested · ' + name;
    if (filesDialog.open) byId('export-status').textContent = message;
    else if (!dirty) setStatus(message);
  } catch (error) {
    if (filesDialog.open) byId('export-status').textContent = error.message;
    else setStatus(error.message, true);
  }
}

byId('export-space').onclick = async event => {
  const control = event.currentTarget;
  control.disabled = true;
  const message = byId('export-status');
  try {
    message.textContent = 'Preparing archive…';
    if (!await server.flush() || dirty) throw Error(byId('status').textContent);
    const entries = await refreshLibrary();
    const bodies = entries.map(entry => entry.body);
    const name = DialogueExchange.downloadAll(bodies);
    message.textContent = 'Download requested · ' + name + (bodies.some(body => body.draft) ? '. Drafts are in drafts/.' : '');
  } catch (error) { message.textContent = error.message; }
  finally { control.disabled = false; }
};

const summary = byId('import-summary');
const confirmImport = byId('confirm-import');
let batch = [];

function setImporting(value) {
  importing = value;
  for (const id of ['close-files', 'import-files', 'import-folder', 'confirm-import', 'export-space']) byId(id).disabled = value;
}

async function prepareImport(input) {
  const files = Array.from(input).filter(file => /\.(json|dialogue-?draft)$/i.test(file.name));
  if (!files.length || importing) return;
  if (!filesDialog.open) showFiles();
  setImporting(true);
  confirmImport.hidden = byId('open-imported').hidden = true;
  summary.textContent = 'Checking files…';
  try {
    const bodies = await DialogueExchange.read(files, DialogueProfiles.current());
    const entries = await refreshLibrary();
    const taken = new Set(entries.map(entry => filenameKey(entry.body.filename)));
    if (dirty) taken.add(filenameKey(exportName()));
    batch = bodies.filter(body => !taken.has(filenameKey(body.filename)));
    const skipped = bodies.length - batch.length;
    const label = batch.length === 1 ? batch[0].filename : batch.length + ' dialogues';
    const count = batch.filter(body => body.draft).length;
    const profiles = new Set(batch.map(body => body.profile.name || 'Generic'));
    summary.textContent = [
      batch.length ? 'Ready to import ' + label + '.' : '',
      profiles.size ? 'Game profile · ' + [...profiles].join(', ') + '.' : '',
      count ? 'Drafts · ' + count + '.' : '',
      skipped ? skipped + (skipped === 1 ? ' existing filename skipped.' : ' existing filenames skipped.') : '',
    ].join(' ').trim();
    confirmImport.hidden = !batch.length;
  } catch (error) { summary.textContent = error.message; }
  finally { setImporting(false); }
}

confirmImport.onclick = async () => {
  if (!batch.length || importing) return;
  setImporting(true);
  let count = 0;
  try {
    if (!await server.flush() || dirty) throw Error(byId('status').textContent);
    for (const body of batch) {
      summary.textContent = 'Importing ' + (count + 1) + ' of ' + batch.length + ' · ' + body.filename;
      const title = body.data.entity.trim() || body.filename.slice(0, -5);
      const entry = await server.create(GraphoHost.uuid(), {title, body});
      library.set(entry.id, {id: entry.id, title, name: body.filename, body, data: body.data});
      count++;
      if (batch.length === 1) {
        location.assign('/doc/' + entry.id);
        return;
      }
    }
    summary.textContent = 'Imported ' + count + ' dialogues.';
  } catch (error) {
    summary.textContent = 'Imported ' + count + ' of ' + batch.length + '. ' + error.message +
      ' Select the same files again to skip dialogues already imported.';
  } finally {
    byId('scope').options[1].textContent = 'This Space · ' + (library.size + 1);
    setImporting(false);
    confirmImport.hidden = true;
    const link = byId('open-imported');
    link.hidden = !count;
    link.href = server.library();
    link.textContent = 'View in library';
    batch = [];
  }
};

byId('exchange').onclick = showFiles;
byId('close-files').onclick = () => filesDialog.close();
filesDialog.oncancel = event => { if (importing) event.preventDefault(); };
byId('export-file').onclick = exportFile;
byId('import-files').onclick = () => byId('file-input').click();
byId('import-folder').onclick = () => byId('folder').click();
for (const id of ['file-input', 'folder']) {
  byId(id).onchange = event => {
    prepareImport(event.target.files);
    event.target.value = '';
  };
}
byId('all-dialogues').onclick = () => navigate(server.library());
byId('version-history').onclick = server.showHistory;
byId('add-node').onclick = () => addNode();
byId('dialogue-settings').onclick = editConversation;
byId('write-start').onclick = () => writeNode(data.start);
byId('node-done').onclick = byId('close-node').onclick = closeEditor;
nodeEditor.oncancel = event => {
  event.preventDefault();
  closeEditor();
};
byId('delete-node').onclick = () => deleteNode();
byId('entity-name').oninput = event => { data.entity = event.target.value; changed(); };
byId('node-id').onchange = event => {
  try {
    const id = event.target.value.trim();
    if (selected.story_opening && id !== selected.id && !confirm('Story scripts may still address this ID. Rename this node?')) {
      event.target.value = selected.id;
      return;
    }
    model.renameNode(data, selected, id);
    changed();
    event.target.value = selected.id;
    nodeHeading();
    renderChoices();
  } catch (error) {
    event.target.value = selected.id;
    setStatus(error.message, true);
  }
};
for (const key of ['speaker','note']) {
  byId(key).oninput = event => {
    if (event.target.value) selected[key] = event.target.value;
    else delete selected[key];
    nodeHeading();
    changed(key === 'note');
  };
}
byId('line').oninput = event => { selected.text = event.target.value; changed(); };
byId('set-start').onclick = () => {
  data.start = selected.id;
  changed();
  nodeHeading();
  byId('set-start').disabled = true;
};
byId('openings').onclick = () => editNode(selected.id, false, -2);
byId('variants').onclick = () => editNode(selected.id, false, -1);
byId('add-choice').onclick = () => {
  const reply = {text: '', next: null};
  if (data.version === 2) reply.id = model.replyId(data);
  selected.choices.push(reply);
  typing = null;
  changed();
  renderChoices();
  byId('choices').lastElementChild.querySelector('textarea').focus();
};
byId('layout').onclick = () => {
  const positions = DialogueGraph.layout(data);
  data.nodes.forEach(entry => { entry.position = positions.get(entry.id); });
  changed();
  graph.fit();
};
byId('zoom-out').onclick = () => graph.setZoom(graph.zoom / 1.2);
byId('zoom-reset').onclick = () => {
  graph.setZoom(1);
  if (compact.matches) centerSelected();
};
byId('zoom-in').onclick = () => graph.setZoom(graph.zoom * 1.2);
byId('fit').onclick = () => graph.fit();
byId('preview').onclick = byId('node-play').onclick = () =>
  DialogueSimulation.open(preview, data, selected, exportName(), server.id);
byId('undo').onclick = () => rewind(past,future);
byId('redo').onclick = () => rewind(future,past);
byId('check-count').onclick = byId('node-checks').onclick = () => checks.showModal();
byId('close-checks').onclick = () => checks.close();
byId('recover').onclick = async () => {
  if (!recovery || !await server.flush() || dirty) return;
  const draft = recovery;
  install(JSON.parse(draft.text), draft);
  // Only release the older copy once the restored data has another home.
  if (await draftWrite) await drafts.remove(draft);
  offerRecovery();
};
byId('discard').onclick = async () => {
  if (!recovery || !confirm('Discard the saved local draft?')) return;
  if (!await drafts.remove(recovery)) setStatus('Could not discard draft.', true);
  offerRecovery();
};

window.addEventListener('pagehide', () => { if (data) rememberDraft(); });
window.addEventListener('beforeunload', event => {
  if (dirty || importing) { event.preventDefault(); event.returnValue = true; }
});
window.addEventListener('dragover', (event) => {
  if (event.dataTransfer.types.includes('Files')) event.preventDefault();
});
window.addEventListener('drop', async (event) => {
  if (!event.dataTransfer.types.includes('Files')) return;
  event.preventDefault();
  if (!data || document.querySelector('dialog[open]')) return;
  prepareImport(event.dataTransfer.files);
});
window.addEventListener('keydown', event => {
  if (event.isComposing || event.altKey) return;
  const cmd = event.ctrlKey || event.metaKey, key = event.key.toLowerCase();
  if (!data || document.querySelector('dialog[open]:not(#node-editor)')) {
    if (cmd && ['s','f'].includes(key)) event.preventDefault();
    return;
  }
  if (cmd && ['z','y','s','f'].includes(key)) {
    if (key === 'z' && event.target === byId('node-id')) return;
    event.preventDefault();
    if (key === 's') {
      if (event.target.matches('#node-id, #filename, #route details input')) event.target.blur();
      save(event.shiftKey);
    } else if (key === 'f') openSearch();
    else byId(key === 'z' && !event.shiftKey ? 'undo' : 'redo').click();
    return;
  }
  if (event.repeat) return;
  if (key === 'enter' && event.shiftKey && !cmd && event.target.matches('#line, #choices textarea')) {
    event.preventDefault();
    byId('add-choice').click();
    return;
  }
  if (key === 'enter' && cmd && event.target.matches('#choices textarea, #route textarea[aria-label="Player reply"]')) {
    event.preventDefault();
    if (event.target.dataset.index != null) continueFrom(Number(event.target.dataset.index));
    else continueFrom(chosen, routeIndex);
    return;
  }
  if (cmd) return;
  if (key === 'enter' && event.target === byId('viewport')) {
    event.preventDefault();
    editNode(selected.id);
  }
  if (key === 'enter' && event.target === byId('node-title') && !byId('node-fields').hidden) {
    event.preventDefault();
    byId('line').focus();
  }
  const nodeFocused = event.target === byId('viewport') ||
    (event.target === byId('node-title') && !byId('node-fields').hidden);
  const editing = event.target.closest?.('input, textarea, select, [contenteditable]');
  if (key === 'delete' && chosen === undefined && (nodeFocused || (!nodeEditor.open && !editing))) {
    event.preventDefault();
    deleteNode(nodeFocused);
  }
  if (key === 'n' && !editing && !nodeEditor.open) { event.preventDefault(); addNode(); }
});

let recoveryScan = 0;
async function offerRecovery() {
  const scan = ++recoveryScan;
  showRecovery(drafts.local());
  const backups = await drafts.backups();
  if (scan === recoveryScan && backups.length) showRecovery([...drafts.local(), ...backups]);
}

function showRecovery(candidates) {
  recovery = null;
  for (const draft of candidates) {
    try {
      const {body} = JSON.parse(draft.text);
      model.inspect(body.data);
      DialogueProfiles.validate(body.profile);
      DialogueExchange.filename(body.filename);
      if (!recovery || draft.modified > recovery.modified) recovery = draft;
    } catch { /* A damaged draft must not hide an older one. */ }
  }
  byId('recovery').hidden = !recovery;
  if (recovery) {
    const name = byId('draft-name');
    name.textContent = 'Unsaved draft · ' + (recovery.name || 'New dialogue');
    name.title = name.textContent;
  }
}

start();
