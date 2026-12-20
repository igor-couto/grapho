'use strict';

class DialogueGraph {
  static width = 260;
  static headerHeight = 32;
  static bodyHeight = 88;
  static replyHeight = 30;
  static inputY = 60;

  constructor(viewport, container, actions) {
    this.viewport = viewport;
    this.actions = actions;
    this.zoom = 1;
    this.minZoom = .15;
    this.touch = matchMedia('(pointer: coarse), (max-width: 780px)');
    this.cards = new Map();
    this.links = new Map();
    this.graph = new joint.dia.Graph({}, { cellNamespace: joint.shapes });
    // Keep Joint's default CSS in editor.css, never in an inline SVG style.
    const Paper = joint.dia.Paper.extend({ stylesheet: null });
    this.paper = new Paper({
      el: container,
      model: this.graph,
      width: viewport.clientWidth,
      height: viewport.clientHeight,
      cellViewNamespace: joint.shapes,
      gridSize: 2,
      interactive: { linkMove: false, labelMove: false, arrowheadMove: false },
      linkPinning: false,
      defaultRouter: { name: 'manhattan', args: { startDirections: ['right'], endDirections: ['left'], padding: 16 } },
      defaultConnector: { name: 'rounded', args: { radius: 8 } },
      defaultLink: (view, magnet) => this.link(view.model.get('nodeId'), Number(magnet.dataset.reply), true),
      validateMagnet: (_view, magnet, event) => (event.button ?? 0) === 0 && magnet.dataset.reply !== undefined,
      validateConnection: (_source, _magnet, target, targetMagnet, end) =>
        end === 'target' && target?.model.isElement() && targetMagnet?.dataset.reply === undefined,
    });

    // JointJS counts move events for pointerclick and can emit it on touchcancel.
    // Track distance in screen pixels so jitter and zoom don't change the gesture.
    this.paper.on('cell:pointerdown', ({ model }, event, _x, y) => {
      event.data.press = {
        x: event.clientX, y: event.clientY, localY: y,
        stack: event.target.classList.contains('port-stack'),
        origin: model.isElement() ? model.position() : null,
      };
    });
    const dragged = (event) => {
      const press = event.data.press;
      return press.dragged ||= Math.hypot(event.clientX - press.x, event.clientY - press.y) >= 4;
    };
    this.paper.on('cell:pointermove', (_view, event) => dragged(event));
    const cancelled = event => event.type.includes('cancel') || (event.button ?? 0) !== 0;
    this.paper.on('element:pointerup', ({ model }, event) => {
      const id = model.get('nodeId');
      const { origin, localY } = event.data.press;
      if (!cancelled(event) && dragged(event)) {
        const { x, y } = model.position();
        return actions.move(id, { x, y });
      }
      // JointJS has already moved the card, even for a two-pixel wobble.
      model.position(origin.x, origin.y);
      if (cancelled(event)) return;
      if (this.overview && event.data.press.stack) return this.focusReplies(model);
      const top = origin.y + DialogueGraph.headerHeight + DialogueGraph.bodyHeight;
      const row = Math.floor((localY - top) / DialogueGraph.replyHeight);
      actions.select(id, !this.overview && row >= 0 && row < model.get('rows') ? row : undefined);
    });
    this.paper.on('link:pointerup', (view, event, x, y) => {
      const { nodeId, index, routeIndex } = view.model.get('reply');
      if (!view.model.get('draft')) {
        if (!cancelled(event) && !dragged(event)) actions.select(nodeId, index, routeIndex);
        return;
      }
      const target = this.graph.getCell(view.model.target().id)?.get('nodeId');
      const source = this.cards.get(nodeId);
      // Releasing on another port, outside the paper, or while cancelling
      // a gesture must not disconnect the old reply or spawn a new node.
      const point = this.paper.localToClientPoint(x, y);
      const bounds = viewport.getBoundingClientRect();
      const blank = point.x >= bounds.left && point.x < bounds.right && point.y >= bounds.top && point.y < bounds.bottom
        && !this.graph.getElements().some((el) => el.getBBox().inflate(9).containsPoint({ x, y }));
      const position = !target && blank ? { x: Math.round(x), y: Math.round(y - DialogueGraph.inputY) } : undefined;
      const commit = !cancelled(event) && dragged(event);
      requestAnimationFrame(() => {
        if (view.model.graph) view.model.remove();
        if (commit && (target || position) && source && this.cards.get(nodeId) === source) {
          actions.connect(nodeId, index, target, position);
        }
      });
    });

    this.bindNavigation();
    bindGraphTouch(this);
    new ResizeObserver(() => this.resize()).observe(viewport);
  }

  static height(entry) {
    return this.headerHeight + this.bodyHeight + entry.choices.length * this.replyHeight;
  }

  static replyY(index) {
    return this.headerHeight + this.bodyHeight + this.replyHeight * (index + .5);
  }

  static layout(data) {
    const byId = new Map(data.nodes.map((entry) => [entry.id, entry]));
    const placed = new Map();
    const queue = DialogueModel.roots(data).filter((id) => byId.has(id));
    const depths = new Map(queue.map((id) => [id, 0]));
    const offsets = [];
    for (let index = 0; index < queue.length; index += 1) {
      const id = queue[index];
      const depth = depths.get(id);
      const entry = byId.get(id);
      const y = offsets[depth] || 0;
      placed.set(id, { x: depth * (this.width + 110), y });
      offsets[depth] = y + this.height(entry) + 46;
      for (const reply of DialogueModel.paths(entry)) {
        if (!byId.has(reply.next) || depths.has(reply.next)) continue;
        depths.set(reply.next, depth + 1);
        queue.push(reply.next);
      }
    }
    const loose = data.nodes.filter((entry) => !placed.has(entry.id));
    let y = Math.max(0, ...offsets) + (queue.length ? 36 : 0);
    for (let index = 0; index < loose.length; index += 3) {
      const row = loose.slice(index, index + 3);
      row.forEach((entry, column) => placed.set(entry.id, { x: column * (this.width + 110), y }));
      y += Math.max(...row.map((entry) => this.height(entry))) + 46;
    }
    return placed;
  }

  render(data, selected, chosen = -1, routeIndex = -1) {
    const roots = new Set(DialogueModel.roots(data));
    const cards = new Map();
    const links = new Map();
    // Keep JointJS cells alive while the writer types. Only a card with
    // changed visible text, ports, or selection needs a new appearance.
    for (const entry of data.nodes) {
      let cell = this.cards.get(entry.id);
      const active = entry === selected;
      const choice = active ? chosen : -1;
      const role = entry.id === data.start ? 'START' : roots.has(entry.id) ? 'ENTRY' : entry.choices.length ? '' : 'END';
      const speaker = entry.speaker?.trim() || data.entity.trim() || 'Unnamed entity';
      const signature = JSON.stringify([role, speaker, entry.text, active, choice,
        entry.choices.map((r) => [r.text, r.next === null, Boolean(r.when), r.routes?.length, r.effects?.length])]);
      if (cell?.get('signature') !== signature) {
        const appearance = this.card(entry, role, speaker, active, choice);
        if (cell) cell.set({ ...appearance, signature });
        else cell = new joint.dia.Element({ ...appearance, signature });
      }
      const { x, y } = entry.position;
      if (cell.position().x !== x || cell.position().y !== y) cell.position(x, y);
      cards.set(entry.id, cell);
    }
    for (const entry of data.nodes) {
      entry.choices.forEach((reply, index) => {
        const source = cards.get(entry.id);
        const active = entry === selected && index === chosen;
        const destinations = [reply, ...(reply.routes ?? [])];
        const seen = new Set();
        destinations.forEach((path, ordinal) => {
          const target = cards.get(path.next);
          if (!target) return;
          const route = ordinal - 1; // -1 is the reply's ordinary fallback.
          const key = `${entry.id}:${index}:${route}:${path.next}`;
          const focus = active && (routeIndex < 0 || routeIndex === route);
          let link = this.links.get(key);
          if (!link) {
            link = this.link(entry.id, index, false, route);
            link.source({ id: source.id, selector: `port${index}`, connectionPoint: { name: 'anchor' } });
            link.target({ id: target.id, selector: 'input', connectionPoint: { name: 'anchor' } });
          }
          // Two answers can differ only in effects. When their anchors line
          // up, put a bend in the duplicate so either path can be selected.
          if (route >= 0) {
            const x = entry.position.x + DialogueGraph.width;
            const y = entry.position.y + DialogueGraph.replyY(index);
            const to = target.position();
            const overlap = seen.has(target) && to.x - x > 80 && Math.abs(to.y + DialogueGraph.inputY - y) < 14;
            const offset = (route % 2 ? 1 : -1) * (20 + Math.floor(route / 2) * 16);
            link.vertices(overlap ? [{ x: x + 30, y: y + offset }] : []);
          }
          seen.add(target);
          const stroke = focus ? 'var(--accent-strong)' : chosen >= 0 ? 'var(--muted)' : 'var(--accent)';
          if (link.attr('line/stroke') !== stroke) {
            link.attr({ line: { stroke, strokeWidth: focus ? 2.8 : 2, targetMarker: { fill: stroke } } });
            link.set('z', focus ? 2 : 1);
          }
          links.set(key, link);
        });
      });
    }
    for (const [key, link] of this.links) if (!links.has(key)) link.remove();
    for (const [id, cell] of this.cards) if (!cards.has(id)) cell.remove();
    const added = [];
    for (const [id, cell] of cards) if (!this.cards.has(id)) added.push(cell);
    for (const [key, link] of links) if (!this.links.has(key)) added.push(link);
    if (added.length) this.graph.addCells(added);
    this.links = links;
    this.cards = cards;
    if (this.overview) this.updateOverview(true);
  }

  card(entry, role, speaker, selected, chosen) {
    const { width, headerHeight, inputY } = DialogueGraph;
    const height = DialogueGraph.height(entry);
    const markup = [];
    const attrs = { root: { cursor: 'pointer', magnet: 'passive' } };
    const shape = (selector, tagName, appearance, className) => {
      markup.push(className ? { selector, tagName, className } : { selector, tagName });
      attrs[selector] = appearance;
    };
    const print = (selector, text, x, y, size, color, wrap, heightLimit) => shape(selector, 'text', {
      x, y, fill: color, fontSize: size, fontFamily: 'Noto Serif, Georgia, serif', textVerticalAnchor: 'top',
      lineHeight: '1.23em',
      text, textWrap: { width: wrap, height: heightLimit + 8, maxLineCount: selector === 'line' ? 3 : 1, ellipsis: true }, pointerEvents: 'none',
    });

    shape('card', 'rect', { width, height, rx: 5, fill: 'var(--surface)', stroke: selected ? 'var(--accent-strong)' : 'var(--line-strong)', strokeWidth: selected ? 2 : 1 });
    shape('rule', 'path', { d: `M 1 ${headerHeight} H ${width - 1}`, stroke: 'var(--line-strong)', pointerEvents: 'none' });
    print('title', entry.id, 12, 7, 14, 'var(--ink)', role ? width - 80 : width - 24, 19);
    if (role) print('role', role, width - 57, 9, 11, role === 'END' ? 'var(--ink-soft)' : 'var(--accent-strong)', 48, 16);
    print('speaker', speaker, 12, 42, 11, 'var(--accent-strong)', width - 24, 16);
    print('line', entry.text.trim() || 'Write a line of dialogue…', 12, 61, 13, entry.text.trim() ? 'var(--ink)' : 'var(--muted)', width - 32, 64);
    shape('input', 'circle', { cx: 0, cy: inputY, r: 5, fill: 'var(--ink-soft)', stroke: 'var(--bg-deep)', magnet: 'passive' }, 'node-input');

    // At overview scale even two adjacent replies can be closer than a
    // fingertip. Leave link anchors intact and show one target for the group.
    const count = entry.choices.length;
    const overviewText = { fontFamily: 'Noto Serif, Georgia, serif', textAnchor: 'middle',
      textVerticalAnchor: 'middle', pointerEvents: 'none' };
    shape('overviewTitle', 'text', { ...overviewText, x: width / 2, y: count ? 60 : height / 2,
      fill: 'var(--ink)', text: entry.id }, 'overview-title');
    if (count) {
      const start = DialogueGraph.replyY(0), end = DialogueGraph.replyY(count - 1);
      const cy = (start + end) / 2;
      shape('spine', 'path', { d: `M ${width} ${start} V ${end}`, stroke: 'var(--accent)' }, 'port-spine');
      shape('stack', 'circle', { cx: width, cy, r: 10, fill: 'var(--accent)', stroke: 'var(--bg-deep)', cursor: 'zoom-in' }, 'port-stack');
      shape('stackCount', 'text', { ...overviewText, x: width, y: cy, fill: 'var(--bg-deep)', text: String(count) }, 'port-count');
    }

    entry.choices.forEach((reply, index) => {
      const y = DialogueGraph.replyY(index);
      shape(`row${index}`, 'rect', {
        x: 2, y: y - 14, width: width - 4, height: 28, fill: chosen === index ? 'var(--accent-soft)' : 'transparent',
      }, 'reply-row');
      shape(`divider${index}`, 'path', { d: `M 1 ${y - 15} H ${width - 1}`, stroke: 'var(--line-strong)', pointerEvents: 'none' });
      const mark = reply.routes?.length ? 'If / else' : reply.when ? 'If' : reply.effects?.length ? 'Then' : '';
      const reserve = mark === 'If / else' ? 62 : mark === 'Then' ? 46 : mark ? 30 : 10;
      if (mark) print(`ruleMark${index}`, mark, width - reserve, y - 6, 11, 'var(--accent-strong)', reserve - 5, 18);
      const suffix = reply.next === null && !reply.routes?.length ? '  ·  End' : '';
      print(`reply${index}`, `${reply.text.trim() || 'Untitled reply'}${suffix}`, 12, y - 6, 12,
        chosen === index ? 'var(--accent-strong)' : 'var(--ink)', width - reserve - 18, 18);
      shape(`port${index}`, 'circle', {
        cx: width, cy: y, r: 7, fill: reply.next === null ? 'var(--surface)' : 'var(--accent)',
        stroke: 'var(--accent)', strokeWidth: 1.5, cursor: 'crosshair', magnet: true, 'data-reply': index,
      }, 'reply-port');
    });

    return {
      type: 'dialogue.Node', nodeId: entry.id, rows: entry.choices.length, position: { ...entry.position },
      size: { width, height }, markup, attrs, z: 3,
    };
  }

  link(nodeId, index, draft, routeIndex = -1) {
    const color = 'var(--accent)';
    const link = new joint.shapes.standard.Link({
      draft, reply: { nodeId, index, routeIndex }, z: 1,
      attrs: {
        root: { cursor: 'pointer', title: routeIndex < 0 ? 'Default answer' : `Alternate answer ${routeIndex + 1}` },
        line: {
          stroke: color, strokeWidth: 2, strokeDasharray: routeIndex < 0 ? 'none' : '6 4',
          targetMarker: { type: 'path', d: 'M 8 -4 0 0 8 4 Z', fill: color, stroke: 'none' },
        },
      },
    });
    // Keep the dashed section visible when several answers run alongside
    // the same column of nodes. The fallback stays on its usual track.
    if (routeIndex >= 0) link.router('manhattan', {
      startDirections: ['right'], endDirections: ['left'],
      padding: { top: 16, bottom: 16, left: 36 + Math.min(routeIndex, 2) * 12, right: 16 },
    });
    return link;
  }

  bindNavigation() {
    let pan;
    this.viewport.addEventListener('pointerdown', (event) => {
      if (event.pointerType === 'touch') return;
      if (event.button !== 1 && (event.button !== 0 || event.target.closest('.joint-cell'))) return;
      pan = { id: event.pointerId, x: event.clientX, y: event.clientY, ...this.paper.translate() };
      this.viewport.setPointerCapture(event.pointerId);
      this.viewport.classList.add('panning');
      event.preventDefault();
      event.stopPropagation();
    }, true);
    this.viewport.addEventListener('pointermove', (event) => {
      if (pan?.id === event.pointerId) this.panTo(pan.tx + event.clientX - pan.x, pan.ty + event.clientY - pan.y);
    });
    this.viewport.addEventListener('lostpointercapture', event => {
      if (pan?.id !== event.pointerId) return;
      pan = null;
      this.viewport.classList.remove('panning');
    });
    this.viewport.addEventListener('wheel', (event) => {
      event.preventDefault();
      const delta = event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? this.viewport.clientHeight : 1);
      this.setZoom(this.zoom * Math.exp(-Math.max(-100, Math.min(100, delta)) * .0015),
        this.paper.clientToLocalPoint(event.clientX, event.clientY));
    }, { passive: false });
    this.viewport.addEventListener('auxclick', (event) => event.preventDefault());
  }

  centerPoint() {
    const bounds = this.viewport.getBoundingClientRect();
    return this.paper.clientToLocalPoint(bounds.left + bounds.width / 2, bounds.top + bounds.height / 2);
  }

  setZoom(value, anchor = this.centerPoint()) {
    this.fitted = false;
    this.zoom = Math.max(this.minZoom, Math.min(2, value));
    this.paper.scaleUniformAtPoint(this.zoom, anchor);
    this.actions.zoom(this.zoom);
    this.updateOverview();
  }

  focusReplies(cell, index = Math.floor(cell.get('rows') / 2)) {
    this.setZoom(1);
    const { x, y } = cell.position();
    const half = this.viewport.clientHeight / 2;
    const focus = Math.min(cell.size().height / 2, half - 12);
    this.center(x + DialogueGraph.width / 2, y + Math.max(focus, DialogueGraph.replyY(index) - half + 32));
  }

  updateOverview(redraw = false) {
    const overview = this.touch.matches && this.zoom < (this.viewport.clientWidth <= 780 ? .6 : .5);
    this.overview = overview;
    this.viewport.classList.toggle('overview', overview);
    this.viewport.style.setProperty('--graph-inverse', 1 / this.zoom);
    if (!overview) {
      this.labelWidth = null;
      return;
    }
    // Keep labels legible without allowing long IDs to bleed into other cards.
    const width = Math.floor(DialogueGraph.width * this.zoom);
    if (!redraw && this.labelWidth === width) return;
    this.labelWidth = width;
    const ctx = this.measure ??= document.createElement('canvas').getContext('2d');
    ctx.font = Math.min(11, 86 * this.zoom) + 'px "Noto Serif", Georgia, serif';
    const available = width - Math.min(10, width * .2);
    for (const [id, cell] of this.cards) {
      const title = this.paper.findViewByModel(cell)?.findNode('overviewTitle')?.firstElementChild;
      if (!title) continue;
      let label = id;
      if (ctx.measureText(id).width > available) {
        let length = Math.min(id.length - 1, 32);
        while (length > 1 && ctx.measureText(id.slice(0, length) + '…').width > available) length--;
        label = id.slice(0, length) + '…';
      }
      if (title.textContent !== label) title.textContent = label;
    }
  }

  panTo(x, y) {
    this.fitted = false;
    this.paper.translate(x, y);
  }

  center(x, y) {
    const { clientWidth: width, clientHeight: height } = this.viewport;
    this.viewSize = { width, height };
    this.panTo(width / 2 - x * this.zoom, height / 2 - y * this.zoom);
  }

  resize() {
    const { clientWidth: width, clientHeight: height } = this.viewport;
    if (!width || !height) return;
    const last = this.viewSize;
    this.viewSize = { width, height };
    this.paper.setDimensions(width, height);
    if (this.fitted) return this.fit();
    this.updateOverview();
    if (!last) return;
    const { tx, ty } = this.paper.translate();
    this.panTo(tx + (width - last.width) / 2, ty + (height - last.height) / 2);
  }

  fit() {
    const { clientWidth: width, clientHeight: height } = this.viewport;
    if (!width || !height || !this.cards.size) return;
    // Manhattan routes can extend past the outermost nodes. Measure their
    // actual paths, excluding zoom-dependent labels and touch targets.
    let bounds = this.graph.getCellsBBox(this.graph.getElements());
    for (const link of this.links.values()) {
      const line = this.paper.findViewByModel(link)?.findNode('line');
      if (line) bounds = bounds.union(line.getBBox());
    }
    const padding = Math.min(24, width / 10, Math.max(12, height / 16));
    const scale = Math.min(1, (width - 2 * padding) / bounds.width, (height - 2 * padding) / bounds.height);
    this.minZoom = Math.min(.15, scale);
    this.setZoom(scale);
    this.center(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    this.fitted = true;
  }
}
