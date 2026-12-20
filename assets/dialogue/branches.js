'use strict';

// The graph and the dialog edit the same objects. Opening a branch never
// creates a rule or upgrades a v1 file. Only a committed change can do that.
const DialogueBranches = (() => {
  const conditions = {
    attribute: 'Attribute', trait: 'Trait', item_count: 'Inventory', relationship: 'Personal trust',
    memory: 'NPC memory', quest: 'Quest', fact: 'Discovery', secret: 'Secret',
    location: 'Speaker location', time: 'Time of day',
  };
  const effects = {
    remember: 'Remember', relationship: 'Set personal trust', reveal: 'Reveal secret',
    discover: 'Record discovery', start_quest: 'Start quest', complete_quest: 'Complete quest',
  };
  const relations = { distrust: 'Distrusts the player', neutral: 'Neutral', friend: 'Friend' };
  const compare = { '>=': 'At least', '>': 'More than', '==': 'Exactly', '!=': 'Not equal to', '<': 'Less than', '<=': 'At most' };
  const named = {
    memory: 'memories', remember: 'memories', secret: 'secrets', reveal: 'secrets',
    fact: 'facts', discover: 'facts', quest: 'quests', start_quest: 'quests', complete_quest: 'quests',
  };

  function initialRule(names, type, effect) {
    const first = group => Object.keys(names[group])[0] || '';
    switch (type) {
      case 'attribute': return { type, attribute: first('attributes'), op: '>=', value: 4 };
      case 'item_count': return { type, item: first('items'), op: '>=', value: 1 };
      case 'trait': return { type, trait: first('traits'), is: true };
      case 'time': return { type, from: '21:00', to: '06:30' };
      case 'location': return { type, location: first('locations') };
      case 'relationship': return { type, state: effect ? 'friend' : 'distrust' };
      case 'quest': return { type, quest: first('quests'), state: 'active' };
      case 'start_quest': case 'complete_quest': return { type, quest: first('quests') };
      case 'memory': return { type, owner: 'speaker', key: first('memories'), is: true };
      case 'remember': return { type, owner: 'speaker', key: first('memories') };
      case 'fact': case 'secret': return { type, key: first(named[type]), is: true };
      case 'discover': case 'reveal': return { type, key: first(named[type]) };
    }
  }

  function element(tag, text = '', cls = '') {
    const node = document.createElement(tag);
    node.className = cls;
    node.textContent = text;
    return node;
  }

  function row(...children) {
    const box = element('div', '', 'br-row');
    box.append(...children);
    return box;
  }

  function button(text, title, action, cls = 'br-link') {
    const node = element('button', text, cls);
    node.type = 'button';
    node.title = title;
    node.setAttribute('aria-label', title);
    node.onclick = action;
    return node;
  }

  function select(title, values, current, onPick) {
    const field = element('select');
    field.setAttribute('aria-label', title);
    for (const [id, label] of Object.entries(values)) field.add(new Option(label, id));
    if (!Object.hasOwn(values, current)) field.add(new Option('Unknown (' + current + ')', current));
    field.value = current;
    field.onchange = () => onPick(field.value);
    return field;
  }

  // Keep the addition menu in the tab order. Opening and dismissing it needs
  // neither a temporary node nor a default mutation in the document.
  function addMenu(title, choices, onPick) {
    const field = select(title, { '': '+ ' + title, ...choices }, '', value => {
      if (value) onPick(value);
    });
    field.className = 'br-add';
    field.options[0].disabled = true;
    return field;
  }

  function label(text, field) {
    const container = element('label', text);
    container.append(field);
    return container;
  }

  function textArea(title, text, update) {
    const field = element('textarea');
    field.rows = 2;
    field.setAttribute('aria-label', title);
    field.value = text;
    field.oninput = () => update(field.value);
    return label(title, field);
  }

  function namedKeys(data, library = []) {
    const catalog = DialogueCatalog;
    const options = list => Object.fromEntries(list.map(s => [s, s]));
    const groups = {
      traits: options(catalog.traits), attributes: options(catalog.attributes),
      items: Object.fromEntries(Object.entries(catalog.items).map(([id, entry]) => [id, entry.label])),
      locations: { ...catalog.locations }, actors: { ...catalog.actors },
    };
    for (const group of new Set(Object.values(named))) groups[group] = { ...DialogueCatalog[group] };
    function add(group, key) {
      if (DialogueProfiles.label(key) && !Object.hasOwn(groups[group], key)) groups[group][key] = key;
    }
    function collect(rule) {
      if (!rule) return;
      if (Object.hasOwn(named, rule.type)) add(named[rule.type], rule.key || rule.quest);
      if (DialogueProfiles.custom('actors') && rule.owner !== 'speaker') add('actors', rule.owner);
      if (DialogueProfiles.custom('attributes')) add('attributes', rule.attribute);
      if (DialogueProfiles.custom('items')) add('items', rule.item);
      if (DialogueProfiles.custom('locations')) add('locations', rule.location);
      if (DialogueProfiles.custom('traits')) add('traits', rule.trait);
      const children = rule.all || rule.any;
      if (Array.isArray(children)) children.forEach(collect);
    }
    function checkRoute(target) {
      collect(target.when);
      target.effects?.forEach(collect);
    }
    for (const file of [data, ...library]) {
      file.openings?.forEach(checkRoute);
      for (const node of file.nodes) {
        node.variants?.forEach(variant => collect(variant.when));
        for (const reply of node.choices) {
          checkRoute(reply);
          reply.routes?.forEach(checkRoute);
        }
      }
    }
    return groups;
  }

  // A native select works offline on touch devices. Filter a long list by
  // display name or stable ID, or create a reusable story key in place.
  function picker(title, values, current, onPick, custom = false, onType) {
    const box = element('div', '', 'br-picker');
    const options = { ...values };
    const freeText = custom === 'name';
    const hint = freeText ? title : ({
      Item: 'item_id', Location: 'location_id', 'Memory owner': 'character_id',
    })[title] || 'e.g. promised_to_help';
    // The first term in an empty catalog is itself an editable field. Keep
    // typing in the draft even when Done closes the dialog mid-word.
    if (custom && !current && !Object.keys(values).length) {
      const input = element('input');
      input.type = 'text';
      input.spellcheck = false;
      input.autocapitalize = 'off';
      input.placeholder = hint;
      input.setAttribute('aria-label', title);
      input.oninput = () => onType(input.value.trim());
      return input;
    }
    if (custom) {
      if (!current) options[''] = 'Choose ' + title.toLowerCase();
      options[':new'] = freeText ? '+ New name…' : '+ New key…';
    }
    const field = select(title, options, current, value => {
      if (value === ':new') {
        field.value = current;
        search(true);
      } else onPick(value);
    });
    const inside = row(field);
    if (Object.keys(values).length > 5) inside.append(button('Filter', 'Filter ' + title, () => search(false)));
    box.append(inside);

    function search(create) {
      const input = element('input');
      input.type = create ? 'text' : 'search';
      input.spellcheck = false;
      input.autocapitalize = 'off';
      input.placeholder = create ? hint : 'Name or ID';
      input.setAttribute('aria-label', create ? 'New ' + title.toLowerCase() : 'Filter options');
      const message = element('p');
      const results = element('select');
      results.size = 5;
      results.setAttribute('aria-label', title + ' matches');
      function close() { box.replaceChildren(inside); field.focus(); }
      function commit() {
        if (!create && results.selectedIndex < 0) return;
        const key = create ? input.value.trim() : results.value;
        if (create && !(freeText ? DialogueProfiles.label(key) : DialogueProfiles.id(key))) {
          message.textContent = freeText ? 'Enter a name.' :
            'Use lowercase letters, digits and single underscores or hyphens between words.';
          input.focus();
          return;
        }
        close();
        onPick(key);
      }
      const use = freeText ? 'Use name' : 'Use key';
      const accept = button(create ? use : 'Choose', create ? use : 'Choose match', commit);
      function filter() {
        const term = input.value.toLowerCase().trim();
        results.replaceChildren();
        for (const [id, name] of Object.entries(values)) {
          if ((name + ' ' + id).toLowerCase().includes(term)) results.add(new Option(name, id));
        }
        results.selectedIndex = results.options.length ? 0 : -1;
        accept.disabled = !results.options.length;
        message.textContent = results.options.length ? '' : 'No matches.';
      }
      const panel = element('div', '', 'br-search');
      panel.onkeydown = event => {
        if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); close(); }
        if (event.key === 'Enter' && !event.isComposing && event.target.tagName !== 'BUTTON') {
          event.preventDefault(); event.stopPropagation(); commit();
        }
      };
      panel.append(input);
      if (!create) {
        input.oninput = filter;
        results.ondblclick = commit;
        panel.append(results);
        filter();
      }
      message.setAttribute('role', 'status');
      panel.append(message, row(accept, button('Cancel', 'Cancel', close)));
      box.replaceChildren(panel);
      input.focus();
    }
    return box;
  }

  function render(host, data, selected, index, routeIndex, actions) {
    const reply = index >= 0 ? selected.choices[index] : null;
    const variants = index === -1;
    const owner = reply || (variants ? selected : data);
    const listKey = reply ? 'routes' : variants ? 'variants' : 'openings';
    const noun = reply ? 'answer' : variants ? 'variant' : 'opening';
    const targets = Object.fromEntries(data.nodes.map(node => [node.id, node.id]));
    let names = namedKeys(data, actions.library);
    const initial = (type, effect = false) => initialRule(names, type, effect);
    let active = routeIndex ?? -1;
    if (!reply && active < 0 && owner[listKey]?.length) active = 0;

    function refresh(focus, upgrade = true) {
      const focused = document.activeElement;
      const previous = [...host.querySelectorAll('input, textarea, select, button')].indexOf(focused);
      actions.changed(upgrade);
      names = namedKeys(data, actions.library);
      draw();
      const target = focus && host.querySelector(focus);
      if (target) { target.focus({ preventScroll: true }); target.scrollIntoView({ block: 'nearest' }); }
      else if (previous >= 0) host.querySelectorAll('input, textarea, select, button')[previous]?.focus({ preventScroll: true });
    }

    function editRule(rule, isEffect, replace, remove) {
      const wrap = element('div', '', 'br-rule');
      const kind = isEffect ? 'effect' : 'condition';
      const type = select(isEffect ? 'Effect' : 'Condition', isEffect ? effects : conditions, rule.type, value => {
        replace(initial(value, isEffect));
        refresh();
      });
      wrap.append(remove ? row(type, button('', 'Remove ' + kind, remove, 'br-icon icon-only br-remove')) : type);
      const set = key => value => { rule[key] = value; refresh(); };
      const typeIn = key => value => { rule[key] = value; actions.changed(true); };
      const field = (title, key, values) => select(title, values, rule[key], set(key));
      const subjects = (title, key, group) => {
        const values = group === 'actors' ? { ...names.actors, speaker: 'Current speaker' } : names[group];
        const custom = DialogueProfiles.custom(group) && (group === 'attributes' || group === 'traits' ? 'name' : 'key');
        return picker(title, values, rule[key], set(key), custom, typeIn(key));
      };
      const flag = (yes, no) => select('Required state', { true: yes, false: no }, String(rule.is), value => set('is')(value === 'true'));

      if (rule.type === 'attribute' || rule.type === 'item_count') {
        const item = rule.type === 'item_count';
        wrap.append(item ? subjects('Item', 'item', 'items') : subjects('Attribute name', 'attribute', 'attributes'));
        const n = element('input');
        n.type = 'number';
        n.value = rule.value;
        n.setAttribute('aria-label', item ? 'Quantity' : 'Effective score');
        if (item) n.min = 0;
        n.oninput = () => {
          if (!n.validity.valid || !Number.isSafeInteger(n.valueAsNumber)) return;
          rule.value = n.valueAsNumber;
          actions.changed(true);
        };
        n.onchange = () => { n.value = rule.value; };
        wrap.append(row(field('Comparison', 'op', compare), n));
      } else if (rule.type === 'trait') {
        wrap.append(flag('Has', 'Does not have'), subjects('Trait name', 'trait', 'traits'));
      } else if (rule.type === 'relationship') {
        wrap.append(field('Speaker attitude', 'state', relations));
      } else if (rule.type === 'location') {
        wrap.append(subjects('Location', 'location', 'locations'));
      } else if (rule.type === 'time') {
        const hint = element('p');
        function explainTime() {
          hint.className = rule.from === rule.to ? 'error' : '';
          hint.textContent = rule.from > rule.to ? 'Ends the following day.' :
            rule.from === rule.to ? 'Choose two different times.' : '';
          hint.hidden = !hint.textContent;
        }
        function time(key) {
          const input = element('input');
          input.type = 'time';
          input.value = rule[key];
          input.oninput = () => {
            if (!input.value) return;
            rule[key] = input.value;
            explainTime();
            actions.changed(true);
          };
          input.onchange = () => { input.value = rule[key]; };
          return label(key === 'from' ? 'From' : 'Until', input);
        }
        explainTime();
        wrap.append(row(time('from'), time('to')), hint);
      } else if (Object.hasOwn(named, rule.type)) {
        const group = named[rule.type];
        const key = group === 'quests' ? 'quest' : 'key';
        if (group === 'memories') wrap.append(subjects('Memory owner', 'owner', 'actors'));
        if (!isEffect && group !== 'quests') {
          wrap.append(group === 'memories' ? flag('Remembers', 'Does not remember') : flag('Known', 'Unknown'));
        }
        wrap.append(picker('Story key', names[group], rule[key], set(key), true, typeIn(key)));
        if (rule.type === 'quest') wrap.append(field('Quest state', 'state', { inactive: 'Inactive', active: 'Active', completed: 'Completed' }));
        if (rule[key]) wrap.append(button('Find uses', 'Find uses of ' + rule[key], () => actions.find(rule[key])));
      }
      return wrap;
    }

    // Keep the grouping visible in the readback. A later "or" must never
    // look like it applies to the whole rule when it only applies to a pair.
    function meaning(rule) {
      if (!rule) return 'Missing condition';
      const terms = rule.all || rule.any;
      if (Array.isArray(terms)) {
        return terms.map(term => {
          const words = meaning(term);
          return (term.all || term.any)?.length > 1 ? '(' + words + ')' : words;
        }).join(rule.all ? ' and ' : ' or ') || 'Missing condition';
      }
      const catalog = DialogueCatalog;
      switch (rule.type) {
        case 'attribute':
        case 'item_count': {
          const name = rule.type === 'attribute' ? rule.attribute : (catalog.items[rule.item]?.label || rule.item) + ' count';
          const test = Object.hasOwn(compare, rule.op) ? compare[rule.op].toLowerCase() : rule.op;
          return name + ' is ' + test + ' ' + rule.value;
        }
        case 'trait': return (rule.is ? 'player has ' : 'player lacks ') + rule.trait;
        case 'relationship': return ({ distrust: 'speaker distrusts the player', neutral: 'speaker is neutral', friend: 'speaker is a friend' })[rule.state];
        case 'memory': {
          const who = rule.owner === 'speaker' ? 'speaker' : catalog.actors[rule.owner] || rule.owner;
          return who + (rule.is ? ' remembers ' : ' does not remember ') + '“' + (names.memories[rule.key] || rule.key || '…') + '”';
        }
        case 'quest': return (names.quests[rule.quest] || rule.quest || 'Quest') + ' is ' + rule.state;
        case 'secret':
        case 'fact': return 'player ' + (rule.is ? 'knows ' : 'does not know ') + '“' + (names[named[rule.type]][rule.key] || rule.key || '…') + '”';
        case 'location': return 'speaker is in ' + (catalog.locations[rule.location] || rule.location);
        case 'time': return 'time is from ' + rule.from + ' until ' + rule.to + (rule.from > rule.to ? ' the next day' : '');
        default: return 'Unknown condition';
      }
    }

    function groupEditor(group, removeGroup, nested = false) {
      const box = element('div', '', nested ? 'br-group br-nested' : 'br-group');
      const mode = Array.isArray(group.all) ? 'all' : 'any';
      const list = group[mode] || [];
      const match = select('Match conditions', { all: 'All match', any: 'Any match' }, mode, value => {
        delete group[mode];
        group[value] = list;
        refresh();
      });
      if (nested && removeGroup) box.append(row(match, button('', 'Remove group', removeGroup, 'br-icon icon-only br-remove')));
      else if (nested || list.length > 1) box.append(match);
      if (!nested && list.length > 1) {
        const preview = element('p', meaning(group));
        box.addEventListener('input', () => { preview.textContent = meaning(group); });
        box.append(preview);
      }
      list.forEach((rule, i) => {
        const remove = () => {
          if (list.length === 1) { removeGroup(); return; }
          list.splice(i, 1);
          refresh();
        };
        // Routes, variants and openings require a condition. Change its type
        // in place, or remove the whole route along with its effects.
        const canRemove = !!removeGroup || list.length > 1;
        if (rule.any || rule.all) box.append(groupEditor(rule, canRemove ? remove : null, true));
        else box.append(editRule(rule, false, value => { list[i] = value; }, canRemove ? remove : null));
      });
      const menu = nested ? conditions : { ...conditions, group: 'Group of conditions' };
      box.append(addMenu('Condition', menu, value => {
        if (value === 'group') list.push({ [mode === 'all' ? 'any' : 'all']: [initial('attribute')] });
        else list.push(initial(value));
        refresh();
      }));
      return box;
    }

    function outcome(target) {
      const box = element('div', '', 'br-outcome');
      const list = target.effects || [];
      list.forEach((effect, i) => {
        box.append(editRule(effect, true, value => { list[i] = value; }, () => {
          list.splice(i, 1);
          if (!list.length) delete target.effects;
          refresh();
        }));
      });
      box.append(addMenu('Effect', effects, value => {
        (target.effects ??= []).push(initial(value, true));
        refresh();
      }));
      return box;
    }

    function destination(target, i, title) {
      const options = reply ? { ...targets, '': 'End conversation', ':add': '+ New connected node…' } : targets;
      const pick = picker(title, options, target.next ?? '', value => {
        if (value === ':add') { actions.newAnswer(index, i); return; }
        target.next = value || null;
        refresh(null, !reply || i >= 0);
      });
      const box = element('div', '', 'br-destination');
      box.append(element('span', title));
      const line = row(pick);
      if (target.next && Object.hasOwn(targets, target.next)) {
        line.append(button('Go', 'Go to ' + target.next, () => actions.jump(target.next)));
      }
      box.append(line);
      return box;
    }

    function reorder(list, i, delta) {
      const next = i + delta;
      [list[i], list[next]] = [list[next], list[i]];
      active = next;
      refresh('[data-route="' + active + '"] summary');
      if (reply) actions.route?.(active);
    }

    function ordered(target, i, list) {
      const box = element('details', '', 'br-route');
      box.dataset.route = i;
      box.open = i === active;
      const words = variants ? target.text : target.next ?? 'End conversation';
      const summary = element('summary', (i + 1) + '. ' + (words || 'Untitled ' + noun));
      summary.title = words;
      const ruleHint = element('span', 'If ' + meaning(target.when), 'br-rule-hint');
      summary.append(ruleHint);
      box.append(summary);
      box.ontoggle = () => {
        if (!host.contains(box)) return;
        if (!box.open) {
          ruleHint.textContent = 'If ' + meaning(target.when);
          if (active === i) {
            active = -1;
            if (reply) actions.route?.(-1);
          }
          return;
        }
        if (active === i) return;
        active = i;
        for (const other of host.querySelectorAll('.br-route[open]')) if (other !== box) other.open = false;
        if (reply) actions.route?.(i);
      };
      const controls = row(element('h3', 'If'));
      const id = noun + ' ' + (i + 1);
      if (i > 0) controls.append(button('', 'Move ' + id + ' up', () => reorder(list, i, -1), 'br-icon icon-only br-up'));
      if (i + 1 < list.length) controls.append(button('', 'Move ' + id + ' down', () => reorder(list, i, 1), 'br-icon icon-only br-down'));
      controls.append(button('Remove', 'Remove ' + id, () => {
        if (!confirm('Remove this ' + noun + '? Other nodes will stay in place.')) return;
        list.splice(i, 1);
        if (!list.length) delete owner[listKey];
        active = Math.min(i, list.length - 1);
        refresh();
        if (reply) actions.route?.(active);
      }));
      box.append(controls, target.when ? groupEditor(target.when, null) : addMenu('Condition', conditions, type => {
        target.when = { all: [initial(type)] };
        refresh();
      }));
      if (variants) {
        box.append(textArea('Alternate line', target.text, value => {
          target.text = value;
          summary.firstChild.nodeValue = (i + 1) + '. ' + (value || 'Untitled variant');
          summary.title = value;
          actions.changed(true);
        }));
      } else box.append(destination(target, i, reply ? 'Then · dashed line' : 'Start at'));
      if (reply) box.append(outcome(target));
      return box;
    }

    function draw() {
      const list = owner[listKey] || [];
      const title = reply ? 'Reply ' + (index + 1) + ' of ' + selected.choices.length : variants ? 'Line variants' : 'Opening rules';
      const parent = reply || variants ? selected.id : 'Conversation';
      const top = row(button(parent, 'Back to ' + parent, actions.back, 'br-link with-icon'), element('span', title));
      top.className += ' br-heading';
      host.replaceChildren(top);
      if (reply) {
        host.append(element('p', selected.text, 'br-context'), textArea('Player reply', reply.text, value => {
          reply.text = value;
          actions.changed(false);
        }), element('h3', 'Show when', 'br-divider'));
        if (reply.when) host.append(groupEditor(reply.when, () => { delete reply.when; refresh(); }));
        else host.append(row(element('p', 'Always'), addMenu('Condition', conditions, type => {
          reply.when = { all: [initial(type)] };
          refresh();
        })));
        host.append(element('h3', 'NPC answer', 'br-divider'));
      }
      if (list.length > 1 || !reply) host.append(element('p', 'The first match wins. Otherwise use the fallback below.'));
      list.forEach((target, i) => host.append(ordered(target, i, list)));
      host.append(addMenu(reply ? 'Alternate answer' : variants ? 'Line variant' : 'Opening rule', conditions, type => {
        const when = { all: [initial(type)] };
        const target = variants ? { when, text: selected.text } : { when, next: reply ? null : selected.id };
        active = (owner[listKey] ??= []).push(target) - 1;
        refresh('[data-route="' + active + '"] summary');
        if (reply) actions.route?.(active);
      }));
      if (reply) {
        const fallback = destination(reply, -1, list.length ? 'Otherwise · solid line' : 'Goes to');
        fallback.dataset.route = '-1';
        host.append(fallback, element('h3', list.length ? 'Fallback effects' : 'On choice', 'br-divider'), outcome(reply),
          row(button('Duplicate reply', 'Duplicate reply', actions.duplicate),
            button('Remove reply', 'Remove reply', actions.remove, 'br-link danger')));
        if (data.version === 2) {
          const identity = element('details');
          const input = element('input');
          input.value = reply.id ?? '';
          input.spellcheck = false;
          input.onchange = () => {
            reply.id = input.value.trim();
            input.value = reply.id;
            actions.changed(true);
          };
          identity.append(element('summary', 'Reply ID'), label('Stable ID for replay', input));
          host.append(identity);
        }
      } else {
        host.append(element('h3', 'Fallback', 'br-divider'));
        if (variants) host.append(element('p', selected.text, 'br-context'));
        else host.append(button(data.start, 'Go to ' + data.start, () => actions.jump(data.start)));
      }
    }

    draw();
  }

  return { render };
})();
