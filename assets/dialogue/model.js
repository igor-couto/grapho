'use strict';

const DialogueModel = (() => {
  const idPattern = /^[a-z0-9]+(?:[_-][a-z0-9]+)*$/;
  const node = (id, position) => ({ id, text: '', choices: [], position });

  function create() {
    return { version: 1, entity: '', start: 'greeting', nodes: [node('greeting', { x: 0, y: 0 })] };
  }

  const replyIds = (data) => new Set(data.nodes.flatMap((entry) => entry.choices.map((reply) => reply.id)));

  // Keep the stable reply key independent of its row, destination and wording.
  function replyId(data, used = replyIds(data)) {
    let id;
    do {
      id = 'reply-' + Array.from(crypto.getRandomValues(new Uint32Array(2)), (n) => n.toString(16).padStart(8, '0')).join('');
    } while (used.has(id));
    used.add(id);
    return id;
  }

  function upgrade(data) {
    data.version = 2;
    const used = replyIds(data);
    for (const entry of data.nodes) {
      for (const reply of entry.choices) reply.id ??= replyId(data, used);
    }
    return data;
  }

  // A file can contain unfinished writing. Refuse shapes that the editor
  // cannot safely edit, then let Checks identify missing references and values.
  function records(value, field) {
    if (value === undefined) return [];
    if (!Array.isArray(value) || value.some((v) => !v || typeof v !== 'object' || Array.isArray(v))) {
      throw new Error(`Expected a list of objects for ${field}.`);
    }
    return value;
  }

  function checkGroup(group, depth = 1) {
    if (group === undefined) return;
    const terms = group?.all !== undefined ? group.all : group?.any;
    if (depth > 2 || !Array.isArray(terms)) throw new Error('Expected an all/any condition group with at most two levels.');
    for (const term of records(terms, 'conditions')) {
      if ('all' in term || 'any' in term) checkGroup(term, depth + 1);
    }
  }

  function checkPath(path, allowEnd) {
    if (!(allowEnd && path.next === null) && typeof path.next !== 'string') throw new Error('Invalid dialogue destination.');
    checkGroup(path.when);
    records(path.effects, 'effects');
  }

  const needsV2 = (data) => data.openings !== undefined || data.nodes.some((entry) =>
    entry.variants !== undefined || entry.choices.some((r) =>
      r.when !== undefined || r.routes !== undefined || r.effects !== undefined));

  function parse(source) {
    return inspect(JSON.parse(source.replace(/^\uFEFF/, '')));
  }

  function inspect(data) {
    if (data?.version !== 1 && data?.version !== 2) throw new Error('Expected a version 1 or 2 dialogue file.');
    if (typeof data.entity !== 'string' || typeof data.start !== 'string' || !Array.isArray(data.nodes) || !data.nodes.length) {
      throw new Error('The file needs an entity name, a start ID, and at least one node.');
    }
    for (const opening of records(data.openings, 'openings')) checkPath(opening, false);
    const ids = new Set();
    for (const entry of data.nodes) {
      if (typeof entry?.id !== 'string' || !idPattern.test(entry.id) || ids.has(entry.id)) {
        throw new Error('Every node needs a unique lowercase ID.');
      }
      ids.add(entry.id);
      if (typeof entry.text !== 'string' || (entry.speaker !== undefined && typeof entry.speaker !== 'string') || !Array.isArray(entry.choices)) {
        throw new Error(`Invalid dialogue or replies in “${entry.id}”.`);
      }
      if (entry.note !== undefined && typeof entry.note !== 'string') throw new Error(`Invalid note in “${entry.id}”.`);
      if (entry.story_opening !== undefined && typeof entry.story_opening !== 'boolean') {
        throw new Error(`Expected true or false for story_opening in “${entry.id}”.`);
      }
      for (const variant of records(entry.variants, 'variants')) {
        if (typeof variant.text !== 'string') throw new Error(`Invalid variant in “${entry.id}”.`);
        checkGroup(variant.when);
      }
      for (const reply of entry.choices) {
        if (typeof reply?.text !== 'string' || (reply.next !== null && typeof reply.next !== 'string')) {
          throw new Error(`Every reply in “${entry.id}” needs text and a destination or an ending.`);
        }
        checkPath(reply, true);
        for (const route of records(reply.routes, 'alternate answers')) checkPath(route, true);
      }
      if (!Number.isFinite(entry.position?.x) || !Number.isFinite(entry.position?.y)) delete entry.position;
    }
    if (data.version === 1 && needsV2(data)) throw new Error('Conditional dialogue requires version 2.');
    return data;
  }

  function roots(data) {
    return [...new Set([data.start, ...data.nodes.filter((n) => n.story_opening === true).map((n) => n.id),
      ...(data.openings ?? []).map((opening) => opening.next)])];
  }

  // Include alternate destinations everywhere the editor walks the graph.
  function paths(entry) {
    return entry.choices.flatMap((r) => [r, ...(r.routes ?? [])]);
  }

  function reachable(starts, neighbours) {
    const seen = new Set(starts);
    for (const id of seen) {
      for (const next of neighbours.get(id)) seen.add(next);
    }
    return seen;
  }

  function checks(data) {
    const issues = [];
    const add = (message, id = null, error = true, replyIndex, routeIndex) =>
      issues.push({ message, id, error, replyIndex, routeIndex });
    const byId = new Map(data.nodes.map((entry) => [entry.id, entry]));
    if (data.version === 2) issues.push(...DialogueRules.validate(data));
    else if (data.version !== 1 || needsV2(data)) add('Conditional dialogue requires version 2.');
    if (!data.entity.trim()) issues.push({ message: 'Give this entity a name.', field: 'entity', error: true });
    if (!byId.has(data.start)) add('Set a start node.');
    if (byId.size !== data.nodes.length) add('Every node needs a distinct ID.');
    (data.openings ?? []).forEach((opening, openingIndex) => {
      if (!byId.has(opening.next)) issues.push({
        message: `Opening ${openingIndex + 1} points to a missing node.`, id: null, error: true, openingIndex,
      });
    });
    // Work backwards from all endings too. A loop with no exit can hide
    // behind a single reply even when the ordinary opening ends cleanly.
    const forward = new Map(), reverse = new Map(), endings = [];
    for (const id of byId.keys()) {
      forward.set(id, []);
      reverse.set(id, []);
    }
    for (const entry of data.nodes) {
      if (!entry.choices.length) endings.push(entry.id);
      for (const path of paths(entry)) {
        if (path.next === null) endings.push(entry.id);
        if (!byId.has(path.next)) continue;
        forward.get(entry.id).push(path.next);
        reverse.get(path.next).push(entry.id);
      }
    }
    const reached = reachable(roots(data).filter((id) => byId.has(id)), forward);
    const canEnd = reachable(endings, reverse);
    for (const entry of data.nodes) {
      if (!idPattern.test(entry.id)) add('Use a lowercase node ID with no spaces.', entry.id);
      if (!entry.text.trim()) add(`${entry.id} needs dialogue.`, entry.id);
      if (byId.has(data.start) && !reached.has(entry.id)) add(`${entry.id} is unreachable from any opening.`, entry.id, false);
      if (reached.has(entry.id) && !canEnd.has(entry.id)) add(`${entry.id} has no reachable ending.`, entry.id, false);
      if (entry.choices.length && entry.choices.every((r) => r.when)) {
        add(`${entry.id} has only conditional replies. The player may have to end the conversation.`, entry.id, false);
      }
      entry.choices.forEach((reply, index) => {
        const label = `${entry.id}, reply ${index + 1}`;
        if (!reply.text.trim()) add(`${label} needs text.`, entry.id, true, index);
        if (reply.next !== null && !byId.has(reply.next)) add(`${label} points to a missing node.`, entry.id, true, index);
        (reply.routes ?? []).forEach((route, routeIndex) => {
          if (route.next !== null && !byId.has(route.next)) {
            add(`${label}, route ${routeIndex + 1} points to a missing node.`, entry.id, true, index, routeIndex);
          }
        });
      });
    }
    return issues;
  }

  function addNode(data, position) {
    const ids = new Set(data.nodes.map((entry) => entry.id));
    let number = 1;
    while (ids.has(`node-${number}`)) number += 1;
    const entry = node(`node-${number}`, position);
    data.nodes.push(entry);
    return entry;
  }

  function renameNode(data, entry, id) {
    if (!idPattern.test(id)) throw new Error('Use lowercase letters, numbers, hyphens or underscores.');
    if (data.nodes.some((other) => other !== entry && other.id === id)) throw new Error('A node already uses this ID.');
    const previous = entry.id;
    entry.id = id;
    if (data.start === previous) data.start = id;
    for (const opening of data.openings ?? []) if (opening.next === previous) opening.next = id;
    for (const other of data.nodes) {
      for (const path of paths(other)) if (path.next === previous) path.next = id;
    }
  }

  function removeNode(data, entry) {
    const index = data.nodes.indexOf(entry);
    if (index < 0 || data.nodes.length === 1) return;
    data.nodes.splice(index, 1);
    if (data.start === entry.id) data.start = data.nodes[0].id;
    if (data.openings) data.openings = data.openings.filter((opening) => opening.next !== entry.id);
    for (const other of data.nodes) {
      for (const path of paths(other)) if (path.next === entry.id) path.next = null;
    }
  }

  function filename(data) {
    const slug = data.entity.normalize('NFKD').replace(/\p{M}/gu, '').toLowerCase()
      .replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
    return `${slug || 'dialogue'}.json`;
  }

  function serialize(data) {
    return JSON.stringify(data, null, 2) + '\n';
  }

  return { create, parse, inspect, checks, addNode, renameNode, removeNode, filename, serialize, upgrade, replyId, paths, roots };
})();
