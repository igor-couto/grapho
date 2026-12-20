'use strict';

// Profiles travel with their documents. Applying a profile never changes the
// game JSON or requires loading project code or a resource from another host.
const DialogueProfiles = (() => {
  const empty = {
    attributes: [], traits: [], modifiers: {}, items: {}, actors: {}, locations: {},
    memories: {}, quests: {}, facts: {}, secrets: {},
  };
  const catalog = { ...empty };
  let active = 'generic';

  const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
  const label = value => typeof value === 'string' && value.trim() !== '' &&
    !Object.hasOwn(Object.prototype, value) && !/[\x00-\x1f]/.test(value);
  const id = value => label(value) && /^[a-z0-9]+(?:[_-][a-z0-9]+)*$/.test(value);
  const list = (value, test) => Array.isArray(value) && value.every(test) && new Set(value).size === value.length;
  const map = (value, key, test) => record(value) && Object.entries(value).every(([k, v]) => key(k) && test(v));
  const integer = Number.isSafeInteger;
  function requireField(valid, field) {
    if (!valid) throw Error('Invalid game profile field “' + field + '”.');
  }

  // Simulation defaults and presets are optional. Only data is interpreted.
  function validateSimulation(sim, c) {
    requireField(record(sim), 'simulation');
    const known = (section, key) => id(key) && (!c[section] || Object.hasOwn(c[section], key));
    const base = sim.base ?? 3;
    requireField(integer(base) && (sim.min === undefined || (integer(sim.min) && sim.min <= base)) &&
      (sim.max === undefined || (integer(sim.max) && sim.max >= base)), 'simulation.base, min, max');
    if (sim.presets !== undefined) requireField(Array.isArray(sim.presets), 'simulation.presets');
    for (const entry of [sim, ...(sim.presets || [])]) {
      if (entry !== sim) requireField(record(entry) && label(entry.name), 'preset name');
      if ('time' in entry) requireField(typeof entry.time === 'string' && /^([01]\d|2[0-3]):[0-5]\d$/.test(entry.time), 'time');
      if ('location' in entry) requireField(known('locations', entry.location), 'location');
      if ('items' in entry) requireField(map(entry.items, k => known('items', k), n => integer(n) && n >= 0), 'items');
      if ('traits' in entry) requireField(list(entry.traits, t => label(t) && (!c.traits || c.traits.includes(t))), 'traits');
      if ('quests' in entry) requireField(map(entry.quests, id, v => ['active', 'inactive', 'completed'].includes(v)), 'quests');
      for (const type of ['memories', 'facts', 'secrets']) {
        if (type in entry) requireField(list(entry[type], id), type);
      }
    }
  }

  function validate(profile) {
    if (profile === 'generic') return profile;
    if (!record(profile) || profile.version !== 1 || !record(profile.catalog)) {
      throw Error('Choose a version 1 game profile with a catalog.');
    }
    requireField(id(profile.id) && profile.id !== 'generic', 'id');
    requireField(label(profile.name), 'name');
    const c = profile.catalog;
    for (const [section, values] of Object.entries(c)) {
      requireField(Object.hasOwn(empty, section), section);
      if (section === 'traits' || section === 'attributes') {
        requireField(list(values, label), section);
      } else if (section === 'items') {
        requireField(map(values, id, item => record(item) && label(item.label)), section);
      } else if (section !== 'modifiers') {
        requireField(map(values, id, label), section);
      }
    }
    if (c.modifiers !== undefined) {
      const period = p => ['always', 'night', 'day', 'rain', 'dry'].includes(p);
      requireField(map(c.modifiers, t => c.traits?.includes(t),
        periods => map(periods, period, deltas => map(deltas, a => c.attributes?.includes(a), integer))), 'modifiers');
    }
    if (profile.simulation !== undefined) validateSimulation(profile.simulation, c);
    return profile;
  }

  async function read(file) {
    if (file.size > 8 * 1024 * 1024) throw Error('This game profile is larger than 8 MiB.');
    return validate(JSON.parse((await file.text()).replace(/^\uFEFF/, '')));
  }

  function apply(profile) {
    active = validate(profile);
    // Rules and simulation hold a stable reference. Reset omitted sections
    // first so opening a different game cannot retain previous choices.
    Object.assign(catalog, empty, active.catalog);
  }

  function inherit(bodies) {
    let shared, signature;
    for (const { profile } of bodies) {
      if (profile === 'generic') continue;
      if (!shared) {
        // A malformed neighbour must not block creating a new dialogue.
        try { shared = validate(profile); }
        catch { return 'generic'; }
        signature = JSON.stringify(shared);
      } else if (signature !== JSON.stringify(profile)) return 'generic';
    }
    return shared || 'generic';
  }

  return {
    apply, read, validate, inherit, catalog, label, id,
    current: () => active, name: () => active.name || 'Generic',
    // A missing section stays open for this game's own names and identifiers.
    custom: section => active === 'generic' || !Object.hasOwn(active.catalog, section),
  };
})();

const DialogueCatalog = DialogueProfiles.catalog;
