'use strict';

// The rule format is shared across games. A profile can constrain the allowed
// names without changing the saved conditions or injecting executable code.
const DialogueRules = (() => {
  const catalog = DialogueCatalog;
  const record = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
  const { id, label, custom } = DialogueProfiles;
  const own = (map, key) => record(map) && Object.hasOwn(map, key);
  const read = (map, key, fallback) => own(map, key) ? map[key] : fallback;
  const exact = (obj, ...keys) => record(obj) && Object.keys(obj).length === keys.length
    && keys.every((key) => own(obj, key));
  const named = (group, value) => label(value) && (custom(group) || catalog[group].includes(value));
  const known = (group, value) => id(value) && (custom(group) || own(catalog[group], value));
  const owner = (value) => value === 'speaker' || known('actors', value);
  const itemName = item => catalog.items[item]?.label || item;
  const relationship = (value) => ['distrust', 'neutral', 'friend'].includes(value);
  const clock = (v) => typeof v === 'string' && /^([01]\d|2[0-3]):[0-5]\d$/.test(v);
  const between = (t, from, to) => from < to ? t >= from && t < to : t >= from || t < to;
  const comparisons = {
    '==': (v, n) => v === n, '!=': (v, n) => v !== n, '<': (v, n) => v < n,
    '<=': (v, n) => v <= n, '>': (v, n) => v > n, '>=': (v, n) => v >= n,
  };

  function leafError(r) {
    if (!record(r)) return 'Expected a condition.';
    switch (r.type) {
      case 'attribute':
      case 'item_count': {
        const attr = r.type === 'attribute';
        if (!exact(r, 'type', attr ? 'attribute' : 'item', 'op', 'value')) return 'Check the comparison fields.';
        if (attr && !named('attributes', r.attribute)) return 'Choose a valid attribute.';
        if (!attr && !known('items', r.item)) return 'Choose a valid item.';
        if (typeof r.op !== 'string' || !own(comparisons, r.op)) return 'Unknown comparison operator.';
        if (!Number.isSafeInteger(r.value) || (!attr && r.value < 0)) {
          return attr ? 'Use a whole number for the score.' : 'Use a nonnegative whole number for the item count.';
        }
        return '';
      }
      case 'trait':
        return exact(r, 'type', 'trait', 'is') && named('traits', r.trait) && typeof r.is === 'boolean'
          ? '' : 'Choose a known trait and whether the player has it.';
      case 'relationship':
        return exact(r, 'type', 'state') && relationship(r.state) ? '' : 'Choose a known relationship.';
      case 'memory':
        if (!id(r.owner) || !owner(r.owner)) return 'Choose the speaker or a known character to own the memory.';
        return exact(r, 'type', 'owner', 'key', 'is') && id(r.key) && typeof r.is === 'boolean'
          ? '' : 'Set a valid memory key and whether it is remembered.';
      case 'quest':
        return exact(r, 'type', 'quest', 'state') && id(r.quest) && ['inactive', 'active', 'completed'].includes(r.state)
          ? '' : 'Choose a valid quest and stage.';
      case 'fact':
      case 'secret':
        return exact(r, 'type', 'key', 'is') && id(r.key) && typeof r.is === 'boolean'
          ? '' : 'Set a valid story key and its required value.';
      case 'location':
        return exact(r, 'type', 'location') && known('locations', r.location)
          ? '' : 'Choose a named location.';
      case 'time':
        return exact(r, 'type', 'from', 'to') && clock(r.from) && clock(r.to) && r.from !== r.to
          ? '' : 'Enter distinct start and end times in 24-hour HH:MM format.';
      default: return 'Unknown condition type.';
    }
  }

  function validEffect(e) {
    if (!record(e)) return false;
    switch (e.type) {
      case 'remember': return exact(e, 'type', 'owner', 'key') && id(e.owner) && owner(e.owner) && id(e.key);
      case 'relationship': return exact(e, 'type', 'state') && relationship(e.state);
      case 'reveal':
      case 'discover': return exact(e, 'type', 'key') && id(e.key);
      case 'start_quest':
      case 'complete_quest': return exact(e, 'type', 'quest') && id(e.quest);
      default: return false;
    }
  }

  function groupError(group, depth = 1) {
    if (depth > 2) return 'Use at most two levels of groups.';
    const key = own(group, 'all') ? 'all' : 'any';
    if (!exact(group, key) || !Array.isArray(group[key]) || !group[key].length) return 'Add a condition or remove the empty group.';
    for (const [i, child] of group[key].entries()) {
      const error = own(child, 'type') ? leafError(child) : groupError(child, depth + 1);
      if (error) return `Condition ${i + 1}. ${error}`;
    }
    return '';
  }

  // Unknown providers are different from known inventories or memories with missing entries.
  function evaluate(r, ctx) {
    const { story, actor } = ctx;
    let label, required, value;
    const who = r.owner === 'speaker' ? actor : r.owner;
    switch (r.type) {
      case 'attribute':
      case 'item_count': {
        const attr = r.type === 'attribute';
        label = attr ? r.attribute : itemName(r.item);
        value = attr ? ctx.attributes?.[r.attribute] : record(ctx.items) ? read(ctx.items, r.item, 0) : undefined;
        const known = Number.isSafeInteger(value);
        return { pass: known && comparisons[r.op](value, r.value),
          text: `${label} ${r.op} ${r.value} (current ${known ? value : 'unknown'})` };
      }
      case 'trait':
        label = r.trait;
        required = r.is;
        value = Array.isArray(ctx.traits) ? ctx.traits.includes(r.trait) : undefined;
        break;
      case 'memory':
        label = `${catalog.actors[who] || who || 'Speaker'} · ${read(catalog.memories, r.key, r.key)}`;
        required = r.is;
        if (record(story) && id(who)) value = read(read(story.memories, who), r.key, false);
        break;
      case 'relationship':
        label = 'Relationship';
        required = r.state;
        if (record(story) && id(actor)) value = read(story.relationships, actor, 'neutral');
        break;
      case 'quest':
        label = read(catalog.quests, r.quest, r.quest);
        required = r.state;
        if (record(story)) value = read(story.quests, r.quest, 'inactive');
        break;
      case 'fact':
      case 'secret': {
        const table = r.type + 's';
        label = read(catalog[table], r.key, r.key);
        required = r.is;
        if (record(story)) value = read(story[table], r.key, false);
        break;
      }
      case 'location':
        label = 'Speaker location';
        required = r.location;
        value = ctx.location;
        break;
      case 'time':
        return { pass: clock(ctx.time) && between(ctx.time, r.from, r.to),
          text: `${r.from} to ${r.to} (current ${clock(ctx.time) ? ctx.time : 'unknown'})` };
    }
    const format = (v) => typeof v === 'boolean' ? (v ? 'yes' : 'no') : (v ?? 'unknown');
    return { pass: required === value, text: `${label} requires ${format(required)} (current ${format(value)})` };
  }

  function evaluateGroup(group, ctx) {
    const children = (group.all || group.any).map((child) =>
      child.type ? evaluate(child, ctx) : evaluateGroup(child, ctx));
    const pass = group.all ? children.every((c) => c.pass) : children.some((c) => c.pass);
    const parts = children.filter((c) => c.pass === pass).map((c) => c.text);
    return { pass, text: parts.join(group.all ? ' and ' : ' or ') };
  }

  const matches = (group, ctx) => !groupError(group) && evaluateGroup(group, ctx).pass;
  const explain = (group, ctx) => groupError(group) || evaluateGroup(group, ctx).text;
  function opening(data, ctx, explicit = '') {
    if (explicit && data.nodes.some((node) => node.id === explicit)) return explicit;
    return data.openings?.find((r) => matches(r.when, ctx))?.next ?? data.start;
  }
  const line = (node, ctx) => node.variants?.find((r) => matches(r.when, ctx))?.text ?? node.text;
  const route = (reply, ctx) => reply.routes?.findIndex((r) => matches(r.when, ctx)) ?? -1;

  function apply(effects, ctx) {
    if (!Array.isArray(effects)) return false;
    if (!effects.length) return true;
    if (!record(ctx.story) || !effects.every(validEffect)) return false;
    const story = { ...ctx.story };
    for (const e of effects) {
      const who = e.owner === 'speaker' ? ctx.actor : e.owner;
      switch (e.type) {
        case 'remember':
          if (!id(who)) return false;
          story.memories = { ...story.memories, [who]: { ...read(story.memories, who), [e.key]: true } };
          break;
        case 'relationship':
          if (!id(ctx.actor)) return false;
          story.relationships = { ...story.relationships, [ctx.actor]: e.state };
          break;
        case 'reveal': story.secrets = { ...story.secrets, [e.key]: true }; break;
        case 'discover': story.facts = { ...story.facts, [e.key]: true }; break;
        case 'start_quest':
          if (read(story.quests, e.quest, 'inactive') !== 'inactive') break;
          story.quests = { ...story.quests, [e.quest]: 'active' };
          break;
        case 'complete_quest': story.quests = { ...story.quests, [e.quest]: 'completed' }; break;
      }
    }
    Object.assign(ctx.story, story);
    return true;
  }

  // Only warn about demonstrable conflicts. Never infer that a particular
  // attribute has a maximum of five, or that a quest implies a discovery.
  function contradictions(group, warn) {
    const children = group.all || group.any;
    for (const child of children) if (!child.type) contradictions(child, warn);
    if (!group.all && children.length > 1) return;
    const values = new Map(), ranges = new Map();
    let times = [[0, 1440]];
    const minutes = (s) => Number(s.slice(0, 2)) * 60 + Number(s.slice(3));
    for (const r of children.flatMap((c) => c.all || [c])) {
      if (!r.type) continue;
      if (r.type === 'time') {
        const from = minutes(r.from), to = minutes(r.to);
        const slots = from < to ? [[from, to]] : [[from, 1440], [0, to]];
        times = times.flatMap(([a, b]) => slots.map(([x, y]) => [Math.max(a, x), Math.min(b, y)]))
          .filter(([a, b]) => a < b);
      } else if (r.type === 'attribute' || r.type === 'item_count') {
        const key = r.type + ':' + (r.attribute || r.item);
        const range = ranges.get(key) || { field: r.attribute || itemName(r.item),
          min: r.item ? 0 : -Infinity, max: Infinity, exclude: new Set() };
        if (['==', '>=', '>'].includes(r.op)) range.min = Math.max(range.min, r.value + (r.op === '>' ? 1 : 0));
        if (['==', '<=', '<'].includes(r.op)) range.max = Math.min(range.max, r.value - (r.op === '<' ? 1 : 0));
        if (r.op === '!=') range.exclude.add(r.value);
        ranges.set(key, range);
      } else {
        const name = [r.type, r.owner, r.quest || r.key || r.trait].filter(Boolean).join(' ');
        const required = r.is ?? r.state ?? r.location;
        if (values.has(name) && values.get(name) !== required) warn(`Conflicting requirements for ${name}.`);
        values.set(name, required);
      }
    }
    if (!times.length) warn('The time windows never overlap.');
    for (const { field, min, max, exclude } of ranges.values()) {
      const forbidden = [...exclude].filter((n) => min <= n && n <= max).length;
      if (min > max || max - min + 1 <= forbidden) warn(`No whole number satisfies the limits for ${field}.`);
    }
  }

  function signature(r) {
    if (r.type) return JSON.stringify(Object.entries(r).sort(([a], [b]) => a.localeCompare(b)));
    const items = (r.all || r.any).map(signature).sort();
    return items.length === 1 ? items[0] : JSON.stringify([r.all ? 'all' : 'any', items]);
  }

  function shadows(earlier, later) {
    if (signature(earlier) === signature(later)) return true;
    if (earlier.all) return earlier.all.every((c) => shadows(c, later));
    if (later.any) return later.any.every((c) => shadows(earlier, c));
    if (earlier.any) return earlier.any.some((c) => shadows(c, later));
    if (later.all) return later.all.some((c) => shadows(earlier, c));
    if (earlier.type !== later.type || !earlier.op || earlier.attribute !== later.attribute || earlier.item !== later.item) return false;
    if (later.op === '==') return comparisons[earlier.op](later.value, earlier.value);
    if (later.op === '>' || later.op === '>=') return earlier.op.startsWith('>') && comparisons[earlier.op](later.value + (later.op === '>' ? 1 : 0), earlier.value);
    if (later.op === '<' || later.op === '<=') return earlier.op.startsWith('<') && comparisons[earlier.op](later.value - (later.op === '<' ? 1 : 0), earlier.value);
    return false;
  }

  // Structural checks and links live in DialogueModel. Include selection
  // coordinates so clicks in Checks can take the writer back to the rule.
  function validate(data) {
    const issues = [], replyIds = new Set();
    if (data.version !== 2) return issues;
    function report(loc, message, error = true) {
      const { label, ...where } = loc;
      issues.push({ ...where, message: label + '. ' + message, error });
    }
    function checkGroup(group, loc) {
      const error = groupError(group);
      if (error) report(loc, error);
      else contradictions(group, (message) => report(loc, message, false));
      return !error;
    }
    function checkEffects(target, loc) {
      if (!own(target, 'effects')) return;
      if (!Array.isArray(target.effects)) return report(loc, 'Expected a list of effects.');
      target.effects.forEach((effect, i) => {
        if (!validEffect(effect)) report(loc, `Effect ${i + 1} needs a supported action and valid fields.`);
      });
    }
    function ordered(target, key, kind, parent) {
      if (!own(target, key)) return;
      if (!Array.isArray(target[key])) return report(parent, `Expected a list of ${key}.`);
      const previous = [];
      target[key].forEach((value, i) => {
        const loc = { ...parent, label: `${parent.label}, ${kind} ${i + 1}`, [kind + 'Index']: i };
        const fields = key === 'variants' ? ['when', 'text'] : ['when', 'next'];
        if (key === 'routes' && own(value, 'effects')) fields.push('effects');
        if (!exact(value, ...fields)) return report(loc, 'Unexpected or missing fields.');
        if (key === 'variants' && (typeof value.text !== 'string' || !value.text.trim())) report(loc, 'Add a line of dialogue.');
        if (key === 'routes') checkEffects(value, loc);
        if (!checkGroup(value.when, loc)) return;
        const hit = previous.find((item) => shadows(item.when, value.when));
        if (hit) report(loc, `Unreachable. Earlier ${kind} ${hit.number} also matches every time.`, false);
        previous.push({ when: value.when, number: i + 1 });
      });
    }
    ordered(data, 'openings', 'opening', { id: null, label: 'Conversation' });
    for (const node of data.nodes) {
      const loc = { id: node.id, label: node.id };
      if (own(node, 'note') && typeof node.note !== 'string') report(loc, 'An author note must be text.');
      ordered(node, 'variants', 'variant', loc);
      node.choices.forEach((r, i) => {
        const where = { id: node.id, replyIndex: i, label: `${node.id}, reply ${i + 1}` };
        if (!id(r.id) || replyIds.has(r.id)) report(where, 'Each reply needs a unique lowercase ID.');
        replyIds.add(r.id);
        if (own(r, 'when')) checkGroup(r.when, where);
        checkEffects(r, where);
        ordered(r, 'routes', 'route', where);
      });
    }
    return issues;
  }

  return { matches, explain, opening, line, route, apply, validate };
})();
