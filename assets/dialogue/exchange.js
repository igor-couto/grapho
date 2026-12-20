'use strict';

// Keep game files separate from the Grapho envelope. All imports are parsed
// and checked before any document is created. Downloads never mark edits saved.
const DialogueExchange = (() => {
  const model = DialogueModel;
  const profiles = DialogueProfiles;
  const encoder = new TextEncoder();
  const maxBytes = 8 * 1024 * 1024;
  const draftExtension = /\.dialogue-?draft$/i;

  function filename(name) {
    if (typeof name !== 'string') throw Error('Enter a JSON filename.');
    const full = /\.json$/i.test(name) ? name : name + '.json';
    const stem = full.slice(0, -5);
    // Match store/filenames.rs, including Windows device names with a suffix.
    const first = stem.split('.', 1)[0].replace(/\p{White_Space}+$/u, '');
    if (!stem || /^[.\p{White_Space}]|[.\p{White_Space}]$/u.test(stem) || /[<>:"/\\|?*\p{Cc}]/u.test(stem) ||
      /^(con|prn|aux|nul|conin\$|conout\$|(com|lpt)[1-9¹²³])$/i.test(first) || encoder.encode(full).length > 200) {
      throw Error('Use a valid JSON filename of at most 200 bytes without a folder path.');
    }
    return full;
  }

  function unique(seen, name) {
    const key = name.normalize('NFC').toLowerCase();
    if (seen.has(key)) throw Error('Duplicate filename “' + name + '”. Give each dialogue a distinct export filename.');
    seen.add(key);
  }

  // Synchronous and scoped. Even a failed import or a mixed-profile export
  // must leave the open document's validation rules and playtest unchanged.
  function unfinished(data, profile) {
    const original = profiles.current();
    try {
      profiles.apply(profile);
      return model.checks(data).some(issue => issue.error);
    } finally {
      profiles.apply(original);
    }
  }

  async function read(files, profile = 'generic') {
    const inputs = [], seen = new Set();
    let config;
    for (const file of files) {
      try {
        if (file.size > maxBytes) throw Error('The file is larger than 8 MiB.');
        const source = JSON.parse((await file.text()).replace(/^\uFEFF/, ''));
        if (source?.catalog !== undefined && !source.nodes && !source.data) {
          if (config) throw Error('Choose one game profile per import.');
          config = profiles.validate(source);
        } else inputs.push({ file, source });
      } catch (error) {
        throw Error(file.name + ' · ' + error.message);
      }
    }
    if (!inputs.length) throw Error('Select at least one dialogue alongside the game profile.');
    return inputs.map(({ file, source }) => {
      try {
        const wrapped = source?.data !== undefined && !source.nodes;
        if (wrapped && (source.version !== 1 || typeof source.draft !== 'boolean' || !source.profile)) {
          throw Error('Expected a version 1 Grapho dialogue.');
        }
        const name = filename(wrapped ? source.filename : file.name.replace(draftExtension, '.json'));
        unique(seen, name);
        const selected = wrapped ? source.profile : config || profile;
        const data = model.inspect(wrapped ? source.data : source);
        const draft = unfinished(data, selected) || (wrapped ? source.draft : draftExtension.test(file.name));
        const body = { version: 1, filename: name, profile: selected, draft, data };
        if (encoder.encode(JSON.stringify(body)).length > maxBytes) {
          throw Error('The dialogue and game profile together exceed 8 MiB.');
        }
        return body;
      } catch (error) {
        throw Error(file.name + ' · ' + error.message);
      }
    });
  }

  function output(body) {
    const name = filename(body.filename);
    const data = model.inspect(structuredClone(body.data));
    const draft = unfinished(data, body.profile) || body.draft;
    return { name, draft, text: model.serialize(data) };
  }

  function request(blob, name) {
    const link = document.createElement('a');
    link.href = URL.createObjectURL(blob);
    link.download = name;
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    return name;
  }

  function download(body) {
    const { name, draft, text } = output(body);
    return request(new Blob([text], { type: 'application/json' }), draft ? name.replace(/\.json$/i, '.dialoguedraft') : name);
  }

  // Store entries without compression. ZIP's UTF-8 flag preserves original
  // names in desktop extractors. The archive has no server-side staging.
  function crc32(bytes) {
    let crc = -1;
    for (const byte of bytes) {
      crc ^= byte;
      for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
    }
    return ~crc >>> 0;
  }

  function archive(bodies) {
    if (!bodies.length) throw Error('This Space has no dialogues.');
    if (bodies.length > 65535) throw Error('Too many files for one ZIP archive.');
    const entries = [], directory = [], seen = new Set();
    let offset = 0, size = 0;
    const now = new Date();
    const time = (now.getHours() << 11) | (now.getMinutes() << 5) | (now.getSeconds() >> 1);
    const date = ((now.getFullYear() - 1980) << 9) | ((now.getMonth() + 1) << 5) | now.getDate();
    for (const body of bodies) {
      const { name, draft, text } = output(body);
      unique(seen, name);
      const path = encoder.encode((draft ? 'drafts/' : '') + name);
      const bytes = encoder.encode(text);
      const local = new DataView(new ArrayBuffer(30));
      local.setUint32(0, 0x04034b50, true);
      local.setUint16(4, 20, true);
      local.setUint16(6, 0x800, true);
      local.setUint16(10, time, true);
      local.setUint16(12, date, true);
      local.setUint32(14, crc32(bytes), true);
      local.setUint32(18, bytes.length, true);
      local.setUint32(22, bytes.length, true);
      local.setUint16(26, path.length, true);
      const central = new DataView(new ArrayBuffer(46));
      central.setUint32(0, 0x02014b50, true);
      central.setUint16(4, 20, true);
      new Uint8Array(central.buffer).set(new Uint8Array(local.buffer, 4), 6);
      central.setUint32(42, offset, true);
      entries.push(local, path, bytes);
      directory.push(central, path);
      offset += local.byteLength + path.length + bytes.length;
      size += central.byteLength + path.length;
      if (offset + size + 22 > 0xffffffff) throw Error('This ZIP archive would exceed 4 GiB.');
    }
    const end = new DataView(new ArrayBuffer(22));
    end.setUint32(0, 0x06054b50, true);
    end.setUint16(8, bodies.length, true);
    end.setUint16(10, bodies.length, true);
    end.setUint32(12, size, true);
    end.setUint32(16, offset, true);
    return new Blob([...entries, ...directory, end], { type: 'application/zip' });
  }

  return { filename, read, download, archive, downloadAll: bodies => request(archive(bodies), 'dialogues.zip') };
})();
