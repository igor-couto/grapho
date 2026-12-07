import assert from "node:assert/strict";
import { test } from "node:test";
import {
  DRAWING_CLIPBOARD_TYPE, DRAWING_STYLE_KEYS, decodeDrawingClipboard, drawingClipboardRoundTrips,
  drawingClipboardText, encodeDrawingClipboard,
} from "../assets/draw-clipboard.js";

const PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

const ELEMENTS = [
  {
    id: "rectangle-id", type: "rectangle", start: [10, 20], end: [110, 80], angle: 0.5, locked: true,
    flip_x: true,
    style: {
      stroke: "#d94b58", fill: "#f0c879", width: 3, pattern: "dashed",
      roughness: 2, edges: "rounded", opacity: 40,
    },
  },
  { id: "diamond-id", type: "diamond", start: [-10, 20], end: [110, 80] },
  { id: "ellipse-id", type: "ellipse", start: [1, 2], end: [3, 4] },
  {
    id: "arrow-id", type: "arrow", start: [1, 2], end: [30, 40],
    style: {
      route: "elbow", start_head: "triangle", end_head: "bar", stroke: "#307bd2",
      width: 2, pattern: "dotted", roughness: 1, opacity: 100,
    },
  },
  {
    id: "bent-arrow-id", type: "arrow", start: [5, 6], end: [205, 6], bend: [105, -20],
    style: { route: "curved", stroke: "#299456", end_head: "triangle" },
  },
  {
    id: "line-id", type: "line", start: [1, 2], end: [30, 40], vertices: [[10, 20], [20, 30]],
    closed: true, style: { fill: "#9ccba9", edges: "rounded" },
  },
  {
    id: "pencil-id", type: "pencil", points: [[1, 2], [3, 4]], pressures: [10, 200], angle: -0.25,
    flip_y: true,
    style: { stroke: "#299456", fill: "#9ccba9", width: 2, pressure: "variable", opacity: 65 },
  },
  {
    id: "text-id", type: "text", at: [5, 6], text: "Hello\nworld", scale: 2.5, angle: 0.1,
    style: {
      font_family: "hand_drawn", font_size: "xl", text_align: "center",
      stroke: "#bf720b", fill: "#f0c879", border: "#307bd2", opacity: 60,
    },
  },
  {
    id: "image-id", type: "image", start: [1, 2], end: [31, 42], src: PNG, alt: "picture",
    angle: 0.2, style: { edges: "rounded", opacity: 80 }, link: "https://example.com/a?b=1",
    crop: { size: [240, 120], insets: [10, 20, 30, 40] },
  },
];

function payload(elements) {
  return JSON.stringify({ version: 1, elements });
}

function decodeOne(element) {
  return decodeDrawingClipboard(payload([element]))?.[0] ?? null;
}

function withoutIds(elements) {
  return elements.map(({ id, ...element }) => element);
}

test("every drawing object round-trips through the private clipboard format", () => {
  assert.equal(DRAWING_CLIPBOARD_TYPE, "application/x-grapho-drawing+json");
  const text = encodeDrawingClipboard(ELEMENTS);
  assert.equal(typeof text, "string");
  const payload = JSON.parse(text);
  assert.equal(payload.version, 1);
  assert.equal(payload.elements.length, ELEMENTS.length);
  assert.ok(payload.elements.every(element => !("id" in element)));
  assert.deepEqual(decodeDrawingClipboard(text), withoutIds(ELEMENTS));
});

test("copy leaves out the id that a paste has to replace", () => {
  assert.equal(encodeDrawingClipboard([]), null);
  assert.equal(encodeDrawingClipboard([{ id: "one", type: "text", at: [0, 0], text: "Hi" }]),
    '{"version":1,"elements":[{"type":"text","at":[0,0],"text":"Hi"}]}');
});

test("the reader drops bytes it cannot understand and keeps the rest", () => {
  for (const value of [undefined, null, "", "{", "[]", JSON.stringify({ version: 2, elements: [{}] }),
    JSON.stringify({ version: 1, elements: {} }), payload([]), payload([{ type: "unknown" }, 7])]) {
    assert.equal(decodeDrawingClipboard(value), null, String(value));
  }
  const kept = decodeDrawingClipboard(payload([
    { type: "rectangle", start: [0, 0], end: [10, 10] },
    { type: "unknown" },
  ]));
  assert.deepEqual(kept, [{ type: "rectangle", start: [0, 0], end: [10, 10] }]);
  assert.equal(decodeDrawingClipboard(payload([{ type: "text", at: [0, 0], text: "x" }]), 10), null);
  // The byte limit is the API's body limit, so multi-byte text counts in bytes.
  assert.equal(decodeDrawingClipboard("é".repeat(60), 100), null);
});

test("an element is rebuilt from the known fields only", () => {
  const decoded = decodeOne({
    id: "old", type: "rectangle", start: [0, 0], end: [10, 10], evil: true,
    style: { stroke: "#112233", secret: "#ffffff" },
  });
  assert.deepEqual(decoded, {
    type: "rectangle", start: [0, 0], end: [10, 10], style: { stroke: "#112233" },
  });
  assert.equal("id" in decoded, false);
});

test("coordinates stay inside the scene and must be whole numbers", () => {
  const shape = { type: "rectangle", start: [0, 0], end: [10, 10] };
  assert.ok(decodeOne(shape));
  assert.ok(decodeOne({ ...shape, start: [-65535, 65535], end: [65535, -65535] }));
  for (const start of [[-65536, 0], [0, 65536], [0.5, 0], [0, "1"], [0], null]) {
    assert.equal(decodeOne({ ...shape, start }), null, JSON.stringify(start));
  }
});

test("turns belong to the shape, pencil, image, and text elements only", () => {
  assert.equal(decodeOne({ type: "rectangle", start: [0, 0], end: [10, 10], angle: 1 })?.angle, 1);
  assert.equal(decodeOne({ type: "text", at: [0, 0], text: "x", angle: -1 })?.angle, -1);
  assert.equal(decodeOne({ type: "arrow", start: [0, 0], end: [10, 10], angle: 1 }), null);
  assert.equal(decodeOne({ type: "line", start: [0, 0], end: [10, 10], angle: 1 }), null);
  for (const angle of [Math.PI + 0.01, -4, "1", null]) {
    assert.equal(decodeOne({ type: "rectangle", start: [0, 0], end: [10, 10], angle }), null, String(angle));
  }
});

test("only a line can carry intermediate points or close its path", () => {
  assert.deepEqual(decodeOne({
    type: "line", start: [0, 0], end: [10, 10], vertices: [[2, 3]], closed: true,
  }), { type: "line", start: [0, 0], end: [10, 10], vertices: [[2, 3]], closed: true });
  assert.equal(decodeOne({ type: "line", start: [0, 0], end: [10, 10], closed: true }), null);
  assert.equal(decodeOne({ type: "rectangle", start: [0, 0], end: [10, 10], closed: true }), null);
  assert.equal(decodeOne({
    type: "arrow", start: [0, 0], end: [10, 10], vertices: [[2, 3]],
  }), null);
  // An empty list and a false flag are the values the store serializes away.
  assert.deepEqual(decodeOne({
    type: "rectangle", start: [0, 0], end: [10, 10], vertices: [], closed: false,
  }), { type: "rectangle", start: [0, 0], end: [10, 10] });
});

test("only a line or an arrow can curve through a bend", () => {
  assert.deepEqual(decodeOne({
    type: "line", start: [0, 0], end: [100, 0], bend: [50, -20],
  }), { type: "line", start: [0, 0], end: [100, 0], bend: [50, -20] });
  assert.deepEqual(decodeOne({
    type: "arrow", start: [0, 0], end: [100, 0], bend: [50, 30], style: { route: "curved" },
  }), { type: "arrow", start: [0, 0], end: [100, 0], bend: [50, 30], style: { route: "curved" } });
  // The store rejects the same combinations: a bend is not a shape property, it
  // never combines with intermediate points or a closed path, and an elbow
  // arrow's right angles are not a curve.
  assert.equal(decodeOne({ type: "rectangle", start: [0, 0], end: [10, 10], bend: [5, 5] }), null);
  assert.equal(decodeOne({ type: "line", start: [0, 0], end: [10, 10], bend: [5, 5], vertices: [[1, 1]] }), null);
  assert.equal(decodeOne({
    type: "line", start: [0, 0], end: [10, 10], bend: [5, 5], vertices: [[1, 1]], closed: true,
  }), null);
  assert.equal(decodeOne({ type: "arrow", start: [0, 0], end: [10, 10], bend: [5, 5], style: { route: "elbow" } }), null);
  for (const bend of [[1], [0, 0, 0], [0.5, 0], ["1", 2], null, 7]) {
    assert.equal(decodeOne({ type: "line", start: [0, 0], end: [10, 10], bend }), null, JSON.stringify(bend));
  }
});

test("a label keeps its writing, its background, its scale, and a style every reader understands", () => {
  assert.deepEqual(decodeOne({ type: "text", at: [2, 3], text: "Hi\nall" }), {
    type: "text", at: [2, 3], text: "Hi\nall",
  });
  assert.equal(decodeOne({ type: "text", at: [2, 3], text: "" }), null);
  assert.equal(decodeOne({ type: "text", text: "Hi" }), null);
  assert.equal(decodeOne({ type: "text", at: [0, 0], text: "Hi", scale: 2 })?.scale, 2);
  for (const scale of [0, 0.2, 16.5, -2, "2", NaN]) {
    assert.equal(decodeOne({ type: "text", at: [0, 0], text: "Hi", scale }), null, String(scale));
  }
  assert.deepEqual(decodeOne({
    type: "text", at: [0, 0], text: "Hi",
    style: { color: "red", font_family: "hand_drawn", font_size: "xl", text_align: "right" },
  }), {
    type: "text", at: [0, 0], text: "Hi",
    style: { font_family: "hand_drawn", font_size: "xl", text_align: "right" },
  });
  assert.deepEqual(decodeOne({
    type: "text", at: [0, 0], text: "Hi", style: { fill: "#f0c879" },
  }), { type: "text", at: [0, 0], text: "Hi", style: { fill: "#f0c879" } });
  for (const fill of ["#12345", "red", "#f0c87", 7, null]) {
    assert.equal(decodeOne({ type: "text", at: [0, 0], text: "Hi", style: { fill } }), null, String(fill));
  }
  assert.deepEqual(decodeOne({
    type: "text", at: [0, 0], text: "Hi", style: { fill: "#f0c879", border: "#307bd2" },
  }), {
    type: "text", at: [0, 0], text: "Hi",
    style: { fill: "#f0c879", border: "#307bd2" },
  });
  for (const border of ["#12345", "red", "#f0c87", 7, null]) {
    assert.equal(decodeOne({ type: "text", at: [0, 0], text: "Hi", style: { border } }), null, String(border));
  }
  assert.equal(decodeOne({
    type: "text", at: [0, 0], text: "Hi", style: { font_size: "huge" },
  }), null);
});

test("a label the store accepts round-trips however long it is", () => {
  // src/store/drawing.rs has no label-length rule; the drawing request's byte
  // limit is the only bound, so the reader must not add one of its own.
  const text = "a".repeat(100001);
  assert.deepEqual(decodeOne({ type: "text", at: [2, 3], text }), {
    type: "text", at: [2, 3], text,
  });
  const encoded = encodeDrawingClipboard([{ id: "long", type: "text", at: [2, 3], text }]);
  assert.equal(decodeDrawingClipboard(encoded).length, 1);
});

test("a scene with more elements than the clipboard used to allow round-trips", () => {
  // The store bounds a scene by the request's bytes, not by an element count.
  const elements = Array.from({ length: 20001 }, () => ({
    type: "rectangle", start: [0, 0], end: [10, 10],
  }));
  assert.equal(decodeDrawingClipboard(encodeDrawingClipboard(elements)).length, elements.length);
});

test("styles are kept only where the element type can carry them", () => {
  assert.deepEqual(decodeOne({
    type: "rectangle", start: [0, 0], end: [10, 10],
    style: { stroke: "#a1b2c3", fill: "#d4e5f6", width: 1, pattern: "solid", roughness: 0, edges: "sharp", opacity: 0, route: "curved" },
  }).style, {
    stroke: "#a1b2c3", fill: "#d4e5f6", width: 1, pattern: "solid", roughness: 0, edges: "sharp", opacity: 0,
  });
  // An arrow has no fill or corners, a pencil has no pattern, and an ellipse
  // has no corner style; the reader leaves those fields out.
  assert.equal(decodeOne({
    type: "arrow", start: [0, 0], end: [10, 10], style: { fill: "#d4e5f6", edges: "rounded" },
  }).style, undefined);
  assert.equal(decodeOne({
    type: "ellipse", start: [0, 0], end: [10, 10], style: { edges: "rounded" },
  }).style, undefined);
  assert.deepEqual(decodeOne({
    type: "pencil", points: [[0, 0], [1, 1]], style: { pattern: "dashed", pressure: "uniform" },
  }).style, { pressure: "uniform" });
  assert.equal(decodeOne({
    type: "arrow", start: [0, 0], end: [10, 10], style: { pressure: "uniform" },
  }).style, undefined);
  for (const style of [
    { stroke: "red" }, { fill: "#12345" }, { width: 0 }, { width: 4 }, { opacity: 101 },
    { pattern: "wavy" }, { roughness: 3 }, { edges: "soft" },
  ]) {
    assert.equal(decodeOne({ type: "rectangle", start: [0, 0], end: [10, 10], style }), null, JSON.stringify(style));
  }
  // Fields from other element types are dropped instead of rejecting the
  // element, so the stored style stays one the type can carry.
  assert.equal(decodeOne({
    type: "rectangle", start: [0, 0], end: [10, 10],
    style: { route: "curved", start_head: "bar", pressure: "hard", font_size: "xl" },
  }).style, undefined);
});

test("the style panel and the clipboard reader share one per-type table", () => {
  // draw-style.js offers a control only when this table names the field for the
  // selected element types, so a property change can never write a field the
  // store rejects. A border belongs to text labels only.
  assert.deepEqual(DRAWING_STYLE_KEYS.text, [
    "stroke", "fill", "border", "font_family", "font_size", "text_align", "opacity",
  ]);
  for (const type of ["rectangle", "diamond", "ellipse", "arrow", "line", "pencil", "image"]) {
    assert.equal(DRAWING_STYLE_KEYS[type].includes("border"), false, type);
  }
  for (const key of ["font_family", "font_size", "text_align"]) {
    assert.equal(DRAWING_STYLE_KEYS.rectangle.includes(key), false, key);
  }
  assert.deepEqual(Object.keys(DRAWING_STYLE_KEYS).sort(), [
    "arrow", "diamond", "ellipse", "image", "line", "pencil", "rectangle", "text",
  ]);
});

test("a pencil stroke keeps its samples paired with its points", () => {
  assert.deepEqual(decodeOne({
    type: "pencil", points: [[0, 0], [4, 5]], pressures: [0, 255],
  }), { type: "pencil", points: [[0, 0], [4, 5]], pressures: [0, 255] });
  assert.equal(decodeOne({ type: "pencil", points: [] }), null);
  assert.equal(decodeOne({ type: "pencil", points: [0] }), null, "a point needs a pair");
  assert.equal(decodeOne({ type: "pencil", points: [[0, 0], [1, 1]], pressures: [1] }), null);
  assert.equal(decodeOne({ type: "pencil", points: [[0, 0]], pressures: [256] }), null);
  assert.equal(decodeOne({ type: "pencil", points: [[0, 0]], pressures: [-1] }), null);
});

test("an image keeps the drawing's own bitmap, options, and crop", () => {
  assert.deepEqual(decodeOne({
    type: "image", start: [0, 0], end: [30, 20], src: PNG,
    alt: "A picture", link: "http://example.com/x", crop: { size: [30, 20], insets: [1, 2, 3, 4] },
    style: { edges: "rounded", opacity: 50 }, angle: 0.3,
  }), {
    type: "image", start: [0, 0], end: [30, 20], src: PNG,
    alt: "A picture", style: { edges: "rounded", opacity: 50 }, link: "http://example.com/x",
    crop: { size: [30, 20], insets: [1, 2, 3, 4] }, angle: 0.3,
  });
  const image = { type: "image", start: [0, 0], end: [30, 20], src: PNG };
  assert.equal(decodeOne(image).alt, undefined);
  for (const src of [
    "https://example.com/a.png", "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
    "data:image/png;base64,not base64", "data:image/png;base64,", "data:text/plain;base64,QQ==",
  ]) {
    assert.equal(decodeOne({ ...image, src }), null, src);
  }
  assert.equal(decodeOne({ ...image, start: [30, 20], end: [0, 0] }), null);
  assert.equal(decodeOne({ ...image, end: [0, 20] }), null);
  assert.equal(decodeOne({ ...image, alt: "a".repeat(161) }), null);
  assert.equal(decodeOne({ ...image, link: "javascript:alert(1)" }), null);
  assert.equal(decodeOne({ ...image, link: "https://" }), null);
  assert.equal(decodeOne({ ...image, crop: { size: [30, 20], insets: [10, 0, 20, 0] } }), null);
  assert.equal(decodeOne({ ...image, crop: { size: [30, 20], insets: [0, 10, 0, 10] } }), null);
  assert.equal(decodeOne({ ...image, crop: { size: [30], insets: [0, 0, 0, 0] } }), null);
  assert.equal(decodeOne({ ...image, style: { opacity: 101 } }), null);
});

test("lock and mirror flags round-trip and are read as booleans only", () => {
  assert.deepEqual(decodeOne({
    type: "rectangle", start: [0, 0], end: [10, 10], locked: true, flip_x: true,
  }), {
    type: "rectangle", start: [0, 0], end: [10, 10], locked: true, flip_x: true,
  });
  // What the store serializes away stays away when the payload is read back.
  assert.deepEqual(decodeOne({
    type: "rectangle", start: [0, 0], end: [10, 10], locked: false, flip_x: false, flip_y: false,
  }), { type: "rectangle", start: [0, 0], end: [10, 10] });
  // Every object type can carry the flags.
  for (const element of [
    { type: "text", at: [1, 2], text: "Hi" },
    { type: "pencil", points: [[1, 2], [3, 4]] },
    { type: "arrow", start: [1, 2], end: [3, 4] },
    { type: "image", start: [1, 2], end: [30, 20], src: PNG },
  ]) {
    const decoded = decodeOne({ ...element, locked: true, flip_x: true, flip_y: true });
    assert.deepEqual(decoded, { ...element, locked: true, flip_x: true, flip_y: true });
  }
  for (const key of ["locked", "flip_x", "flip_y"]) {
    for (const value of [1, 0, "true", null, {}, []]) {
      assert.equal(decodeOne({ type: "text", at: [0, 0], text: "Hi", [key]: value }), null, `${key} ${JSON.stringify(value)}`);
    }
  }
});

test("the plain-text flavor carries only the writing in the selection", () => {
  assert.equal(drawingClipboardText(ELEMENTS), "Hello\nworld");
  assert.equal(drawingClipboardText([ELEMENTS[0], ELEMENTS[3]]), "");
  assert.equal(drawingClipboardText([]), "");
});

test("a cut goes ahead only when the paste reader rebuilds every selected object", () => {
  const label = { type: "text", at: [1, 2], text: "Keep me" };
  const payload = encodeDrawingClipboard([label]);
  assert.equal(drawingClipboardRoundTrips(payload, 1), true);
  // The reader drops the unknown element, so a cut of the two selected elements
  // has to be refused even though the label itself would survive.
  assert.equal(drawingClipboardRoundTrips(
    JSON.stringify({ version: 1, elements: [label, { type: "unknown" }] }), 2,
  ), false);
  assert.equal(drawingClipboardRoundTrips(payload, 2), false);
  assert.equal(drawingClipboardRoundTrips(null, 0), false);
});
