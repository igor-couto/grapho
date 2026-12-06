const SVG_NS = "http://www.w3.org/2000/svg";
export const DRAWING_COORDINATE_LIMIT = 65535;
const SQUARE_VIEW = { left: 0, top: 0, right: 1000, bottom: 1000 };
const SCENE_BOUNDS = {
  left: -DRAWING_COORDINATE_LIMIT, top: -DRAWING_COORDINATE_LIMIT,
  right: DRAWING_COORDINATE_LIMIT, bottom: DRAWING_COORDINATE_LIMIT,
};
const TEXT_SIZES = { s: 24, m: 32, l: 44, xl: 60 };
const TEXT_SCALE_MIN = 0.25;
const TEXT_SCALE_MAX = 16;
const TEXT_FAMILIES = {
  normal: 'Inter, "Segoe UI", system-ui, sans-serif',
  hand_drawn: 'Kalam, "Segoe Print", cursive',
  code: 'ui-monospace, "Cascadia Mono", "SFMono-Regular", Consolas, monospace',
};
let textContext;

export function isStyledShape(type) {
  return type === "rectangle" || type === "diamond" || type === "ellipse";
}

export function isRotatable(type) {
  return type === "text" || type === "pencil" || type === "image" || isStyledShape(type);
}

export function elementAngle(element) {
  return Number.isFinite(element.angle) ? element.angle : 0;
}

function svg(tag, attributes) {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
  return node;
}

function boundsOf(points) {
  let [[left, top]] = points;
  let right = left, bottom = top;
  for (const [x, y] of points) {
    left = Math.min(left, x);
    top = Math.min(top, y);
    right = Math.max(right, x);
    bottom = Math.max(bottom, y);
  }
  return { left, top, right, bottom };
}

function centerOf({ left, top, right, bottom }) {
  return [(left + right) / 2, (top + bottom) / 2];
}

export function rotatePoint([x, y], [centerX, centerY], angle) {
  if (!angle) return [x, y];
  const cos = Math.cos(angle), sin = Math.sin(angle);
  const dx = x - centerX, dy = y - centerY;
  return [centerX + dx * cos - dy * sin, centerY + dx * sin + dy * cos];
}

export function normalizeAngle(angle) {
  let next = angle % (Math.PI * 2);
  if (next <= -Math.PI) next += Math.PI * 2;
  else if (next > Math.PI) next -= Math.PI * 2;
  return next;
}

// A scene stores rotation around the element's own bounds centre, so the
// element's coordinates and every other geometry helper stay unrotated.
export function elementCenter(element) {
  return centerOf(elementBounds(element));
}

// A mirror flip is stored as a flag, not written into the coordinates: the
// element keeps its geometry and is reflected around its own bounds centre
// wherever it is painted, picked, moved, or resized.
function flipLocalPoint(element, [x, y], center = elementCenter(element)) {
  return [
    element.flip_x ? 2 * center[0] - x : x,
    element.flip_y ? 2 * center[1] - y : y,
  ];
}

function flipRelativeVector(element, [x, y]) {
  return [element.flip_x ? -x : x, element.flip_y ? -y : y];
}

function rotateVector([x, y], angle) {
  if (!angle) return [x, y];
  const cos = Math.cos(angle), sin = Math.sin(angle);
  return [x * cos - y * sin, x * sin + y * cos];
}

// The world-space direction of a vector written in the element's own frame.
function elementWorldVector(element, [x, y]) {
  return rotateVector(flipRelativeVector(element, [x, y]), elementAngle(element));
}

export function elementWorldPoint(element, point) {
  const center = elementCenter(element);
  const offset = elementWorldVector(element, [point[0] - center[0], point[1] - center[1]]);
  return [center[0] + offset[0], center[1] + offset[1]];
}

export function elementLocalPoint(element, point) {
  const center = elementCenter(element);
  const angle = elementAngle(element);
  return flipLocalPoint(element, rotatePoint(point, center, -angle), center);
}

// The SVG transform that paints an element: its stored rotation around the
// bounds centre, and a mirror of that frame when the element carries a flip.
export function elementTransform(element) {
  const center = elementCenter(element);
  const steps = [];
  const angle = elementAngle(element);
  if (angle) steps.push(`rotate(${angle * 180 / Math.PI} ${center[0]} ${center[1]})`);
  if (element.flip_x || element.flip_y) {
    steps.push(`translate(${element.flip_x ? 2 * center[0] : 0} ${element.flip_y ? 2 * center[1] : 0})`);
    steps.push(`scale(${element.flip_x ? -1 : 1} ${element.flip_y ? -1 : 1})`);
  }
  return steps.join(" ");
}

// A mirror flip is a display property, so flipping twice returns the element
// to exactly the fields it had before.
export function flipElement(element, axis) {
  const key = axis === "vertical" ? "flip_y" : "flip_x";
  const next = { ...element };
  if (element[key]) delete next[key];
  else next[key] = true;
  return next;
}

export function elementWorldBounds(element) {
  const box = elementBounds(element);
  const angle = elementAngle(element);
  if (!angle) return box;
  const center = centerOf(box);
  return boundsOf(corners(box).map(point => rotatePoint(point, center, angle)));
}

export function elementWithAngle(element, angle) {
  const next = { ...element };
  const normalized = normalizeAngle(angle);
  if (Math.abs(normalized) < 1e-9) delete next.angle;
  else next.angle = normalized;
  return next;
}

function arrowhead(kind, [x, y], [tipX, tipY], size) {
  const dx = tipX - x, dy = tipY - y;
  const length = Math.hypot(dx, dy);
  if (kind === "none" || !length) return [];
  const back = kind === "bar" ? 0 : size / length;
  const half = size * 0.48 / length;
  const baseX = tipX - dx * back, baseY = tipY - dy * back;
  const left = [baseX - dy * half, baseY + dx * half];
  const right = [baseX + dy * half, baseY - dx * half];
  if (kind === "bar") return [left, right];
  const points = [left, [tipX, tipY], right];
  if (kind === "triangle") points.push(left);
  return points;
}

// A bend is a point the shaft passes through at its middle. The quadratic
// control point behind it is derived so the curve reaches the bend at t = 0.5,
// which lets one drag set the whole curvature instead of just a handle offset.
function bendControl({ start, end, bend }) {
  return [
    2 * bend[0] - (start[0] + end[0]) / 2,
    2 * bend[1] - (start[1] + end[1]) / 2,
  ];
}

function curvePathData({ start, end, bend }) {
  const [controlX, controlY] = bendControl({ start, end, bend });
  return `M${start[0]} ${start[1]}Q${controlX} ${controlY} ${end[0]} ${end[1]}`;
}

function sampleSegment(start, end, roughness, control) {
  if (!roughness && !control) return [start, end];
  const [x, y] = start;
  const dx = end[0] - x, dy = end[1] - y;
  const length = Math.hypot(dx, dy);
  if (!length) return [start, end];
  const steps = control ? Math.min(24, Math.max(4, Math.ceil(Math.sqrt(length)) * 2)) : 8;
  const middle = control ?? [x + dx / 2, y + dy / 2];
  const amplitude = Math.min(length / 12, 3 * roughness) / length;
  return Array.from({ length: steps + 1 }, (_, i) => {
    const t = i / steps;
    const from = (1 - t) ** 2;
    const through = 2 * t * (1 - t);
    const to = t ** 2;
    const wave = Math.sin(t * Math.PI * 2) * amplitude;
    return [
      x * from + middle[0] * through + end[0] * to - dy * wave,
      y * from + middle[1] * through + end[1] * to + dx * wave,
    ];
  });
}

function arrowPaths({ start, end, bend, style = {} }) {
  const { route, roughness = 0, start_head: startHead = "none", end_head: endHead = "arrow" } = style;
  const dx = end[0] - start[0], dy = end[1] - start[1];
  const length = Math.hypot(dx, dy);
  if (!length) return [[start, end]];
  const midX = (start[0] + end[0]) / 2, midY = (start[1] + end[1]) / 2;
  let shaft;
  if (bend) {
    shaft = sampleSegment(start, end, roughness, bendControl({ start, end, bend }));
  } else if (route === "elbow" && dx && dy) {
    const corners = Math.abs(dx) >= Math.abs(dy)
      ? [[midX, start[1]], [midX, end[1]]]
      : [[start[0], midY], [end[0], midY]];
    const [first, second] = corners;
    shaft = sampleSegment(start, first, roughness)
      .concat(sampleSegment(first, second, roughness).slice(1), sampleSegment(second, end, roughness).slice(1));
  } else if (route === "curved") {
    const bulge = Math.min(0.36, 160 / length);
    const control = [midX - dy * bulge, midY + dx * bulge];
    // Bend inward when the default direction would cross the scene origin.
    if (start.every(coordinate => coordinate >= 0) && end.every(coordinate => coordinate >= 0)
        && control.some(coordinate => coordinate < 0)) {
      control[0] = midX + dy * bulge;
      control[1] = midY - dx * bulge;
    }
    shaft = sampleSegment(start, end, roughness, control);
  } else {
    shaft = sampleSegment(start, end, roughness);
  }
  const size = Math.min(18, length / 2);
  const heads = [arrowhead(startHead, shaft[1], start, size), arrowhead(endHead, shaft.at(-2), end, size)];
  return [shaft, ...heads.filter(head => head.length)];
}

function corners({ left, top, right, bottom }) {
  return [[left, top], [right, top], [right, bottom], [left, bottom]];
}

function diamondCorners({ left, top, right, bottom }) {
  const midX = (right + left) / 2, midY = (bottom + top) / 2;
  return [[midX, top], [right, midY], [midX, bottom], [left, midY]];
}

function pathData(points) {
  return "M" + points.map(([x, y]) => x + " " + y).join("L");
}

function toward([x, y], [otherX, otherY], distance) {
  const length = Math.hypot(otherX - x, otherY - y);
  return [x + (otherX - x) * distance / length, y + (otherY - y) * distance / length];
}

function lineVertices({ start, end, vertices = [] }) {
  return [start, ...vertices, end];
}

function lineOutline(element) {
  const { closed, style = {} } = element;
  // A line with a bend is one smooth curve; intermediate vertices only come
  // from click-to-draw lines, so the two never combine.
  if (element.bend && !element.vertices?.length) {
    return sampleSegment(element.start, element.end, style.roughness ?? 0, bendControl(element));
  }
  const points = lineVertices(element).filter(([x, y], i, vertices) =>
    i === 0 || x !== vertices[i - 1][0] || y !== vertices[i - 1][1]);
  const first = points[0];
  if (closed && points.length > 1 && first.every((value, i) => value === points.at(-1)[i])) points.pop();
  if (points.length < 2) return [first, first];
  const lastSegment = closed ? points.length : points.length - 1;
  const joins = points.map((point, i) => {
    if (style.edges !== "rounded" || (!closed && (i === 0 || i === lastSegment))) {
      return { incoming: point, outgoing: point };
    }
    const previous = points.at(i - 1);
    const next = points[(i + 1) % points.length];
    const radius = Math.min(18,
      Math.hypot(point[0] - previous[0], point[1] - previous[1]) / 3,
      Math.hypot(point[0] - next[0], point[1] - next[1]) / 3);
    return { incoming: toward(point, previous, radius), outgoing: toward(point, next, radius) };
  });
  const outline = [joins[0].incoming];
  for (let i = 0; i < lastSegment; i++) {
    const { incoming, outgoing } = joins[i];
    if (incoming !== outgoing) {
      for (const point of sampleSegment(incoming, outgoing, 0, points[i]).slice(1)) outline.push(point);
    }
    const next = joins[(i + 1) % joins.length].incoming;
    for (const point of sampleSegment(outgoing, next, style.roughness ?? 0).slice(1)) outline.push(point);
  }
  return outline;
}

function polygonOutline(vertices, radius, roughness) {
  const incoming = vertices.map((point, i) => toward(point, vertices.at(i - 1), radius));
  const outgoing = vertices.map((point, i) => toward(point, vertices[(i + 1) % vertices.length], radius));
  let path = "M" + incoming[0].join(" ");
  vertices.forEach((point, i) => {
    if (radius) path += "Q" + point.join(" ") + " " + outgoing[i].join(" ");
    const [x, y] = outgoing[i];
    const end = incoming[(i + 1) % vertices.length];
    const dx = end[0] - x;
    const dy = end[1] - y;
    if (roughness) {
      const length = Math.hypot(dx, dy);
      const wobble = Math.min(0.15, 4 * roughness / length) * (i % 2 ? -1 : 1);
      const first = [x + dx / 3 - dy * wobble, y + dy / 3 + dx * wobble];
      const second = [x + dx * 2 / 3 + dy * wobble, y + dy * 2 / 3 - dx * wobble];
      path += "C" + first.join(" ") + " " + second.join(" ") + " " + end.join(" ");
    } else {
      path += "L" + end.join(" ");
    }
  });
  return path + "Z";
}

function sketchEllipse(cx, cy, rx, ry, roughness) {
  const x = rx * 0.552;
  const y = ry * 0.552;
  const wobble = Math.min(4, Math.min(rx, ry) * 0.05) * roughness;
  return `M ${cx} ${cy - ry}
    C ${cx + x} ${cy - ry + wobble} ${cx + rx + wobble} ${cy - y} ${cx + rx} ${cy}
    C ${cx + rx - wobble} ${cy + y} ${cx + x} ${cy + ry + wobble} ${cx} ${cy + ry}
    C ${cx - x} ${cy + ry - wobble} ${cx - rx - wobble} ${cy + y} ${cx - rx} ${cy}
    C ${cx - rx + wobble} ${cy - y} ${cx - x} ${cy - ry - wobble} ${cx} ${cy - ry} Z`;
}

function renderShape(type, box, width, height, style = {}) {
  const roughness = style.roughness ?? 0;
  const radius = style.edges === "rounded" ? Math.min(18, width * 0.18, height * 0.18) : 0;
  if (type === "ellipse") {
    const rx = width / 2, ry = height / 2;
    const cx = box.left + rx, cy = box.top + ry;
    return roughness ? svg("path", { d: sketchEllipse(cx, cy, rx, ry, roughness) })
      : svg("ellipse", { cx, cy, rx, ry });
  }
  if (type === "rectangle" && !roughness) {
    return svg("rect", { x: box.left, y: box.top, width, height, rx: radius });
  }
  const vertices = type === "diamond" ? diamondCorners(box) : corners(box);
  return svg("path", { d: polygonOutline(vertices, radius, roughness) });
}

// A label is sized by its font preset times an optional scale, so dragging a
// corner grows every line together instead of stretching the text out of shape.
function textScaleValue(scale) {
  return Number.isFinite(scale) && scale > 0 ? clamp(scale, TEXT_SCALE_MIN, TEXT_SCALE_MAX) : 1;
}

function withTextScale(element, scale) {
  const next = { ...element };
  const rounded = Math.round(clamp(scale, TEXT_SCALE_MIN, TEXT_SCALE_MAX) * 1000) / 1000;
  if (rounded === 1) delete next.scale;
  else next.scale = rounded;
  return next;
}

export function drawingTextLayout({ text, style, scale }) {
  const fontSize = TEXT_SIZES[style?.font_size ?? "s"] * textScaleValue(scale);
  const fontFamily = TEXT_FAMILIES[style?.font_family ?? "normal"];
  const lineHeight = fontSize * 1.25;
  const align = style?.text_align ?? "left";
  const lines = text.split("\n");
  textContext ??= document.createElement("canvas").getContext("2d");
  textContext.font = fontSize + "px " + fontFamily;
  let width = 0;
  for (const line of lines) width = Math.max(width, textContext.measureText(line).width);
  return { fontSize, fontFamily, lineHeight, align, lines, width, height: lines.length * lineHeight };
}

function renderText(element) {
  const { at: [x, y], style } = element;
  const { fontSize, fontFamily, lineHeight, align, lines, width, height } = drawingTextLayout(element);
  const anchors = { left: "start", center: "middle", right: "end" };
  const textX = x + ({ left: 0, center: width / 2, right: width })[align];
  const fill = style?.fill;
  const border = style?.border;
  const attributes = {
    "font-size": fontSize, "font-family": fontFamily, "text-anchor": anchors[align],
    fill: style?.stroke ?? "currentColor", stroke: "none",
  };
  // A background or border is part of the label, so it fades with the writing
  // as one object rather than sitting under a transparent one.
  if (!fill && !border) attributes.opacity = (style?.opacity ?? 100) / 100;
  const node = svg("text", attributes);
  node.setAttributeNS("http://www.w3.org/XML/1998/namespace", "xml:space", "preserve");
  lines.forEach((line, index) => {
    const span = svg("tspan", { x: textX, y: y + fontSize + index * lineHeight });
    span.textContent = line;
    node.append(span);
  });
  if (!fill && !border) return node;
  // The ink group paints with an inherited stroke, so an undecorated box has
  // to say "none" explicitly instead of inheriting an ink outline.
  const box = { x, y, width, height, fill: fill ?? "none", stroke: border ?? "none" };
  if (border) {
    box["stroke-width"] = strokeWidth(style);
    // The outline keeps the same screen weight as a shape's stroke at any zoom.
    box["vector-effect"] = "non-scaling-stroke";
  }
  const group = svg("g", { opacity: (style.opacity ?? 100) / 100 });
  group.append(svg("rect", box), node);
  return group;
}

function strokeWidth(style) {
  return [1.5, 2.5, 5][(style?.width ?? 2) - 1];
}

export function simulatedPencilPressure([x, y], [nextX, nextY], unitsPerPixel = 1) {
  return Math.round(255 / (1 + Math.hypot(nextX - x, nextY - y) / (8 * unitsPerPixel)));
}

function pressureOutline({ points, pressures, style }, unitsPerPixel) {
  const width = strokeWidth(style) * unitsPerPixel;
  const radiusFor = pressure => width * (0.4 + 1.2 * pressure / 255) / 2;
  let radius = radiusFor(pressures?.[0] ?? 128);
  if (points.length === 1) {
    const [x, y] = points[0];
    return `M${x + radius} ${y}a${radius} ${radius} 0 1 0 ${-2 * radius} 0a${radius} ${radius} 0 1 0 ${2 * radius} 0Z`;
  }
  const firstRadius = radius;
  const left = [], right = [];
  for (let i = 0; i < points.length; i++) {
    const point = points[i];
    const previous = points[Math.max(0, i - 1)];
    const next = points[Math.min(i + 1, points.length - 1)];
    if (i) radius = 0.48 * radius + 0.52 * radiusFor(pressures?.[i] ?? simulatedPencilPressure(previous, point));
    let dx = next[0] - previous[0], dy = next[1] - previous[1];
    if (!dx && !dy) {
      dx = point[0] - previous[0];
      dy = point[1] - previous[1];
    }
    const scale = radius / (Math.hypot(dx, dy) || 1);
    const [x, y] = point;
    left.push([x - dy * scale, y + dx * scale]);
    right.push([x + dy * scale, y - dx * scale]);
  }
  const endCap = `A${radius} ${radius} 0 0 0 ${right.at(-1).join(" ")}`;
  const startCap = `A${firstRadius} ${firstRadius} 0 0 0 ${left[0].join(" ")}`;
  return pathData(left) + endCap + "L" + right.reverse().slice(1).map(point => point.join(" ")).join("L") + startCap + "Z";
}

export function updatePencilStroke(node, element, unitsPerPixel, commands = pathData(element.points)) {
  const shaft = node.lastElementChild ?? node;
  if (element.style?.fill) node.firstElementChild.setAttribute("d", commands + "Z");
  shaft.setAttribute("d", element.style?.pressure === "variable"
    ? pressureOutline(element, unitsPerPixel)
    : commands + (element.points.length === 1 ? "l0 0" : ""));
}

function renderPencil(element, unitsPerPixel) {
  const { style } = element;
  const shaft = svg("path", { "vector-effect": "non-scaling-stroke" });
  let node = shaft;
  if (style?.fill) {
    node = svg("g", {});
    node.append(svg("path", { fill: style.fill, stroke: "none", "fill-rule": "evenodd" }), shaft);
  }
  if (style?.pressure === "variable") {
    shaft.setAttribute("fill", style.stroke ?? "currentColor");
    shaft.setAttribute("stroke", "none");
  }
  updatePencilStroke(node, element, unitsPerPixel);
  return node;
}

function renderImage(element, box, width, height) {
  const { left: x, top: y } = box;
  const rounded = element.style?.edges === "rounded";
  const radius = rounded ? Math.min(width, height) / 8 : 0;
  const label = { role: "img", "aria-label": element.alt || "Image" };
  const attrs = { x, y, width, height, href: element.src };
  if (!element.crop && !rounded) return svg("image", { ...attrs, ...label });

  if (element.crop) {
    const { size: [sourceWidth, sourceHeight], insets: [left, top, right, bottom] } = element.crop;
    const scaleX = width / (sourceWidth - left - right);
    const scaleY = height / (sourceHeight - top - bottom);
    Object.assign(attrs, {
      x: x - left * scaleX, y: y - top * scaleY,
      width: sourceWidth * scaleX, height: sourceHeight * scaleY, preserveAspectRatio: "none",
    });
  }
  const clipId = "drawing-clip-" + element.id;
  const clip = svg("clipPath", { id: clipId });
  clip.append(svg("rect", { x, y, width, height, rx: radius }));
  const group = svg("g", label);
  group.append(clip, svg("image", { ...attrs, "clip-path": `url(#${clipId})` }));
  return group;
}

export function renderElement(element, unitsPerPixel = 1) {
  let node;
  if (element.type === "pencil") {
    node = renderPencil(element, unitsPerPixel);
  } else if (element.type === "text") {
    node = renderText(element);
  } else {
    const { start, end, type } = element;
    const box = boundsOf([start, end]);
    const width = box.right - box.left, height = box.bottom - box.top;
    if (type === "image") {
      node = renderImage(element, box, width, height);
    } else if (type === "arrow") {
      const [shaft, ...heads] = arrowPaths(element);
      // A precise bent shaft is a true quadratic, not its sampled polyline, so
      // the curve stays smooth at any zoom. Sloppy strokes keep their samples.
      const smooth = element.bend && !(element.style?.roughness ?? 0);
      node = svg("g", {});
      node.append(svg("path", {
        d: smooth ? curvePathData(element) : pathData(shaft),
        "vector-effect": "non-scaling-stroke",
      }));
      if (heads.length) {
        node.append(svg("path", {
          d: heads.map(pathData).join(""),
          "stroke-dasharray": "none",
          "vector-effect": "non-scaling-stroke",
        }));
      }
    } else if (type === "line") {
      const smooth = element.bend && !element.closed && !(element.style?.roughness ?? 0);
      node = svg("path", {
        d: (smooth ? curvePathData(element) : pathData(lineOutline(element))) + (element.closed ? "Z" : ""),
        "fill-rule": "evenodd",
        "stroke-linecap": element.style?.edges === "rounded" ? "round" : "butt",
        "stroke-linejoin": element.style?.edges === "rounded" ? "round" : "miter",
      });
    } else if (!width || !height) {
      node = svg("path", { d: pathData([start, end]) });
    } else {
      node = renderShape(type, box, width, height, element.style);
    }
  }
  node.dataset.elementId = element.id;
  node.dataset.type = element.type;
  // The select cursor reads this to leave a locked object's cursor alone.
  if (element.locked) node.dataset.locked = "true";
  if (element.type !== "text") node.setAttribute("vector-effect", "non-scaling-stroke");
  if (element.style && element.type !== "text") {
    const { stroke, fill, pattern, opacity, pressure } = element.style;
    const size = strokeWidth(element.style);
    if (stroke && pressure !== "variable") node.setAttribute("stroke", stroke);
    if (fill && element.type !== "pencil" && (element.type !== "line" || element.closed)) node.setAttribute("fill", fill);
    node.setAttribute("stroke-width", size);
    if (pattern === "dashed") node.setAttribute("stroke-dasharray", `${size * 3} ${size * 2.5}`);
    if (pattern === "dotted") node.setAttribute("stroke-dasharray", `0 ${size * 2.5}`);
    if (opacity !== undefined) node.setAttribute("opacity", opacity / 100);
  }
  const transform = elementTransform(element);
  if (transform) node.setAttribute("transform", transform);
  return node;
}

export function elementBounds(element) {
  if (element.type === "pencil") return boundsOf(element.points);
  if (element.type === "text") {
    const [left, top] = element.at;
    const { width, height } = drawingTextLayout(element);
    return { left, top, right: left + width, bottom: top + height };
  }
  if (element.type === "arrow") return boundsOf(arrowPaths(element).flat());
  if (element.type === "line") return boundsOf(lineVertices(element).concat(lineOutline(element)));
  return boundsOf([element.start, element.end]);
}

function pointAtFraction(points, fraction) {
  const lengths = [];
  let total = 0;
  for (let i = 1; i < points.length; i++) {
    const length = Math.hypot(points[i][0] - points[i - 1][0], points[i][1] - points[i - 1][1]);
    lengths.push(length);
    total += length;
  }
  if (!total) return null;
  let remaining = total * fraction;
  for (let i = 0; i < lengths.length; i++) {
    if (remaining <= lengths[i] || i === lengths.length - 1) {
      const ratio = lengths[i] ? Math.min(1, remaining / lengths[i]) : 0;
      return [
        points[i][0] + (points[i + 1][0] - points[i][0]) * ratio,
        points[i][1] + (points[i + 1][1] - points[i][1]) * ratio,
      ];
    }
    remaining -= lengths[i];
  }
  return null;
}

// The handle that bends a straight arrow or line into a curve. It sits halfway
// along the painted shaft, so a curved route's handle is on its own arc rather
// than on the straight chord. An element that already has points of its own
// (a bend or click-to-draw vertices) offers those points instead, and an elbow
// route is made of fixed right angles that a bend cannot describe.
export function elementMidpoint(element) {
  if (element.type !== "line" && element.type !== "arrow") return null;
  if (element.bend || element.vertices?.length) return null;
  if (element.type === "arrow" && element.style?.route === "elbow") return null;
  return pointAtFraction(element.type === "arrow" ? arrowPaths(element)[0] : lineOutline(element), 0.5);
}

function clamp(value, lower, upper) {
  return Math.max(lower, Math.min(value, upper));
}

export function cropImage(element, crop) {
  const { size: [width, height], insets: [left, top, right, bottom] } = crop;
  const { left: x, top: y, right: endX, bottom: endY } = elementBounds(element);
  const [oldWidth, oldHeight] = element.crop?.size ?? crop.size;
  const [oldLeft, oldTop, oldRight, oldBottom] = element.crop?.insets ?? [0, 0, 0, 0];
  const scaleX = (endX - x) / (oldWidth - oldLeft - oldRight);
  const scaleY = (endY - y) / (oldHeight - oldTop - oldBottom);
  const limit = DRAWING_COORDINATE_LIMIT;
  const nextWidth = Math.max(1, Math.round((width - left - right) * scaleX));
  const nextHeight = Math.max(1, Math.round((height - top - bottom) * scaleY));
  const fit = Math.min(1, 2 * limit / nextWidth, 2 * limit / nextHeight);
  const sizeX = Math.max(1, Math.round(nextWidth * fit));
  const sizeY = Math.max(1, Math.round(nextHeight * fit));
  const startX = clamp(Math.round(x + (left - oldLeft) * scaleX), -limit, limit - sizeX);
  const startY = clamp(Math.round(y + (top - oldTop) * scaleY), -limit, limit - sizeY);
  const next = { ...element, start: [startX, startY], end: [startX + sizeX, startY + sizeY] };
  if (crop.insets.some(Boolean)) next.crop = crop;
  else delete next.crop;
  return next;
}

// Distance to a finite segment, including the one-point stroke left by a tap.
function distanceToSegment([x, y], [x1, y1], [x2, y2]) {
  const dx = x2 - x1, dy = y2 - y1;
  const lengthSq = dx * dx + dy * dy;
  const projection = (x - x1) * dx + (y - y1) * dy;
  if (projection <= 0) return Math.hypot(x - x1, y - y1);
  if (projection >= lengthSq) return Math.hypot(x - x2, y - y2);
  return Math.abs((x - x1) * dy - (y - y1) * dx) / Math.sqrt(lengthSq);
}

function side([ax, ay], [bx, by], [cx, cy]) {
  return (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
}

function segmentsMeet(a, b, c, d, tolerance) {
  // A cross can land far from all four endpoints when the eraser moves quickly.
  if (side(a, b, c) * side(a, b, d) < 0 && side(c, d, a) * side(c, d, b) < 0) return true;
  return distanceToSegment(a, c, d) <= tolerance || distanceToSegment(b, c, d) <= tolerance
    || distanceToSegment(c, a, b) <= tolerance || distanceToSegment(d, a, b) <= tolerance;
}

function insideBox([x, y], { left, top, right, bottom }) {
  return x >= left && x <= right && y >= top && y <= bottom;
}

function insidePolygon([x, y], points) {
  let inside = false;
  for (let i = 0, previous = points.length - 1; i < points.length; previous = i++) {
    const [x1, y1] = points[previous], [x2, y2] = points[i];
    if ((y1 > y) !== (y2 > y) && x < (x2 - x1) * (y - y1) / (y2 - y1) + x1) inside = !inside;
  }
  return inside;
}

export function hitsSegment(element, from, to, tolerance = 6) {
  const angle = elementAngle(element);
  if (angle || element.flip_x || element.flip_y) {
    const center = elementCenter(element);
    // Undo the painted rotation, then the mirror, to test in the element's
    // own frame.
    const local = point => flipLocalPoint(element,
      angle ? rotatePoint(point, center, -angle) : point, center);
    from = local(from);
    to = local(to);
  }
  const arrow = element.type === "arrow" ? arrowPaths(element) : null;
  const line = element.type === "line" ? lineOutline(element) : null;
  const box = arrow ? boundsOf(arrow.flat()) : line ? boundsOf(line) : elementBounds(element);
  if (Math.max(from[0], to[0]) < box.left - tolerance || Math.min(from[0], to[0]) > box.right + tolerance
      || Math.max(from[1], to[1]) < box.top - tolerance || Math.min(from[1], to[1]) > box.bottom + tolerance) return false;

  const near = (a, b) => segmentsMeet(from, to, a, b, tolerance);
  const { type, start, end } = element;
  if (type === "pencil") {
    const points = element.points;
    if (points.length === 1) return distanceToSegment(points[0], from, to) <= tolerance;
    if (element.style?.fill && points.length >= 3 && (insidePolygon(from, points) || near(points.at(-1), points[0]))) return true;
    return points.some((p, i) => i > 0 && near(points[i - 1], p));
  }
  if (line) {
    if (element.closed && element.style?.fill && insidePolygon(from, line)) return true;
    return line.some((point, i) => i > 0 && near(line[i - 1], point));
  }
  if (arrow) return arrow.some(path => path.some((point, i) => i > 0 && near(path[i - 1], point)));

  const rx = (box.right - box.left) / 2, ry = (box.bottom - box.top) / 2;
  const cx = box.left + rx, cy = box.top + ry;
  if (type === "ellipse") {
    if (!rx || !ry) return near(start, end);
    // Scaling the ellipse to a unit circle makes a full segment hit test possible.
    const normalize = ([x, y]) => [(x - cx) / (rx + tolerance), (y - cy) / (ry + tolerance)];
    return distanceToSegment([0, 0], normalize(from), normalize(to)) <= 1;
  }
  let outline;
  if (type === "diamond") {
    if (!rx || !ry) return near(start, end);
    if (Math.abs((from[0] - cx) / rx) + Math.abs((from[1] - cy) / ry) <= 1) return true;
    outline = diamondCorners(box);
  } else {
    if (insideBox(from, box)) return true;
    outline = corners(box);
  }
  return outline.some((p, i) => near(p, outline[(i + 1) % outline.length]));
}

export function hitTest(element, point, tolerance = 6) {
  return hitsSegment(element, point, point, tolerance);
}

function transformPoints(element, transform) {
  if (element.type === "pencil") return { ...element, points: element.points.map(transform) };
  if (element.type === "text") return { ...element, at: transform(element.at) };
  const next = { ...element, start: transform(element.start), end: transform(element.end) };
  if (element.vertices) next.vertices = element.vertices.map(transform);
  if (element.bend) next.bend = transform(element.bend);
  return next;
}

// A dragged midpoint turns the shaft into a curve through that point. A bent
// arrow is a curved arrow, so its stored route follows the bend and the style
// panel can straighten it again.
function withBend(element, point) {
  const next = { ...element, bend: point };
  if (element.type === "arrow") next.style = { ...(element.style ?? {}), route: "curved" };
  return next;
}

export function moveElement(element, dx, dy, view = SQUARE_VIEW) {
  const { left, top, right, bottom } = elementBounds(element);
  // Text may already extend past the page. A drag can bring it back gradually.
  dx = clamp(Math.round(dx), Math.min(0, Math.ceil(view.left - left)), Math.max(0, Math.floor(view.right - right)));
  dy = clamp(Math.round(dy), Math.min(0, Math.ceil(view.top - top)), Math.max(0, Math.floor(view.bottom - bottom)));
  if (!dx && !dy) return element;
  return transformPoints(element, ([x, y]) => [x + dx, y + dy]);
}

export function selectionHandles(element) {
  if (element.type === "line" || element.type === "arrow") {
    const handles = [{ name: "start", point: element.start }];
    (element.vertices ?? []).forEach((point, index) => handles.push({ name: `vertex-${index}`, point }));
    if (element.bend) handles.push({ name: "bend", point: element.bend });
    handles.push({ name: "end", point: element.end });
    // A linear element with more than one segment also carries the frame's
    // corners, which scale the whole path around the opposite corner.
    if (handles.length > 2) {
      const box = elementBounds(element);
      ["nw", "ne", "se", "sw"].forEach((name, index) => handles.push({ name, point: corners(box)[index] }));
    }
    const midpoint = elementMidpoint(element);
    if (midpoint) handles.push({ name: "midpoint", point: midpoint });
    return handles;
  }
  const box = elementBounds(element);
  const points = corners(box);
  if (box.left === box.right && box.top === box.bottom) return [];
  if (box.left === box.right || box.top === box.bottom) {
    return [{ name: "nw", point: points[0] }, { name: "se", point: points[2] }];
  }
  return ["nw", "ne", "se", "sw"].map((name, i) => ({ name, point: points[i] }));
}

// Dragging a label's corner scales its font preset: the measured box follows
// the text, so both axes keep the label's proportions. The corner opposite the
// drag stays put, unless the drag scales around the label's own centre.
function resizeTextAt(element, handle, target, centered = false) {
  const box = elementBounds(element);
  const center = centerOf(box);
  const west = handle.endsWith("w"), north = handle.startsWith("n");
  let factor;
  if (centered) {
    const [cornerX, cornerY] = cornerFor(handle, box);
    const spanX = cornerX - center[0], spanY = cornerY - center[1];
    factor = (spanX * (target[0] - center[0]) + spanY * (target[1] - center[1]))
      / (spanX * spanX + spanY * spanY);
  } else {
    const fixedX = west ? box.right : box.left;
    const fixedY = north ? box.bottom : box.top;
    const spanX = (west ? box.left : box.right) - fixedX;
    const spanY = (north ? box.top : box.bottom) - fixedY;
    factor = (spanX * (target[0] - fixedX) + spanY * (target[1] - fixedY))
      / (spanX * spanX + spanY * spanY);
  }
  if (!Number.isFinite(factor)) return element;
  const next = withTextScale(element, textScaleValue(element.scale) * factor);
  const scaled = elementBounds(next);
  const width = scaled.right - scaled.left, height = scaled.bottom - scaled.top;
  const left = centered ? center[0] - width / 2 : west ? box.right - width : box.left;
  const top = centered ? center[1] - height / 2 : north ? box.bottom - height : box.top;
  const limit = DRAWING_COORDINATE_LIMIT;
  return {
    ...next,
    at: [clamp(Math.round(left), -limit, limit), clamp(Math.round(top), -limit, limit)],
  };
}

export function resizeElement(element, handle, [x, y], view = SQUARE_VIEW) {
  const target = [
    clamp(Math.round(x), view.left, view.right),
    clamp(Math.round(y), view.top, view.bottom),
  ];
  if (handle === "start" || handle === "end") return { ...element, [handle]: target };
  if (handle === "bend" || handle === "midpoint") return withBend(element, target);
  if (handle.startsWith("vertex-")) {
    const vertices = element.vertices.slice();
    vertices[Number(handle.slice(7))] = target;
    return { ...element, vertices };
  }
  if (element.type === "text") return resizeTextAt(element, handle, target);
  const box = elementBounds(element);
  const west = handle.endsWith("w"), north = handle.startsWith("n");
  const fixedX = west ? box.right : box.left, fixedY = north ? box.bottom : box.top;
  const spanX = (west ? box.left : box.right) - fixedX, spanY = (north ? box.top : box.bottom) - fixedY;
  if (element.type === "image") {
    const width = Math.abs(spanX);
    const height = Math.abs(spanY);
    const desiredX = target[0] - fixedX;
    const desiredY = target[1] - fixedY;
    const requested = (spanX * desiredX + spanY * desiredY) / (width * width + height * height);
    const maxWidth = west ? fixedX - view.left : view.right - fixedX;
    const maxHeight = north ? fixedY - view.top : view.bottom - fixedY;
    const scale = clamp(requested, Math.max(1 / width, 1 / height), Math.min(maxWidth / width, maxHeight / height));
    const otherX = fixedX + Math.round(spanX * scale);
    const otherY = fixedY + Math.round(spanY * scale);
    return {
      ...element,
      start: [Math.min(fixedX, otherX), Math.min(fixedY, otherY)],
      end: [Math.max(fixedX, otherX), Math.max(fixedY, otherY)],
    };
  }
  if (!spanX && !spanY) return element;
  return transformPoints(element, ([x, y]) => {
    // An exactly vertical or horizontal stroke can also be pulled diagonally.
    const xPart = spanX ? (x - fixedX) / spanX : (y - fixedY) / spanY;
    const yPart = spanY ? (y - fixedY) / spanY : xPart;
    return [Math.round(fixedX + xPart * (target[0] - fixedX)), Math.round(fixedY + yPart * (target[1] - fixedY))];
  });
}

const CORNER_HANDLES = ["nw", "ne", "se", "sw"];
const OPPOSITE_HANDLE = { nw: "se", ne: "sw", se: "nw", sw: "ne" };

export function isCornerHandle(name) {
  return CORNER_HANDLES.includes(name);
}

function cornerFor(handle, box) {
  return corners(box)[CORNER_HANDLES.indexOf(handle)];
}

// A rotated frame is resized in its own coordinates, then moved so the corner
// opposite the dragged handle stays where it was on the page.
export function resizeRotatedElement(element, handle, target, view = SQUARE_VIEW) {
  const angle = elementAngle(element);
  if (!angle || !OPPOSITE_HANDLE[handle]) return resizeElement(element, handle, target, view);
  const box = elementBounds(element);
  const center = centerOf(box);
  const resized = resizeElement(element, handle, elementLocalPoint(element, target), view);
  if (resized === element) return resized;
  // Resizing keeps the opposite corner at the same coordinates, even when the
  // dragged handle crosses it, so that point stays the page anchor.
  const fixedLocal = cornerFor(OPPOSITE_HANDLE[handle], box);
  const fixedWorld = elementWorldPoint(element, fixedLocal);
  const nextBox = elementBounds(resized);
  const nextCenter = centerOf(nextBox);
  const [offsetX, offsetY] = elementWorldVector(
    element, [fixedLocal[0] - nextCenter[0], fixedLocal[1] - nextCenter[1]],
  );
  let dx = Math.round(fixedWorld[0] - offsetX - nextCenter[0]);
  let dy = Math.round(fixedWorld[1] - offsetY - nextCenter[1]);
  const limit = DRAWING_COORDINATE_LIMIT;
  dx = clamp(dx, -limit - nextBox.left, limit - nextBox.right);
  dy = clamp(dy, -limit - nextBox.top, limit - nextBox.bottom);
  if (!dx && !dy) return resized;
  return transformPoints(resized, ([x, y]) => [x + dx, y + dy]);
}

// A corner drag normally holds the opposite corner on the page. Holding Alt
// keeps the element's own centre instead, so the frame grows from both sides.
// A turned element is scaled in its own coordinates, which leaves its rotation
// centre exactly where it was. Images keep their aspect ratio and labels their
// font proportions; both measures are the corner projected on its own radius.
export function resizeCentered(element, handle, point) {
  if (!isCornerHandle(handle)) return resizeElement(element, handle, point);
  const target = elementLocalPoint(element, point);
  if (element.type === "text") return resizeTextAt(element, handle, target, true);
  const box = elementBounds(element);
  const center = centerOf(box);
  const [cornerX, cornerY] = cornerFor(handle, box);
  const spanX = cornerX - center[0], spanY = cornerY - center[1];
  if (!spanX && !spanY) return element;
  // The centre stays put, so the room on the tighter side bounds every scale;
  // that keeps the growing frame inside the drawable area and the store valid.
  const roomX = Math.min(center[0] - SCENE_BOUNDS.left, SCENE_BOUNDS.right - center[0]);
  const roomY = Math.min(center[1] - SCENE_BOUNDS.top, SCENE_BOUNDS.bottom - center[1]);
  if (element.type === "image") {
    const width = Math.abs(spanX) * 2, height = Math.abs(spanY) * 2;
    const requested = (spanX * (target[0] - center[0]) + spanY * (target[1] - center[1]))
      / (spanX * spanX + spanY * spanY);
    const maxScale = Math.min(
      spanX ? roomX / Math.abs(spanX) : Infinity,
      spanY ? roomY / Math.abs(spanY) : Infinity,
    );
    const scale = clamp(requested, Math.max(1 / width, 1 / height), maxScale);
    if (!Number.isFinite(scale)) return element;
    const nextWidth = Math.max(1, Math.round(width * scale));
    const nextHeight = Math.max(1, Math.round(height * scale));
    const left = Math.round(center[0] - nextWidth / 2);
    const top = Math.round(center[1] - nextHeight / 2);
    return { ...element, start: [left, top], end: [left + nextWidth, top + nextHeight] };
  }
  // An exactly vertical or horizontal stroke scales both axes by the factor
  // its one meaningful handle asks for, as anchored resizing does.
  let scaleX = spanX ? (target[0] - center[0]) / spanX : null;
  let scaleY = spanY ? (target[1] - center[1]) / spanY : null;
  if (scaleX === null) scaleX = scaleY;
  if (scaleY === null) scaleY = scaleX;
  if (!Number.isFinite(scaleX) || !Number.isFinite(scaleY)) return element;
  const capX = spanX ? roomX / Math.abs(spanX) : Infinity;
  const capY = spanY ? roomY / Math.abs(spanY) : Infinity;
  scaleX = Math.sign(scaleX) * Math.min(Math.abs(scaleX), capX);
  scaleY = Math.sign(scaleY) * Math.min(Math.abs(scaleY), capY);
  return transformPoints(element, ([x, y]) => [
    Math.round(center[0] + (x - center[0]) * scaleX),
    Math.round(center[1] + (y - center[1]) * scaleY),
  ]);
}
