'use strict';

// Playback owns its state. Only explicitly named test scenarios are saved.
const DialogueSimulation = (() => {
  const catalog = DialogueCatalog;
  const rules = DialogueRules;
  const paths = new Map();
  const sessionPresets = new Map();
  const trust = {neutral: 'Neutral', distrust: 'Distrust', friend: 'Friend'};
  const questState = {inactive: 'Inactive', active: 'Active', completed: 'Completed'};
  const read = (map, key, fallback) => map && Object.hasOwn(map, key) ? map[key] : fallback;

  function element(tag, text = '', id = '') {
    const el = document.createElement(tag);
    if (id) el.id = id;
    el.textContent = text;
    return el;
  }

  function button(text, fn, id) {
    const el = element('button', text, id);
    el.type = 'button';
    el.onclick = fn;
    return el;
  }

  function row(...children) {
    const el = element('div');
    el.className = 'sim-row';
    el.append(...children);
    return el;
  }

  function label(title, input) {
    const el = element('label', title);
    if (input.type === 'checkbox') {
      el.className = 'sim-flag';
      el.prepend(input);
    } else el.append(input);
    return el;
  }

  function select(title, values, key, change) {
    const el = element('select');
    el.setAttribute('aria-label', title);
    for (const [k, text] of Object.entries(values)) el.add(new Option(text, k, false, k === key));
    el.onchange = () => change(el.value);
    return el;
  }

  // Collect just the controls needed to exercise this conversation, including
  // state written by another node. Keep actor memories separate from world facts.
  function references(data) {
    const refs = {
      attributes: new Set(), traits: new Set(), items: new Set(), locations: new Set(),
      memories: new Map(), facts: new Set(), secrets: new Set(), quests: new Set(),
    };
    function visit(test) {
      if (!test) return;
      if (test.all || test.any) return (test.all || test.any).forEach(visit);
      switch (test.type) {
        case 'attribute': refs.attributes.add(test.attribute); break;
        case 'trait': refs.traits.add(test.trait); break;
        case 'time': refs.time = true; break;
        case 'location': refs.locations.add(test.location); break;
        case 'item_count': refs.items.add(test.item); break;
        case 'relationship': refs.trust = true; break;
        case 'memory': case 'remember':
          if (!refs.memories.has(test.owner)) refs.memories.set(test.owner, new Set());
          refs.memories.get(test.owner).add(test.key);
          break;
        case 'secret': case 'reveal': refs.secrets.add(test.key); break;
        case 'fact': case 'discover': refs.facts.add(test.key); break;
        case 'quest': case 'start_quest': case 'complete_quest': refs.quests.add(test.quest); break;
      }
    }
    for (const opening of data.openings || []) visit(opening.when);
    for (const node of data.nodes) {
      for (const variant of node.variants || []) visit(variant.when);
      for (const reply of node.choices) {
        for (const path of [reply, ...(reply.routes || [])]) {
          visit(path.when);
          (path.effects || []).forEach(visit);
        }
      }
    }
    for (const [name, modifiers] of Object.entries(catalog.modifiers)) {
      for (const [period, changes] of Object.entries(modifiers)) {
        if (!Object.keys(changes).some(key => refs.attributes.has(key))) continue;
        refs.traits.add(name);
        if (period === 'night' || period === 'day') refs.time = true;
        if (period === 'rain' || period === 'dry') refs.weather = true;
      }
    }
    return refs;
  }

  // Only base scores are constrained. A temporary modifier can take the
  // effective score beyond those limits.
  function context(state) {
    const attributes = {...state.base};
    const night = state.time >= '18:00' || state.time < '06:00';
    const periods = ['always', night ? 'night' : 'day', state.rain ? 'rain' : 'dry'];
    const bonuses = {};
    for (const trait of state.traits) {
      for (const period of periods) {
        for (const [key, delta] of Object.entries(catalog.modifiers[trait]?.[period] || {})) {
          attributes[key] += delta;
          (bonuses[key] ??= []).push(trait + ' ' + (delta > 0 ? '+' : '') + delta);
        }
      }
    }
    return {...state, attributes, bonuses};
  }

  function open(dialog, data, selected, filename, documentId) {
    const nodes = new Map(data.nodes.map(n => [n.id, n]));
    const refs = references(data);
    const file = (filename || '').split(/[\\/]/).pop().replace(/\.json$/i, '');
    const profile = DialogueProfiles.current();
    const simulation = profile.simulation || {};
    const key = 'grapho.dialogue.simulation.1.' + (profile.id || 'generic') + '.' + documentId;
    const byName = Object.keys(catalog.actors).find(k => catalog.actors[k] === data.entity);
    const speaker = Object.hasOwn(catalog.actors, file) ? file : byName || (DialogueProfiles.id(file) ? file : 'preview');
    const actors = {...catalog.actors, [speaker]: data.entity};
    for (const owner of refs.memories.keys()) {
      if (owner !== 'speaker' && !Object.hasOwn(actors, owner)) actors[owner] = owner;
    }
    const locations = {'': 'Other location', ...catalog.locations};
    for (const id of refs.locations) if (!Object.hasOwn(locations, id)) locations[id] = id;
    const presets = {usual: 'First meeting'};
    if (refs.trust) presets.wary = 'Distrustful';
    const scenarios = new Map();
    for (const [i, entry] of (simulation.presets || []).entries()) {
      if ((entry.time && refs.time) || refs.locations.has(entry.location) ||
        Object.keys(entry.items || {}).some(id => refs.items.has(id)) ||
        Object.keys(entry.quests || {}).some(id => refs.quests.has(id)) ||
        ['traits', 'facts', 'secrets'].some(k => entry[k]?.some(id => refs[k].has(id))) ||
        entry.memories?.some(id => [...refs.memories.values()].some(keys => keys.has(id)))) {
        presets['profile:' + i] = entry.name;
        scenarios.set('profile:' + i, entry);
      }
    }
    let saved = sessionPresets.get(key) || new Map();
    if (!sessionPresets.has(key)) {
      try { saved = new Map(JSON.parse(localStorage.getItem(key) || '[]')); }
      catch { /* Persistent storage can be disabled. */ }
    }
    const entries = {'': 'Automatic opening'};
    for (const n of data.nodes) entries[n.id] = (n.story_opening ? 'Story · ' : 'Start at ') + n.id;
    let origin = selected && selected.id !== data.start ? selected.id : '';
    let preset = 'usual';
    let state, current, journey, last = [], atOpening;

    function startingState() {
      const base = Object.fromEntries([...new Set([...catalog.attributes, ...refs.attributes])].map(a => [a, simulation.base ?? 3]));
      if (preset.startsWith('user:')) {
        const state = structuredClone(saved.get(preset.slice(5)));
        state.base = {...base, ...state.base};
        return state;
      }
      const entry = scenarios.get(preset) || {};
      const story = {relationships: {}, memories: {}, quests: {}, facts: {}, secrets: {}};
      const s = {
        actor: speaker, player: 'Alex', story, base, rain: false,
        time: entry.time ?? simulation.time ?? '14:00',
        location: entry.location ?? simulation.location ?? '',
        traits: [...(entry.traits ?? simulation.traits ?? [])],
        items: {...simulation.items, ...entry.items},
      };
      if (preset === 'wary') story.relationships[speaker] = 'distrust';
      for (const layer of [simulation, entry]) {
        Object.assign(story.quests, layer.quests);
        for (const type of ['facts', 'secrets']) {
          for (const id of layer[type] || []) story[type][id] = true;
        }
        for (const [owner, keys] of refs.memories) {
          for (const id of layer.memories || []) {
            if (keys.has(id)) (story.memories[owner === 'speaker' ? speaker : owner] ??= {})[id] = true;
          }
        }
      }
      return s;
    }

    const analysis = element('input', '', 'analysis');
    analysis.type = 'checkbox';
    analysis.onchange = () => renderLine();
    const settings = element('details', '', 'testState');
    const fields = element('div', '', 'sim-fields');
    const scenario = element('div', '', 'scenario');
    const speakerLabel = element('h3', '', 'preview-speaker');
    const line = element('p', '', 'preview-line');
    line.setAttribute('aria-live', 'polite');
    const choices = element('div', '', 'preview-choices');
    const results = element('div', '', 'results');
    const message = element('p', '', 'sim-status');
    message.setAttribute('role', 'status');
    const close = button('', () => dialog.close(), 'close-preview');
    close.className = 'icon-only';
    close.title = 'Close preview (Esc)';
    close.setAttribute('aria-label', 'Close preview');
    const again = button('Talk again', () => {
      origin = '';
      start(state);
      focusReplies();
    }, 'again');
    again.title = 'Use the automatic opening and keep the current test state';
    const reset = button('Reset test', () => start(startingState()), 'restart-preview');
    reset.title = 'Restore the selected scenario';
    const replay = button('Replay path', replayPath, 'replay-path');
    replay.title = 'Replay the last choices from their original test state';
    const title = element('h2', 'Play dialogue', 'playtest-title');
    const name = element('input');
    name.maxLength = 48;
    name.placeholder = 'New preset name';
    name.setAttribute('aria-label', 'Preset name');
    const remove = button('Delete', () => {
      const id = preset.slice(5);
      if (!saved.has(id) || !confirm('Delete test preset “' + id + '”?')) return;
      saved.delete(id);
      preset = 'usual';
      start(startingState());
      storePresets('Preset deleted.');
    });
    const save = button('Save preset', () => {
      const id = name.value.trim();
      if (!id) { name.focus(); message.textContent = 'Enter a name to save this test state.'; return; }
      if (saved.has(id) && !confirm('Replace test preset “' + id + '”?')) return;
      saved.set(id, structuredClone(state));
      preset = 'user:' + id;
      name.value = '';
      updateScenario();
      storePresets('Saved in this browser.');
    });
    const done = button('Done', () => {
      settings.open = false;
      focusReplies();
    });
    settings.append(element('summary', 'Test state'), fields, row(name, save, remove, done));
    dialog.replaceChildren(row(title, close), scenario, row(settings, label('Analysis', analysis)),
      message, speakerLabel, line, choices, results, row(again, replay, reset));
    dialog.setAttribute('aria-labelledby', title.id);
    start(startingState());
    dialog.showModal();
    focusReplies();

    function storePresets(text) {
      sessionPresets.set(key, saved);
      try {
        localStorage.setItem(key, JSON.stringify([...saved]));
        message.textContent = text;
      } catch {
        message.textContent = 'Browser storage unavailable. Preset changes last only in this tab.';
      }
    }

    function updateScenario() {
      const options = {...presets};
      for (const id of saved.keys()) options['user:' + id] = 'Saved · ' + id;
      const choosePreset = select('Test scenario', options, preset, id => {
        preset = id;
        start(startingState());
        scenario.firstChild.focus();
      });
      const entry = select('Start node', entries, origin, id => {
        origin = id;
        start(state);
        scenario.lastChild.focus();
      });
      scenario.replaceChildren(choosePreset, entry);
      remove.hidden = !saved.size;
      remove.disabled = !preset.startsWith('user:');
      remove.setAttribute('aria-label', 'Delete selected preset');
    }

    function start(initial) {
      state = initial;
      current = rules.opening(data, context(state), origin);
      atOpening = true;
      last = [];
      journey = {origin, preset, initial: structuredClone(state), steps: []};
      message.textContent = '';
      updateScenario();
      renderFields();
      renderLine();
    }

    function renderFields() {
      const s = state, story = s.story, actor = s.actor;
      const grid = document.createDocumentFragment();
      const add = (title, input) => grid.append(label(title, input));
      function update(change) {
        return value => {
          change(value);
          // A manual override starts a fresh, reproducible path at this node.
          if (atOpening) current = rules.opening(data, context(s), origin);
          journey = {origin: atOpening ? origin : current, preset, initial: structuredClone(s), steps: []};
          last = [];
          message.textContent = '';
          renderLine();
        };
      }
      function input(title, type, value, change) {
        const el = element('input');
        el.type = type;
        if (type === 'checkbox') el.checked = value;
        else el.value = value;
        // Refresh the options during typing. Replacing buttons during blur can
        // swallow a click made directly from the edited field.
        function commit() {
          if (!el.checkValidity() || (type !== 'checkbox' && !el.value.trim())) return;
          const next = type === 'checkbox' ? el.checked : type === 'number' ? el.valueAsNumber : el.value;
          if (value === next) return;
          value = next;
          update(change)(next);
        }
        el.oninput = commit;
        el.onchange = () => {
          commit();
          if (type !== 'checkbox') el.value = value;
        };
        add(title, el);
        return el;
      }
      function choice(title, values, value, change) {
        add(title, select(title, values, value, update(change)));
      }
      input('Player name', 'text', s.player, v => s.player = v).maxLength = 48;
      choice('Speaker', actors, actor, v => {
        s.actor = v;
        renderFields();
        fields.querySelector('select').focus();
      });
      if (refs.time) input('Time', 'time', s.time, v => s.time = v);
      if (refs.locations.size) choice('Location', locations, s.location, v => s.location = v);
      if (refs.trust) choice('Relationship', trust, story.relationships[actor] || 'neutral', v => story.relationships[actor] = v);
      for (const a of refs.attributes) {
        const field = input('Base ' + a, 'number', s.base[a], v => s.base[a] = v);
        if (simulation.min !== undefined) field.min = simulation.min;
        if (simulation.max !== undefined) field.max = simulation.max;
      }
      for (const id of refs.items) {
        input((catalog.items[id]?.label || id) + ' · count', 'number', s.items[id] ?? 0, v => s.items[id] = v).min = 0;
      }
      for (const id of refs.quests) {
        choice(read(catalog.quests, id, id), questState, read(story.quests, id, 'inactive'), v => story.quests[id] = v);
      }
      if (refs.weather) input('Raining', 'checkbox', s.rain, v => s.rain = v);
      for (const t of refs.traits) input(t, 'checkbox', s.traits.includes(t), checked => {
        s.traits = checked ? [...s.traits, t] : s.traits.filter(name => name !== t);
      });
      for (const type of ['facts', 'secrets']) {
        for (const id of refs[type]) {
          input(read(catalog[type], id, id), 'checkbox', read(story[type], id, false), v => story[type][id] = v);
        }
      }
      const displayed = new Set();
      for (const [owner, keys] of refs.memories) {
        const who = owner === 'speaker' ? actor : owner;
        for (const id of keys) {
          if (displayed.has(who + '/' + id)) continue;
          displayed.add(who + '/' + id);
          const title = (actors[who] || who) + ' · ' + read(catalog.memories, id, id);
          input(title, 'checkbox', read(story.memories[who], id, false), v => (story.memories[who] ??= {})[id] = v);
        }
      }
      fields.replaceChildren(grid);
    }

    function focusReplies() {
      (choices.firstElementChild || again).focus({preventScroll: true});
      speakerLabel.scrollIntoView({block: 'nearest'});
    }

    function describeChanges(before, after) {
      const report = [];
      const names = {secrets: 'Secret', facts: 'Discovery', quests: 'Quest', relationships: 'Relationship'};
      for (const [type, title] of Object.entries(names)) {
        for (const [id, value] of Object.entries(after[type])) {
          if (before[type][id] === value) continue;
          if (type === 'relationships') report.push(title + ' · ' + actors[id] + ' · ' + trust[value]);
          else {
            const name = read(catalog[type], id, id);
            report.push(title + ' · ' + name + (type === 'quests' ? ' · ' + questState[value] : ''));
          }
        }
      }
      for (const [owner, memory] of Object.entries(after.memories)) {
        for (const id of Object.keys(memory)) {
          if (before.memories[owner]?.[id] === memory[id]) continue;
          const name = read(catalog.memories, id, id);
          report.push('Memory · ' + actors[owner] + ' · ' + name);
        }
      }
      return report;
    }

    function eligible(reply, ctx) {
      return !reply.when || rules.matches(reply.when, ctx);
    }

    function advance(reply, expected) {
      const ctx = context(state);
      if (!reply || !eligible(reply, ctx)) return false;
      const index = rules.route(reply, ctx);
      const answer = index < 0 ? reply : reply.routes[index];
      if (expected && answer.next !== expected.next) return false;
      if (answer.next !== null && !nodes.has(answer.next)) return false;
      const previous = structuredClone(state.story);
      const info = [];
      if (reply.routes?.length) {
        if (index >= 0) info.push('Answer ' + (index + 1) + ' · ' + rules.explain(answer.when, ctx));
        else info.push('Fallback answer · ' + reply.routes.map(r => rules.explain(r.when, ctx)).join(' / '));
      }
      if (!rules.apply(answer.effects || [], ctx)) return false;
      state.story = ctx.story;
      last = info.concat(describeChanges(previous, state.story));
      journey.steps.push({node: current, id: reply.id, text: reply.text, next: answer.next});
      atOpening = false;
      current = answer.next;
      return true;
    }

    function play(reply) {
      if (!advance(reply)) {
        message.textContent = 'This reply is no longer available. Review its conditions and destination.';
        return;
      }
      message.textContent = '';
      paths.set(key, journey);
      renderFields();
      renderLine();
      focusReplies();
    }

    function replayPath() {
      const previous = paths.get(key);
      if (!previous) return;
      if (previous.origin && !nodes.has(previous.origin)) {
        message.textContent = 'The previous starting node no longer exists.';
        return;
      }
      origin = previous.origin;
      preset = previous.preset;
      if (preset.startsWith('user:') && !saved.has(preset.slice(5))) preset = 'usual';
      start(structuredClone(previous.initial));
      for (const step of previous.steps) {
        if (current !== step.node) break;
        const reply = nodes.get(current).choices.find(r =>
          step.id ? r.id === step.id : r.text === step.text && r.next === step.next);
        if (!advance(reply, step)) break;
      }
      const n = journey.steps.length;
      message.textContent = n === previous.steps.length
        ? 'Replayed ' + n + (n === 1 ? ' choice.' : ' choices.')
        : 'Replay stopped where the dialogue changed after ' + n + (n === 1 ? ' choice.' : ' choices.');
      renderFields();
      renderLine();
      focusReplies();
    }

    function renderLine() {
      const node = nodes.get(current);
      const ctx = context(state);
      const personalize = text => text.replaceAll('{player_name}', () => state.player);
      const notes = [...last];
      replay.disabled = !paths.has(key);
      speakerLabel.textContent = node?.speaker?.trim() || (state.actor === speaker ? data.entity : actors[state.actor]);
      line.textContent = node ? personalize(rules.line(node, ctx)) : 'Conversation ended.';
      choices.replaceChildren();
      if (atOpening && (data.openings?.length || origin)) {
        if (origin) notes.push('Explicit opening · ' + current);
        else {
          const opening = data.openings.find(r => rules.matches(r.when, ctx));
          if (opening) notes.push('Opening · ' + current + ' · ' + rules.explain(opening.when, ctx));
          else notes.push('Default opening · ' + current + ' · ' +
            data.openings.map(r => rules.explain(r.when, ctx)).join(' / '));
        }
      }
      if (node?.variants?.length) {
        const variant = node.variants.find(v => rules.matches(v.when, ctx));
        notes.push(variant ? 'Line variant · ' + rules.explain(variant.when, ctx)
          : 'Default line · ' + node.variants.map(v => rules.explain(v.when, ctx)).join(' / '));
      }
      for (const a of refs.attributes) {
        const mods = ctx.bonuses[a];
        if (mods?.length) notes.push(a + ' · base ' + state.base[a] + ', ' + mods.join(', ') + ' = ' + ctx.attributes[a]);
      }
      for (const reply of node?.choices || []) {
        const text = personalize(reply.text);
        if (eligible(reply, ctx)) choices.append(button(text, () => play(reply)));
        else notes.push('Hidden · ' + text + ' · ' + rules.explain(reply.when, ctx));
      }
      if (node && !choices.children.length) {
        choices.append(button('End conversation', () => {
          atOpening = false;
          current = null;
          last = [];
          renderLine();
          focusReplies();
        }));
      }
      results.hidden = !analysis.checked;
      results.replaceChildren(...(notes.length ? notes : ['No blocked replies or changes.']).map(text => element('p', text)));
    }
  }

  return {open};
})();
