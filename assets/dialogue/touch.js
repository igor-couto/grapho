'use strict';

// Own the complete touch sequence. JointJS handles mouse input, but its
// single-pointer touch drag can commit a move as a second finger goes down.
function bindGraphTouch(graph) {
  const { viewport, paper, actions } = graph;
  const fingers = new Map();
  let press, pinch;
  const local = p => paper.clientToLocalPoint(p.x, p.y);
  const position = e => ({ x: e.clientX, y: e.clientY });
  const distance = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);
  const midpoint = (a, b) => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });

  // Use screen pixels for the hit area. If several rows are in range,
  // choose the closest centre, never the last circle in SVG paint order.
  function hit(p, target) {
    const point = local(p);
    const touched = paper.findView(target)?.model;
    // At very small scales the node centre can be inside the hit area of
    // several adjacent ports. Give the visible card and its label priority.
    if (graph.overview && touched?.isElement() && !target.closest('.port-stack') &&
        point.x < touched.position().x + DialogueGraph.width * .7) return { cell: touched };
    let best = 22, port;
    for (const cell of graph.cards.values()) {
      const count = cell.get('rows');
      if (!count || (graph.overview && touched?.isElement() && cell !== touched)) continue;
      const { x, y } = cell.position();
      const dx = (point.x - x - DialogueGraph.width) * graph.zoom;
      if (Math.abs(dx) > best) continue;
      const offset = point.y - y - DialogueGraph.replyY(0);
      const index = Math.max(0, Math.min(count - 1, Math.round(offset / DialogueGraph.replyHeight)));
      const d = Math.hypot(dx, (offset - index * DialogueGraph.replyHeight) * graph.zoom);
      if (d <= best) {
        best = d;
        port = { cell, index, port: true };
      }
    }
    if (port) return port;
    const cell = touched;
    if (cell?.isLink()) return { link: cell.get('reply') };
    if (!cell) return {};
    const row = Math.floor((point.y - cell.position().y - DialogueGraph.headerHeight -
      DialogueGraph.bodyHeight) / DialogueGraph.replyHeight);
    const index = row >= 0 && row < cell.get('rows') ? row : undefined;
    return { cell, index };
  }

  function tap({ cell, link, index, port }) {
    if (link) return actions.select(link.nodeId, link.index, link.routeIndex);
    if (!cell) return;
    if (port && graph.overview) return graph.focusReplies(cell, index);
    actions.select(cell.get('nodeId'), graph.overview ? undefined : index);
  }

  function targetAt(p) {
    const rect = viewport.getBoundingClientRect();
    if (p.x < rect.left || p.x >= rect.right || p.y < rect.top || p.y >= rect.bottom) return;
    const point = local(p);
    let best = 16 / graph.zoom, target;
    for (const cell of graph.cards.values()) {
      const { x, y, width, height } = cell.getBBox();
      const row = Math.round((point.y - y - DialogueGraph.replyY(0)) / DialogueGraph.replyHeight);
      if (row >= 0 && row < cell.get('rows') && Math.hypot(point.x - x - width,
          point.y - y - DialogueGraph.replyY(row)) * graph.zoom <= 12) return;
      const d = Math.hypot(Math.max(x - point.x, 0, point.x - x - width),
        Math.max(y - point.y, 0, point.y - y - height));
      if (d <= best) {
        best = d;
        target = cell;
      }
    }
    return { target, point };
  }

  function preview(p) {
    const { cell, index } = press;
    if (!press.wire) {
      const link = graph.link(cell.get('nodeId'), index, true);
      link.router('normal');
      link.source({ id: cell.id, selector: 'port' + index, connectionPoint: { name: 'anchor' } });
      link.target(local(p));
      graph.graph.addCell(link);
      press.wire = link;
    }
    const drop = targetAt(p);
    const target = drop?.target;
    const view = target && target !== cell ? paper.findViewByModel(target).el : null;
    press.highlight?.classList.remove('touch-target');
    press.highlight = view;
    view?.classList.add('touch-target');
    press.wire.target(view ? { id: target.id, selector: 'input' } : local(p));
  }

  // On a phone the destination is often offscreen. Let a held wire scroll
  // the graph under the finger, slowing down towards the inside of the edge.
  function followEdge(p) {
    const rect = viewport.getBoundingClientRect();
    const velocity = (d, span) => Math.max(0, 1 - d / 34) - Math.max(0, 1 - (span - d) / 34);
    const x = velocity(p.x - rect.left, rect.width), y = velocity(p.y - rect.top, rect.height);
    press.edge = null;
    if ((!x && !y) || p.x < rect.left || p.x >= rect.right || p.y < rect.top || p.y >= rect.bottom) return;
    press.edge = { x, y, p };
    if (press.frame) return;
    let last = performance.now() + 150;
    function tick(now) {
      if (!press?.edge) {
        if (press) press.frame = null;
        return;
      }
      if (now > last) {
        const { x, y, p } = press.edge;
        const { tx, ty } = paper.translate();
        const step = Math.min(40, now - last) * .44;
        graph.panTo(tx + x * step, ty + y * step);
        preview(p);
        last = now;
      }
      press.frame = requestAnimationFrame(tick);
    }
    press.frame = requestAnimationFrame(tick);
  }

  function finish(p) {
    const was = press;
    press = null;
    if (!was) return;
    clearTimeout(was.timer);
    cancelAnimationFrame(was.frame);
    was.highlight?.classList.remove('touch-target');
    was.wire?.remove();
    const { cell, origin, mode, index } = was;
    if (mode === 'move') {
      const end = cell.position();
      if (!p || !was.dragged) cell.position(origin.x, origin.y);
      else if (end.x !== origin.x || end.y !== origin.y) actions.move(cell.get('nodeId'), end);
    } else if (p && was.wire) {
      const drop = targetAt(p);
      if (!drop || drop.target === cell) return;
      if (!drop.target && (was.edge || distance(p, was.start) < 40)) return;
      const next = drop.target?.get('nodeId');
      const point = { x: Math.round(drop.point.x), y: Math.round(drop.point.y - DialogueGraph.inputY) };
      actions.connect(cell.get('nodeId'), index, next, next ? undefined : point);
    } else if (p && !mode) tap(was);
  }

  function startPinch() {
    const [a, b] = fingers.values();
    pinch = { anchor: local(midpoint(a, b)), zoom: graph.zoom, span: Math.max(distance(a, b), 1) };
  }

  function down(event) {
    if (event.pointerType !== 'touch') return;
    event.preventDefault();
    viewport.setPointerCapture(event.pointerId);
    const p = position(event);
    fingers.set(event.pointerId, p);
    if (fingers.size > 1) {
      finish(null);
      if (fingers.size === 2) startPinch();
      return;
    }
    press = { ...hit(p, event.target), start: p, ...paper.translate() };
    if (press.cell && !press.port && !graph.overview) {
      press.timer = setTimeout(() => {
        press.mode = 'move';
        press.origin = press.cell.position();
        press.highlight = paper.findViewByModel(press.cell).el;
        press.highlight.classList.add('touch-target');
      }, 350);
    }
  }

  function move(event) {
    if (!fingers.has(event.pointerId)) return;
    const p = position(event);
    fingers.set(event.pointerId, p);
    if (pinch) {
      const [a, b] = fingers.values();
      const centre = midpoint(a, b);
      const rect = viewport.getBoundingClientRect();
      graph.setZoom(pinch.zoom * distance(a, b) / pinch.span, pinch.anchor);
      graph.panTo(centre.x - rect.left - pinch.anchor.x * graph.zoom,
        centre.y - rect.top - pinch.anchor.y * graph.zoom);
      return;
    }
    if (!press || (!press.dragged && distance(p, press.start) < 8)) return;
    press.dragged = true;
    clearTimeout(press.timer);
    press.mode ??= press.port && !graph.overview ? 'connect' : 'pan';
    const dx = p.x - press.start.x, dy = p.y - press.start.y;
    if (press.mode === 'connect') {
      preview(p);
      followEdge(p);
    } else if (press.mode === 'move') {
      press.cell.position(Math.round(press.origin.x + dx / graph.zoom), Math.round(press.origin.y + dy / graph.zoom));
    } else graph.panTo(press.tx + dx, press.ty + dy);
  }

  function end(event) {
    if (!fingers.delete(event.pointerId)) return;
    if (pinch) {
      // The final finger of a pinch cannot become a tap or an edit.
      if (fingers.size >= 2) startPinch();
      else pinch = null;
      return;
    }
    finish(event.type === 'pointerup' ? position(event) : null);
  }

  function cancel() {
    fingers.clear();
    pinch = null;
    finish(null);
  }

  viewport.addEventListener('pointerdown', down, true);
  viewport.addEventListener('pointermove', move, true);
  for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) viewport.addEventListener(type, end, true);
  viewport.addEventListener('touchstart', event => {
    event.stopPropagation();
    event.preventDefault();
  }, { capture: true, passive: false });
  viewport.addEventListener('contextmenu', event => {
    if (fingers.size) event.preventDefault();
  });
  window.addEventListener('blur', cancel);
  document.addEventListener('visibilitychange', () => { if (document.hidden) cancel(); });
}
