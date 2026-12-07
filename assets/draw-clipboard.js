// Copy and paste for Draw objects.
//
// A selection travels through the clipboard as JSON under a private type. This
// payload is separate from the drawing file: the ids are left out because a
// paste creates new objects, and the reader below is the trust boundary for the
// bytes, the way assets/doc/clipboard.js is for pasted HTML. Any page can put
// anything under a clipboard type, so every element is rebuilt from the fields
// the editor and the store understand. A payload that would fail the store's
// drawing validator is dropped here instead of turning the drawing into a file
// that cannot be saved.

export const DRAWING_CLIPBOARD_TYPE = "application/x-grapho-drawing+json";

const FORMAT_VERSION = 1;
const MAX_COORDINATE = 65535; // The scene's DRAWING_COORDINATE_LIMIT.
const MAX_ALT_LENGTH = 160;
const MAX_LINK_LENGTH = 2048;
const MAX_IMAGE_SOURCE_LENGTH = 24 * 1024 * 1024;
const TEXT_SCALE_MIN = 0.25;
const TEXT_SCALE_MAX = 16;
// The drawing request's body limit, which is the size bound the store has. The
// reader adds no per-element caps of its own: a selection the store accepts has
// to paste back unchanged however many elements it holds or however long its
// labels are.
const DEFAULT_MAX_BYTES = 24 * 1024 * 1024;

const INVALID = Symbol("invalid");
const SHAPE_TYPES = new Set(["rectangle", "diamond", "ellipse"]);
const IMAGE_PREFIXES = [
  "data:image/png;base64,",
  "data:image/jpeg;base64,",
  "data:image/webp;base64,",
  "data:image/gif;base64,",
  "data:image/avif;base64,",
];

// A style field is accepted only when the matching element type can carry it,
// mirroring ShapeStyle::is_valid_for and TextStyle in src/store/drawing.rs.
// Field limits are checked by the same table the types share.
const STYLE_FIELDS = {
  stroke: isHexColor,
  fill: isHexColor,
  border: isHexColor,
  width: value => Number.isInteger(value) && value >= 1 && value <= 3,
  pattern: oneOf("solid", "dashed", "dotted"),
  roughness: value => Number.isInteger(value) && value >= 0 && value <= 2,
  edges: oneOf("sharp", "rounded"),
  opacity: value => Number.isInteger(value) && value >= 0 && value <= 100,
  route: oneOf("straight", "curved", "elbow"),
  start_head: oneOf("none", "arrow", "triangle", "bar"),
  end_head: oneOf("none", "arrow", "triangle", "bar"),
  pressure: oneOf("uniform", "variable"),
  font_family: oneOf("hand_drawn", "normal", "code"),
  font_size: oneOf("s", "m", "l", "xl"),
  text_align: oneOf("left", "center", "right"),
};
// The style panel in draw-style.js reads this table too, so a control can never
// offer a field its selected objects cannot store. A border belongs to text
// labels only: the scene's shape styles have no border.
export const DRAWING_STYLE_KEYS = {
  rectangle: ["stroke", "fill", "width", "pattern", "roughness", "opacity", "edges"],
  diamond: ["stroke", "fill", "width", "pattern", "roughness", "opacity", "edges"],
  ellipse: ["stroke", "fill", "width", "pattern", "roughness", "opacity"],
  arrow: ["stroke", "width", "pattern", "roughness", "opacity", "route", "start_head", "end_head"],
  line: ["stroke", "fill", "width", "pattern", "roughness", "opacity", "edges"],
  pencil: ["stroke", "fill", "width", "pressure", "opacity"],
  image: ["edges", "opacity"],
  text: ["stroke", "fill", "border", "font_family", "font_size", "text_align", "opacity"],
};

function oneOf(...values) {
  const allowed = new Set(values);
  return value => allowed.has(value);
}

function isHexColor(value) {
  return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value);
}

function isRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isCoordinate(value) {
  return Number.isInteger(value) && Math.abs(value) <= MAX_COORDINATE;
}

function readPoint(value) {
  return Array.isArray(value) && value.length === 2 && value.every(isCoordinate)
    ? [value[0], value[1]]
    : null;
}

function readPoints(value) {
  if (!Array.isArray(value) || !value.length) return null;
  const points = value.map(readPoint);
  return points.every(Boolean) ? points : null;
}

function readAngle(value) {
  if (value === undefined) return undefined;
  return typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= Math.PI
    ? value
    : INVALID;
}

// Version 19 added per-object flags: an object can be locked and mirrored on
// either axis. A payload from an older copy simply leaves them out.
const ELEMENT_FLAGS = ["locked", "flip_x", "flip_y"];

function readElementFlags(raw, element) {
  for (const key of ELEMENT_FLAGS) {
    const value = raw[key];
    if (value === undefined) continue;
    if (typeof value !== "boolean") return null;
    // The store serializes a false flag away, so the reader does the same.
    if (value) element[key] = true;
  }
  return element;
}

function readTextScale(value) {
  if (value === undefined) return undefined;
  return typeof value === "number" && Number.isFinite(value)
    && value >= TEXT_SCALE_MIN && value <= TEXT_SCALE_MAX
    ? value
    : INVALID;
}

function readClosed(value) {
  if (value === undefined) return undefined;
  return typeof value === "boolean" ? value : INVALID;
}

function readVertices(value) {
  if (value === undefined) return undefined;
  if (!Array.isArray(value)) return INVALID;
  const vertices = value.map(readPoint);
  return vertices.every(Boolean) ? vertices : INVALID;
}

function readBend(value) {
  if (value === undefined) return undefined;
  return readPoint(value) ?? INVALID;
}

function readPressures(value, pointCount) {
  if (value === undefined) return undefined;
  if (!Array.isArray(value) || (value.length && value.length !== pointCount)) return INVALID;
  return value.every(pressure => Number.isInteger(pressure) && pressure >= 0 && pressure <= 255)
    ? value.slice()
    : INVALID;
}

function readStyle(value, type) {
  if (value === undefined) return undefined;
  if (!isRecord(value)) return INVALID;
  const style = {};
  for (const key of DRAWING_STYLE_KEYS[type]) {
    if (!Object.hasOwn(value, key) || value[key] === undefined) continue;
    if (!STYLE_FIELDS[key](value[key])) return INVALID;
    style[key] = value[key];
  }
  return Object.keys(style).length ? style : undefined;
}

function isEmbeddedImage(source) {
  const prefix = IMAGE_PREFIXES.find(candidate => source.startsWith(candidate));
  if (!prefix || source.length === prefix.length) return false;
  const data = source.slice(prefix.length);
  if (data.length % 4) return false;
  try {
    return btoa(atob(data)) === data;
  } catch {
    return false;
  }
}

function utf8Length(value) {
  return new TextEncoder().encode(value).length;
}

function readImageLink(value) {
  if (value === undefined) return undefined;
  if (typeof value !== "string" || utf8Length(value) > MAX_LINK_LENGTH
      || !(value.startsWith("https://") || value.startsWith("http://"))
      || !value.slice(value.indexOf("//") + 2)
      || /[\s\u0085\u0000-\u001f\u007f-\u009f]/.test(value)) {
    return INVALID;
  }
  return value;
}

function readUnsigned(value) {
  return Number.isInteger(value) && value >= 0 && value <= 4294967295 ? value : null;
}

function readCrop(value) {
  if (value === undefined) return undefined;
  if (!isRecord(value)) return INVALID;
  const size = Array.isArray(value.size) && value.size.length === 2
    ? value.size.map(readUnsigned)
    : null;
  const insets = Array.isArray(value.insets) && value.insets.length === 4
    ? value.insets.map(readUnsigned)
    : null;
  if (!size || !insets || size.some(part => part === null) || insets.some(part => part === null)) {
    return INVALID;
  }
  // A fully trimmed dimension leaves nothing to draw. The store checks the same
  // sums before it accepts a crop.
  if (insets[0] + insets[2] >= size[0] || insets[1] + insets[3] >= size[1]) return INVALID;
  return { size, insets };
}

function readText(raw) {
  const at = readPoint(raw.at);
  const text = typeof raw.text === "string" ? raw.text : "";
  if (!at || !text) return null;
  const style = readStyle(raw.style, "text");
  const scale = readTextScale(raw.scale);
  const angle = readAngle(raw.angle);
  if (style === INVALID || scale === INVALID || angle === INVALID) return null;
  const element = { type: "text", at, text };
  if (style !== undefined) element.style = style;
  if (scale !== undefined) element.scale = scale;
  if (angle !== undefined) element.angle = angle;
  return readElementFlags(raw, element);
}

function readEndpoints(raw) {
  const { type } = raw;
  const start = readPoint(raw.start);
  const end = readPoint(raw.end);
  if (!start || !end) return null;
  const style = readStyle(raw.style, type);
  const closed = readClosed(raw.closed);
  const vertices = readVertices(raw.vertices);
  const bend = readBend(raw.bend);
  const angle = readAngle(raw.angle);
  if (style === INVALID || closed === INVALID || vertices === INVALID || bend === INVALID || angle === INVALID) {
    return null;
  }
  if (bend !== undefined) {
    // Only a line or an arrow can curve through a bend, it never combines with
    // intermediate points, and an elbow arrow's right angles cannot bend.
    if (SHAPE_TYPES.has(type) || vertices?.length || closed === true) return null;
    if (type === "arrow" && style?.route === "elbow") return null;
  }
  const element = { type, start, end };
  if (style !== undefined) element.style = style;
  if (bend !== undefined) element.bend = bend;
  if (type === "line") {
    // Only a line can carry intermediate points, and only a line with some can
    // be closed; the store checks the same pair.
    if (closed === true && !vertices?.length) return null;
    if (vertices?.length) element.vertices = vertices;
    if (closed === true) element.closed = true;
  } else if (closed === true || vertices?.length) {
    return null;
  }
  if (SHAPE_TYPES.has(type)) {
    if (angle !== undefined) element.angle = angle;
  } else if (angle !== undefined) {
    // Arrows and lines keep their endpoint handles and never rotate.
    return null;
  }
  return readElementFlags(raw, element);
}

function readPencil(raw) {
  const points = readPoints(raw.points);
  if (!points) return null;
  const style = readStyle(raw.style, "pencil");
  const pressures = readPressures(raw.pressures, points.length);
  const angle = readAngle(raw.angle);
  if (style === INVALID || pressures === INVALID || angle === INVALID) return null;
  const element = { type: "pencil", points };
  if (style !== undefined) element.style = style;
  if (pressures?.length) element.pressures = pressures;
  if (angle !== undefined) element.angle = angle;
  return readElementFlags(raw, element);
}

function readImage(raw) {
  const start = readPoint(raw.start);
  const end = readPoint(raw.end);
  if (!start || !end || start[0] >= end[0] || start[1] >= end[1]) return null;
  if (typeof raw.src !== "string" || raw.src.length > MAX_IMAGE_SOURCE_LENGTH
      || !isEmbeddedImage(raw.src)) {
    return null;
  }
  const alt = raw.alt === undefined ? "" : raw.alt;
  if (typeof alt !== "string" || [...alt].length > MAX_ALT_LENGTH) return null;
  const style = readStyle(raw.style, "image");
  const link = readImageLink(raw.link);
  const crop = readCrop(raw.crop);
  const angle = readAngle(raw.angle);
  if (style === INVALID || link === INVALID || crop === INVALID || angle === INVALID) return null;
  const element = { type: "image", start, end, src: raw.src };
  if (alt) element.alt = alt;
  if (style !== undefined) element.style = style;
  if (link !== undefined) element.link = link;
  if (crop !== undefined) element.crop = crop;
  if (angle !== undefined) element.angle = angle;
  return readElementFlags(raw, element);
}

function readElement(raw) {
  if (!isRecord(raw) || typeof raw.type !== "string") return null;
  switch (raw.type) {
    case "text": return readText(raw);
    case "rectangle":
    case "diamond":
    case "ellipse":
    case "arrow":
    case "line": return readEndpoints(raw);
    case "pencil": return readPencil(raw);
    case "image": return readImage(raw);
    default: return null;
  }
}

// Serialize the selected scene elements for the clipboard. The scene is
// trusted here, so the payload keeps every field except the id that a paste
// has to replace.
export function encodeDrawingClipboard(elements) {
  const copies = elements
    .filter(element => element && typeof element === "object")
    .map(element => {
      const copy = { ...element };
      delete copy.id;
      return copy;
    });
  return copies.length ? JSON.stringify({ version: FORMAT_VERSION, elements: copies }) : null;
}

// Read a drawing payload from the clipboard. Malformed bytes and elements the
// store would reject are left out, so a stale or hostile payload can still
// paste the part of itself the editor can represent.
export function decodeDrawingClipboard(text, maxBytes = DEFAULT_MAX_BYTES) {
  if (typeof text !== "string" || !text || text.length > maxBytes || utf8Length(text) > maxBytes) {
    return null;
  }
  let payload;
  try {
    payload = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isRecord(payload) || payload.version !== FORMAT_VERSION || !Array.isArray(payload.elements)) {
    return null;
  }
  if (!payload.elements.length) return null;
  const elements = payload.elements.map(readElement).filter(Boolean);
  return elements.length ? elements : null;
}

// Whether a written payload can be read back in full. A cut deletes the objects
// afterwards, so it may only go ahead when a paste would rebuild every element.
export function drawingClipboardRoundTrips(text, count, maxBytes = DEFAULT_MAX_BYTES) {
  return decodeDrawingClipboard(text, maxBytes)?.length === count;
}

// The plain-text flavor carries the writing in the selection, so a copied
// label can be pasted into an ordinary text field.
export function drawingClipboardText(elements) {
  return elements
    .filter(element => element.type === "text")
    .map(element => element.text)
    .join("\n");
}
