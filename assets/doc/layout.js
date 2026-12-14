// Layout: turns blocks into positioned lines with pretext, and answers
// geometry questions about carets, selections, and images.

import {
  prepareRichInline,
  layoutNextRichInlineLineRange,
  materializeRichInlineLineRange,
} from "../pretext/rich-inline.js";
import {
  prepareWithSegments,
  layoutNextLineRange,
  materializeLineRange,
} from "../pretext/layout.js";
import { getGraphemeEnds } from "../pretext/line-text.js";
import { findGraphemeEnds } from "../pretext/graphemes.js";
import { blockAlignment, blockIndent, blockText, isAtomicBlock, tableCellRanges, tableColumnCount } from "./model.js";

// These stacks must match --font-reading and --font-mono in app.css: Canvas
// and the DOM have to resolve to the same font when a bundled face is missing.
const READER = '"Literata", "Iowan Old Style", "Palatino Linotype", Georgia, serif';
const MONO = '"Cascadia Code", "SFMono-Regular", Consolas, "Liberation Mono", monospace';
const IMAGE_GAP = 24;
const DOC_TOP = 29;
const INDENT_STEP = 24;

// A table paints a one-pixel grid inside the column: cell text keeps this much
// padding, and a border line is reserved on every side of it.
const TABLE_PAD_X = 9;
const TABLE_PAD_Y = 7;
const TABLE_BORDER = 1;
const TABLE_MIN_COLUMN = 48;
const TABLE_LINE = 16 * 1.55;

// A divider is a rule with its own breathing room, not a line of text. The
// entry keeps a whole band so a click near the rule still lands on the block;
// the rule itself is painted in the middle of it.
const DIVIDER_BEFORE = 24;
const DIVIDER_AFTER = 24;
const DIVIDER_HEIGHT = 18;

// One line of body text, the vertical rhythm the page is spaced to. These two
// numbers mirror the body styles below and .doc-line.is-p in app.css, so the
// page paints the line the layout measured.
const BODY_SIZE = 17.5;
const BODY_LEADING = 1.82;
const BODY_LINE = BODY_SIZE * BODY_LEADING;

export function contentTop() {
  return DOC_TOP;
}

// The vertical centre of a divider's band, where view.js and pdf.js paint the
// rule. Both read it from here so the page on screen and the exported PDF draw
// the same line.
export function dividerLineY(entry) {
  return entry.top + entry.height / 2;
}

const STYLES = {
  p: {
    size: BODY_SIZE,
    weight: 400,
    italic: false,
    lineHeight: BODY_LEADING,
    before: 0,
    after: BODY_LINE,
    tracking: 0,
  },
  // One Markdown source line per block in Markdown mode. Zero spacing lets
  // consecutive lines read as one continuous block of text.
  source: { size: 15, weight: 400, italic: false, lineHeight: 1.7, before: 0, after: 0, tracking: 0 },
  h1: { size: 33.25, weight: 500, italic: false, lineHeight: 1.23, before: 51.5, after: 18.3, tracking: -0.03 },
  h2: { size: 26.25, weight: 500, italic: false, lineHeight: 1.23, before: 40.7, after: 14.4, tracking: -0.03 },
  h3: { size: 21.7, weight: 500, italic: false, lineHeight: 1.23, before: 33.6, after: 11.9, tracking: -0.025 },
  quote: { size: 19.25, weight: 400, italic: true, lineHeight: 1.72, before: 28.9, after: 28.9, indent: 26, tracking: 0 },
  list: {
    size: BODY_SIZE,
    weight: 400,
    italic: false,
    lineHeight: BODY_LEADING,
    before: 4.4,
    after: 4.4,
    tracking: 0,
  },
  code: {
    size: 13.5,
    weight: 400,
    italic: false,
    lineHeight: 1.65,
    before: 24.5,
    after: 24.5,
    padding: 17,
    paddingX: 19,
    tracking: 0,
  },
  // A table cell's own line. The painted .doc-line.is-table rule in app.css
  // repeats these numbers.
  table: {
    size: 16,
    weight: 400,
    italic: false,
    lineHeight: 1.55,
    before: 30,
    after: 30,
    tracking: 0,
  },
};

let preparedByBlock = new WeakMap();
let segmentsByBlock = new WeakMap();
// Table cells are laid out from their runs array; a cell's runs array is
// replaced on edit, so the array itself is the cache key.
let preparedByCellRuns = new WeakMap();
let measureContext = null;
let measureCache = new Map();
const imageSizes = new Map();

export function resetCaches() {
  preparedByBlock = new WeakMap();
  segmentsByBlock = new WeakMap();
  preparedByCellRuns = new WeakMap();
  measureCache = new Map();
}

export function notifyFontsReady() {
  resetCaches();
}

export function styleFor(block) {
  if (block.source === true) {
    return STYLES.source;
  }
  return STYLES[block.type] || STYLES.p;
}

export function trackingFor(block) {
  const style = styleFor(block);
  return style.tracking ? style.tracking * style.size : 0;
}

export function fontFor(block, marks) {
  if (block.source === true) {
    // Markdown source is painted in the mono face at the source size, with no
    // bold or italic: one raw line, exactly what the DOM paints.
    return `400 ${STYLES.source.size}px ${MONO}`;
  }
  const style = styleFor(block);
  const bold = Boolean(marks && marks.b);
  const italic = Boolean(marks && marks.i) || style.italic;
  const prefix = (italic ? "italic " : "") + (bold ? "700" : String(style.weight));
  if (marks && marks.code) {
    return `${prefix} 14.35px ${MONO}`;
  }
  return `${prefix} ${style.size}px ${READER}`;
}

export function codeFont() {
  return `400 13.5px ${MONO}`;
}

function context() {
  if (!measureContext) {
    measureContext = document.createElement("canvas").getContext("2d");
  }
  return measureContext;
}

export function textWidth(text, font) {
  const key = font + "\u0000" + text;
  const cached = measureCache.get(key);
  if (cached !== undefined) {
    return cached;
  }
  const ctx = context();
  ctx.font = font;
  const width = ctx.measureText(text).width;
  if (measureCache.size > 6000) {
    measureCache.clear();
  }
  measureCache.set(key, width);
  return width;
}

export async function ensureFonts(sample) {
  const text = sample || "Harbour morning light 0123";
  const faces = [];
  for (const style of Object.values(STYLES)) {
    for (const italic of [false, true]) {
      for (const weight of [style.weight, 700]) {
        faces.push(`${italic ? "italic " : ""}${weight} ${style.size}px ${READER}`);
      }
    }
  }
  faces.push(`400 13.5px ${MONO}`);
  faces.push(`700 13.5px ${MONO}`);
  // Source lines carry their own mono size; load it so the first paint measures
  // with the same face the DOM uses.
  faces.push(`400 ${STYLES.source.size}px ${MONO}`);
  await Promise.all(
    Array.from(new Set(faces)).map((font) => document.fonts.load(font, text).catch(() => null)),
  );
  await document.fonts.ready;
  resetCaches();
}

export function cacheImageSize(src, size) {
  imageSizes.set(src, size);
}

export function imageSize(src) {
  return imageSizes.get(src) || null;
}

export function loadMissingImages(blocks, onReady) {
  let requested = false;
  for (const block of blocks) {
    if (block.type !== "image" || !block.src || imageSizes.has(block.src)) {
      continue;
    }
    if (block.width > 0 && block.height > 0) {
      imageSizes.set(block.src, { width: block.width, height: block.height });
      continue;
    }
    imageSizes.set(block.src, null);
    requested = true;
    const image = new Image();
    image.onload = () => {
      imageSizes.set(block.src, { width: image.naturalWidth, height: image.naturalHeight });
      onReady();
    };
    image.onerror = () => {
      imageSizes.set(block.src, { width: 0, height: 0 });
      onReady();
    };
    image.src = block.src;
  }
  return requested;
}

/* --------------------------------------------------------------------------
   Inline segmentation
   -------------------------------------------------------------------------- */

function segmentsFor(block) {
  const cached = segmentsByBlock.get(block);
  if (cached) {
    return cached;
  }

  const segments = [];
  const tracking = trackingFor(block);
  let current = { items: [], start: 0 };
  let offset = 0;
  let runIndex = 0;

  for (const run of block.runs) {
    let start = 0;
    for (let index = 0; index < run.text.length; index += 1) {
      if (run.text[index] !== "\n") {
        continue;
      }
      if (index > start) {
        current.items.push({
          text: run.text.slice(start, index),
          font: fontFor(block, run),
          letterSpacing: tracking,
          marks: run,
          start: offset,
          runIndex,
        });
        offset += index - start;
      }
      segments.push(current);
      offset += 1;
      current = { items: [], start: offset };
      start = index + 1;
    }
    if (start < run.text.length) {
      const text = run.text.slice(start);
      current.items.push({
        text,
        font: fontFor(block, run),
        letterSpacing: tracking,
        marks: run,
        start: offset,
        runIndex,
      });
      offset += text.length;
    }
    runIndex += 1;
  }

  segments.push(current);
  segmentsByBlock.set(block, segments);
  return segments;
}

function preparedSegments(block) {
  let prepared = preparedByBlock.get(block);
  if (prepared) {
    return prepared;
  }
  prepared = segmentsFor(block).map((segment) =>
    segment.items.length
      ? prepareRichInline(segment.items, { whiteSpace: "pre-wrap" })
      : null,
  );
  preparedByBlock.set(block, prepared);
  return prepared;
}

function preparedCode(block) {
  let prepared = preparedByBlock.get(block);
  if (prepared) {
    return prepared;
  }
  prepared = prepareWithSegments(blockText(block), codeFont(), { whiteSpace: "pre-wrap" });
  preparedByBlock.set(block, prepared);
  return prepared;
}

/* --------------------------------------------------------------------------
   Geometry
   -------------------------------------------------------------------------- */

function indentFor(block) {
  let indent = blockIndent(block) * INDENT_STEP;
  if (block.type === "quote") {
    indent += STYLES.quote.indent;
  } else if (block.type === "list") {
    indent += 28 + Math.min(block.depth, 4) * 21;
  }
  return indent;
}

export function imageWidthFor(block, columnWidth) {
  if (Number.isFinite(block.displayWidth) && block.displayWidth > 0) {
    return Math.max(48, Math.min(block.displayWidth, columnWidth));
  }

  const size = imageSize(block.src);
  const natural = size && size.width ? size.width : 0;

  if (block.mode !== "block") {
    const share = columnWidth * 0.42;
    const width = natural ? Math.min(natural, share) : share;
    return Math.max(96, Math.min(width, columnWidth - 120));
  }

  if (natural) {
    return Math.min(natural, columnWidth);
  }
  return Math.min(columnWidth, 560);
}

function imageHeightFor(block, width) {
  const size = imageSize(block.src);
  if (size && size.width && size.height) {
    return Math.round((width * size.height) / size.width);
  }
  return Math.round(width * 0.66);
}

const MIN_TEXT_WIDTH = 110;

function bandFor(obstacles, y, height, indent, columnWidth) {
  const hits = [];
  for (const obstacle of obstacles) {
    if (y + height <= obstacle.y || y >= obstacle.y + obstacle.height) {
      continue;
    }
    hits.push(obstacle);
  }

  if (hits.length === 0) {
    return { x: indent, width: Math.max(48, columnWidth - indent) };
  }

  // Two images meeting a line at once: move the line below both of them.
  if (hits.length > 1) {
    let bottom = 0;
    for (const obstacle of hits) {
      bottom = Math.max(bottom, obstacle.y + obstacle.height);
    }
    return { clearTo: bottom + IMAGE_GAP };
  }

  const obstacle = hits[0];
  const leftWidth = obstacle.x - IMAGE_GAP - indent;
  const rightStart = obstacle.x + obstacle.width + IMAGE_GAP;
  const rightWidth = columnWidth - rightStart;
  const preferRight = rightWidth >= leftWidth;

  if (preferRight) {
    if (rightWidth >= MIN_TEXT_WIDTH) {
      return { x: rightStart, width: rightWidth };
    }
    if (leftWidth >= MIN_TEXT_WIDTH) {
      return { x: indent, width: leftWidth };
    }
  } else {
    if (leftWidth >= MIN_TEXT_WIDTH) {
      return { x: indent, width: leftWidth };
    }
    if (rightWidth >= MIN_TEXT_WIDTH) {
      return { x: rightStart, width: rightWidth };
    }
  }

  // No room beside the image: the line clears it and continues below.
  return { clearTo: obstacle.y + obstacle.height + IMAGE_GAP };
}

function pushFragment(line, fragment, items, x) {
  const item = items[fragment.itemIndex];
  const entry = {
    text: fragment.text,
    x: x + fragment.gapBefore,
    width: fragment.occupiedWidth,
    start: item.start + fragment.sourceStart,
    end: item.start + fragment.sourceEnd,
    runIndex: item.runIndex,
    marks: item.marks,
    font: item.font,
    letterSpacing: item.letterSpacing || 0,
    tabStopAdvance: 0,
    gap: fragment.gapBefore,
    gapRunIndex: fragment.gapItemIndex >= 0 ? items[fragment.gapItemIndex].runIndex : -1,
    lineStartX: line.x,
    spaceExtra: 0,
  };
  line.fragments.push(entry);
  return x + fragment.gapBefore + fragment.occupiedWidth;
}

// A tab advances to the next tab stop, counted from the line's start, exactly
// as the browser paints it. Canvas measures "\t" as nothing, so a caret
// measured with plain text width would sit on the wrong side of every tab.
function textAdvance(fragment, text) {
  const tracking = fragment.letterSpacing || 0;
  const hasTab = text.indexOf("\t") !== -1;
  if (!hasTab) {
    // The common case: one Canvas measurement, and no grapheme walk on every
    // pointer move through a long paragraph.
    return tracking === 0
      ? textWidth(text, fragment.font)
      : textWidth(text, fragment.font) + tracking * graphemeCount(text);
  }

  let position = fragment.x - (fragment.lineStartX || 0);
  const start = position;
  let index = 0;

  while (index < text.length) {
    const tab = text.indexOf("\t", index);
    const end = tab === -1 ? text.length : tab;
    if (end > index) {
      const run = text.slice(index, end);
      const advance = textWidth(run, fragment.font) + tracking * graphemeCount(run);
      position += advance;
    }
    if (tab === -1) {
      break;
    }
    const stop = tabStopAdvance(fragment);
    if (stop > 0) {
      position += stop - (position - Math.floor(position / stop) * stop);
    }
    index = tab + 1;
  }

  return position - start;
}

function tabStopAdvance(fragment) {
  if (fragment.tabStopAdvance) {
    return fragment.tabStopAdvance;
  }
  return (textWidth(" ", fragment.font) + (fragment.letterSpacing || 0)) * 8;
}

function countSpaces(text) {
  let count = 0;
  for (let index = 0; index < text.length; index += 1) {
    if (text[index] === " ") {
      count += 1;
    }
  }
  return count;
}

export function fragmentTextWidth(fragment, text) {
  const extra = (fragment.spaceExtra || 0) * countSpaces(text);
  if (text === fragment.text) {
    return fragment.width + extra;
  }
  // A heading's letter-spacing is painted between its graphemes, so a caret
  // inside a fragment sits one tracking step per grapheme before the width of
  // its text alone would suggest. Tabs need their own tab stops.
  return textAdvance(fragment, text) + extra;
}

function graphemeCount(text) {
  return Math.max(0, graphemeBoundaries(text).length - 1);
}

function paintedFragmentWidth(fragment) {
  return (
    textWidth(fragment.text, fragment.font) +
    (fragment.letterSpacing || 0) * graphemeCount(fragment.text) +
    (fragment.spaceExtra || 0) * countSpaces(fragment.text)
  );
}

function trailingSpaces(text) {
  let count = 0;
  while (count < text.length && text[text.length - 1 - count] === " ") {
    count += 1;
  }
  return count;
}

function justifyLine(line) {
  const extra = line.width - line.contentWidth;
  if (extra <= 0.01) {
    return;
  }

  let slots = 0;
  for (const fragment of line.fragments) {
    slots += fragment.gap > 0 ? 1 : 0;
    slots += countSpaces(fragment.text);
  }
  // Trailing spaces hang at the line end; they are not expansion opportunities.
  const lastFragment = line.fragments[line.fragments.length - 1];
  if (lastFragment) {
    slots -= trailingSpaces(lastFragment.text);
  }
  if (!slots) {
    return;
  }

  const spaceExtra = extra / slots;
  let shift = 0;
  for (const fragment of line.fragments) {
    if (fragment.gap > 0) {
      fragment.gap += spaceExtra;
      shift += spaceExtra;
    }
    fragment.x += shift;
    fragment.spaceExtra = spaceExtra;
    shift += countSpaces(fragment.text) * spaceExtra;
  }
  line.contentWidth = line.width;
  line.spaceExtra = spaceExtra;
}

function alignLine(line, align) {
  if (!line.fragments.length) {
    if (align === "center") {
      line.x += line.width / 2;
    } else if (align === "right") {
      line.x += line.width;
    }
    return;
  }

  if (align === "center" || align === "right") {
    const shift = Math.max(0, line.width - line.contentWidth) * (align === "center" ? 0.5 : 1);
    if (shift > 0) {
      line.x += shift;
      for (const fragment of line.fragments) {
        fragment.x += shift;
      }
    }
    return;
  }

  if (align === "justify" && !line.lastOfSegment) {
    justifyLine(line);
  }
}

function layoutRichBlock(block, columnWidth, top, obstacles, style) {
  const rawSegments = segmentsFor(block);
  const preparedAll = preparedSegments(block);
  const lineHeight = style.size * style.lineHeight;
  const indent = indentFor(block);
  const lines = [];
  let y = top;

  for (let index = 0; index < preparedAll.length; index += 1) {
    const prepared = preparedAll[index];
    const segment = rawSegments[index];
    const items = segment.items;
    const isLast = index === preparedAll.length - 1;
    const segmentStart = lines.length;

    // A hard break at the very end of a block opens a new segment that holds
    // nothing; HTML draws one line for it, not two.
    if (!prepared && isLast && index > 0) {
      break;
    }

    if (!prepared) {
      lines.push({
        y,
        x: indent,
        boxX: indent,
        boxRight: indent + Math.max(48, columnWidth - indent),
        width: Math.max(48, columnWidth - indent),
        height: lineHeight,
        fragments: [],
        contentWidth: 0,
        offsetStart: segment.start,
        offsetEnd: segment.start,
      });
      lines[lines.length - 1].lastOfSegment = true;
      y += lineHeight;
      continue;
    }

    let cursor = { itemIndex: 0, segmentIndex: 0, graphemeIndex: 0 };
    let guard = 0;

    while (guard < 4000) {
      guard += 1;

      let band = bandFor(obstacles, y, lineHeight, indent, columnWidth);
      let clears = 0;
      while (band.clearTo !== undefined && clears < 6) {
        y = Math.max(y, band.clearTo);
        band = bandFor(obstacles, y, lineHeight, indent, columnWidth);
        clears += 1;
      }
      if (band.clearTo !== undefined) {
        y = Math.max(y, band.clearTo);
        band = { x: indent, width: Math.max(48, columnWidth - indent) };
      }

      const x = band.x;
      const available = Math.max(48, band.width);
      const range = layoutNextRichInlineLineRange(prepared, available, cursor);
      if (!range) {
        break;
      }
      const materialized = materializeRichInlineLineRange(prepared, range);
      const line = {
        y,
        x,
        boxX: x,
        boxRight: x + available,
        width: available,
        height: lineHeight,
        fragments: [],
        contentWidth: 0,
        offsetStart: segment.start,
        offsetEnd: segment.start,
        softWrapped: lines.length > segmentStart,
      };
      let cursorX = x;
      for (const fragment of materialized.fragments) {
        cursorX = pushFragment(line, fragment, items, cursorX);
      }
      line.contentWidth = cursorX - x;
      if (line.fragments.length) {
        line.offsetStart = line.fragments[0].start;
        line.offsetEnd = line.fragments[line.fragments.length - 1].end;
        const last = line.fragments[line.fragments.length - 1];
        // Pretext hangs spaces at a soft wrap and leaves their advance out of
        // the line's width. The view paints each line as its own block, where
        // the browser does charge for that space, so keep the painted width
        // for carets and clicks. Alignment still uses the visible width, so a
        // right-aligned line ends its glyphs at the margin, not one space
        // before it.
        if (last.text.endsWith(" ")) {
          const painted = paintedFragmentWidth(last);
          if (painted > last.width + 0.5) {
            // Pretext already hung this line's trailing space, so the width it
            // reported is the visible one. Keep it for alignment, but paint the
            // full fragment so the caret after the space sits where the browser
            // puts it.
            last.width = painted;
          } else {
            // The final line's trailing space is still in the reported width.
            // Hang it for alignment without losing it from the caret width.
            const trailing = trailingSpaces(last.text);
            line.contentWidth =
              cursorX -
              x -
              (textWidth(" ".repeat(trailing), last.font) + (last.letterSpacing || 0) * trailing);
            last.width = painted;
          }
        }
      }
      lines.push(line);
      y += lineHeight;
      cursor = range.end;
    }

    if (lines.length > segmentStart) {
      lines[lines.length - 1].lastOfSegment = true;
    }
  }

  const align = blockAlignment(block);
  for (const line of lines) {
    alignLine(line, align);
  }
  return lines;
}

function layoutCodeBlock(block, columnWidth, top, style, obstacles) {
  const prepared = preparedCode(block);
  const font = codeFont();
  const lineHeight = style.size * style.lineHeight;
  const innerWidth = Math.max(40, columnWidth - style.paddingX * 2);
  const lines = [];
  let cursor = { segmentIndex: 0, graphemeIndex: 0 };
  let y = top + style.padding;
  let previousEnd = 0;
  let guard = 0;

  while (guard < 4000) {
    guard += 1;

    let band = bandFor(obstacles, y, lineHeight, style.paddingX, columnWidth);
    let clears = 0;
    while (band.clearTo !== undefined && clears < 6) {
      y = Math.max(y, band.clearTo);
      band = bandFor(obstacles, y, lineHeight, style.paddingX, columnWidth);
      clears += 1;
    }
    if (band.clearTo !== undefined) {
      y = Math.max(y, band.clearTo);
      band = { x: style.paddingX, width: innerWidth };
    }

    const available = Math.max(40, band.width);
    const range = layoutNextLineRange(prepared, available, cursor);
    if (!range) {
      break;
    }
    const line = materializeLineRange(prepared, range);
    const offsetStart = codeOffset(prepared, range.start);
    // A hard break's newline is consumed between two lines, so the line owns
    // only its visible text, not the line feed after it.
    const offsetEnd = offsetStart + line.text.length;
    const width = Math.max(range.width, textWidth(line.text, font));
    lines.push({
      y,
      x: band.x,
      width: available,
      height: lineHeight,
      text: line.text,
      contentWidth: width,
      offsetStart,
      offsetEnd,
      softWrapped: lines.length > 0 && offsetStart === previousEnd,
      code: true,
      fragments: [
        {
          text: line.text,
          x: band.x,
          width,
          start: offsetStart,
          end: offsetEnd,
          font,
          letterSpacing: 0,
          tabStopAdvance: prepared.tabStopAdvance || 0,
          gap: 0,
          spaceExtra: 0,
          marks: {},
          lineStartX: band.x,
        },
      ],
    });
    y += lineHeight;
    cursor = range.end;
    previousEnd = offsetEnd;
  }

  if (!lines.length) {
    lines.push({
      y: top + style.padding,
      x: style.paddingX,
      width: innerWidth,
      height: lineHeight,
      text: "",
      contentWidth: 0,
      offsetStart: 0,
      offsetEnd: 0,
      code: true,
      fragments: [
        {
          text: "",
          x: style.paddingX,
          width: 0,
          start: 0,
          end: 0,
          font,
          letterSpacing: 0,
          tabStopAdvance: prepared.tabStopAdvance || 0,
          gap: 0,
          spaceExtra: 0,
          marks: {},
          lineStartX: style.paddingX,
        },
      ],
    });
    y += lineHeight;
  }

  return { lines, height: y - top + style.padding };
}

function codeOffset(prepared, cursor) {
  const starts = prepared.sourceStarts || (prepared.sourceStarts = segmentStarts(prepared.segments));
  if (cursor.segmentIndex >= starts.length) {
    const last = starts.length ? starts[starts.length - 1] + prepared.segments[prepared.segments.length - 1].length : 0;
    return last;
  }
  let offset = starts[cursor.segmentIndex];
  if (cursor.graphemeIndex > 0) {
    const ends = getGraphemeEnds(prepared, cursor.segmentIndex);
    offset += ends[Math.min(cursor.graphemeIndex, ends.length) - 1] || 0;
  }
  return offset;
}

function segmentStarts(segments) {
  const starts = [];
  let offset = 0;
  for (const segment of segments) {
    starts.push(offset);
    offset += segment.length;
  }
  return starts;
}

/* --------------------------------------------------------------------------
   Tables
   -------------------------------------------------------------------------- */

// One pseudo-block stands in for every cell so fontFor() resolves the table
// face without each cell carrying a block type.
const CELL_BLOCK = { type: "table" };

function cellFacet(runs, header) {
  return { runs, header };
}

function cellMarks(run, header) {
  return header ? { ...run, b: true } : run;
}

// The cell's runs cut at hard breaks, with offsets relative to the whole table
// so fragments keep the editor's flat selection offsets.
function cellSegments(facet, startOffset) {
  const style = STYLES.table;
  const tracking = style.tracking ? style.tracking * style.size : 0;
  const segments = [];
  let current = { items: [], start: startOffset };
  let offset = startOffset;
  let runIndex = 0;

  for (const run of facet.runs) {
    const marks = cellMarks(run, facet.header);
    let start = 0;
    for (let index = 0; index < run.text.length; index += 1) {
      if (run.text[index] !== "\n") {
        continue;
      }
      if (index > start) {
        current.items.push({
          text: run.text.slice(start, index),
          font: fontFor(CELL_BLOCK, marks),
          letterSpacing: tracking,
          marks,
          start: offset,
          runIndex,
        });
        offset += index - start;
      }
      segments.push(current);
      offset += 1;
      current = { items: [], start: offset };
      start = index + 1;
    }
    if (start < run.text.length) {
      const text = run.text.slice(start);
      current.items.push({
        text,
        font: fontFor(CELL_BLOCK, marks),
        letterSpacing: tracking,
        marks,
        start: offset,
        runIndex,
      });
      offset += text.length;
    }
    runIndex += 1;
  }

  segments.push(current);
  return segments;
}

function cellPrepared(facet) {
  const key = facet.header ? "header" : "body";
  let cached = preparedByCellRuns.get(facet.runs);
  if (!cached) {
    cached = {};
    preparedByCellRuns.set(facet.runs, cached);
  }
  if (!cached[key]) {
    cached[key] = cellSegments(facet, 0).map((segment) =>
      segment.items.length ? prepareRichInline(segment.items, { whiteSpace: "pre-wrap" }) : null,
    );
  }
  return cached[key];
}

function cellSegmentWidth(segment) {
  let width = 0;
  for (const item of segment.items) {
    width += textWidth(item.text, item.font) + (item.letterSpacing || 0) * graphemeCount(item.text);
  }
  return width;
}

// The widest hard-break line of a cell, before padding.
function cellNaturalWidth(facet) {
  let widest = 0;
  for (const segment of cellSegments(facet, 0)) {
    widest = Math.max(widest, cellSegmentWidth(segment));
  }
  return widest;
}

// Column edges that fill the paper. Natural widths win when they fit; a wider
// table shrinks every column proportionally above a readable minimum.
function tableColumns(naturals, totalWidth) {
  const count = naturals.length;
  const desired = naturals.map((width) =>
    Math.max(TABLE_MIN_COLUMN, Math.ceil(width) + TABLE_PAD_X * 2 + TABLE_BORDER * 2),
  );
  const desiredTotal = desired.reduce((sum, width) => sum + width, 0);
  let widths;
  if (desiredTotal <= totalWidth) {
    widths = desired.map((width) => (width * totalWidth) / desiredTotal);
  } else if (totalWidth <= count * TABLE_MIN_COLUMN) {
    widths = new Array(count).fill(totalWidth / count);
  } else {
    const spare = totalWidth - count * TABLE_MIN_COLUMN;
    const excess = desiredTotal - count * TABLE_MIN_COLUMN;
    widths = desired.map((width) => TABLE_MIN_COLUMN + ((width - TABLE_MIN_COLUMN) * spare) / excess);
  }

  const sample = widths.reduce((sum, width) => sum + width, 0) || 1;
  const edges = [0];
  let cumulative = 0;
  for (let index = 0; index < count; index += 1) {
    cumulative += widths[index];
    edges.push(index === count - 1 ? totalWidth : Math.round((cumulative * totalWidth) / sample));
  }
  return edges.slice(0, -1).map((x, index) => ({ x, width: edges[index + 1] - x }));
}

function layoutCellLines(facet, width, x, startOffset) {
  const segments = cellSegments(facet, startOffset);
  const preparedAll = cellPrepared(facet);
  const lineHeight = TABLE_LINE;
  const lines = [];
  let y = 0;

  for (let index = 0; index < preparedAll.length; index += 1) {
    const prepared = preparedAll[index];
    const segment = segments[index];
    const items = segment.items;
    const isLast = index === preparedAll.length - 1;
    const segmentStart = lines.length;

    if (!prepared && isLast && index > 0) {
      break;
    }

    if (!prepared) {
      lines.push({
        y,
        x,
        boxX: x,
        boxRight: x + width,
        width,
        height: lineHeight,
        fragments: [],
        contentWidth: 0,
        offsetStart: segment.start,
        offsetEnd: segment.start,
      });
      lines[lines.length - 1].lastOfSegment = true;
      y += lineHeight;
      continue;
    }

    let cursor = { itemIndex: 0, segmentIndex: 0, graphemeIndex: 0 };
    let guard = 0;

    while (guard < 4000) {
      guard += 1;
      const range = layoutNextRichInlineLineRange(prepared, width, cursor);
      if (!range) {
        break;
      }
      const materialized = materializeRichInlineLineRange(prepared, range);
      const line = {
        y,
        x,
        boxX: x,
        boxRight: x + width,
        width,
        height: lineHeight,
        fragments: [],
        contentWidth: 0,
        offsetStart: segment.start,
        offsetEnd: segment.start,
        softWrapped: lines.length > segmentStart,
      };
      let cursorX = x;
      for (const fragment of materialized.fragments) {
        cursorX = pushFragment(line, fragment, items, cursorX);
      }
      line.contentWidth = cursorX - x;
      if (line.fragments.length) {
        line.offsetStart = line.fragments[0].start;
        line.offsetEnd = line.fragments[line.fragments.length - 1].end;
        const last = line.fragments[line.fragments.length - 1];
        // A space hanging at a soft wrap is still painted by the DOM's line, so
        // the caret after it must use the painted width.
        if (last.text.endsWith(" ")) {
          const painted = paintedFragmentWidth(last);
          if (painted > last.width + 0.5) {
            last.width = painted;
          }
        }
      }
      lines.push(line);
      y += lineHeight;
      cursor = range.end;
    }

    if (lines.length > segmentStart) {
      lines[lines.length - 1].lastOfSegment = true;
    }
  }

  return { lines, height: y };
}

function layoutTable(block, columnWidth, top, obstaclesByTop) {
  const rows = Array.isArray(block.rows) && block.rows.length ? block.rows : [[]];
  const columnCount = Math.max(1, tableColumnCount(block));
  const ranges = tableCellRanges(block);
  const facets = rows.map((cells, row) => cells.map((runs) => cellFacet(runs, row === 0)));

  const naturals = new Array(columnCount).fill(0);
  for (const cells of facets) {
    for (let column = 0; column < cells.length; column += 1) {
      naturals[column] = Math.max(naturals[column], cellNaturalWidth(cells[column]));
    }
  }
  const columns = tableColumns(naturals, columnWidth);

  const laidRows = [];
  let height = 0;
  let rangeIndex = 0;

  for (let row = 0; row < rows.length; row += 1) {
    const cellLayouts = [];
    let rowHeight = TABLE_LINE + TABLE_PAD_Y * 2;
    for (let column = 0; column < columnCount; column += 1) {
      const facet = facets[row][column] || cellFacet([], row === 0);
      const entry = columns[column];
      const range = ranges[rangeIndex] || { start: 0, end: 0 };
      rangeIndex += 1;
      const contentX = entry.x + TABLE_PAD_X + TABLE_BORDER;
      const contentWidth = Math.max(24, entry.width - TABLE_PAD_X * 2 - TABLE_BORDER * 2);
      const cell = layoutCellLines(facet, contentWidth, contentX, range.start);
      rowHeight = Math.max(rowHeight, cell.height + TABLE_PAD_Y * 2);
      cellLayouts.push({
        row,
        column,
        x: entry.x,
        width: entry.width,
        offsetStart: range.start,
        offsetEnd: range.end,
        lines: cell.lines,
        contentX,
      });
    }

    laidRows.push({ row, height: rowHeight, cells: cellLayouts });
    height += rowHeight;
  }

  // The table spans the column. Clear images only where they intersect its
  // measured height, including any it meets after moving down.
  for (const obstacle of obstaclesByTop) {
    if (obstacle.y >= top + height) {
      break;
    }
    const bottom = obstacle.y + obstacle.height;
    if (bottom > top) {
      top = bottom + IMAGE_GAP;
    }
  }

  const lines = [];
  let y = top;
  for (const row of laidRows) {
    row.top = y;
    for (const cell of row.cells) {
      cell.top = y;
      cell.height = row.height;
      for (const line of cell.lines) {
        line.y += y + TABLE_PAD_Y;
        lines.push(line);
      }
    }
    y += row.height;
  }

  return {
    top,
    height,
    lines,
    table: { x: 0, y: top, width: columnWidth, columns, rows: laidRows },
  };
}

// Cell descriptors in row-major order for the editor's pointer and arrow keys.
export function tableEntryCells(entry) {
  const cells = [];
  if (!entry || !entry.table) {
    return cells;
  }
  for (const row of entry.table.rows) {
    cells.push(...row.cells);
  }
  return cells;
}

export function tableCellEntryAtOffset(entry, offset) {
  const cells = tableEntryCells(entry);
  if (!cells.length) {
    return null;
  }
  for (const cell of cells) {
    if (offset <= cell.offsetEnd) {
      return cell;
    }
  }
  return cells[cells.length - 1];
}

export function tableCellEntryAt(entry, row, column) {
  const rows = entry && entry.table ? entry.table.rows : [];
  const cells = rows[row] ? rows[row].cells : null;
  return cells && cells[column] ? cells[column] : null;
}

// Which cell of a table entry holds a document-space point. Used by the view
// to place the per-cell options button under the pointer.
export function tableCellAtPoint(entry, x, y) {
  if (!entry || !entry.table || !entry.table.rows.length) {
    return null;
  }
  const rows = entry.table.rows;
  let row = rows[rows.length - 1];
  for (const candidate of rows) {
    if (y < candidate.top + candidate.height) {
      row = candidate;
      break;
    }
  }
  const cells = row.cells;
  let cell = cells[cells.length - 1];
  for (const candidate of cells) {
    if (x < candidate.x + candidate.width) {
      cell = candidate;
      break;
    }
  }
  return cell;
}

// The line and line index holding a flat offset inside one cell.
function cellLineAtOffset(cell, offset) {
  for (let index = 0; index < cell.lines.length; index += 1) {
    const line = cell.lines[index];
    if (!line.fragments.length) {
      if (offset === line.offsetStart) {
        return { line, index };
      }
      continue;
    }
    if (offset <= line.fragments[line.fragments.length - 1].end) {
      return { line, index };
    }
  }
  const index = Math.max(0, cell.lines.length - 1);
  return { line: cell.lines[index], index };
}

export function tablePositionAtOffset(entry, offset) {
  const cell = tableCellEntryAtOffset(entry, offset);
  if (!cell) {
    return null;
  }
  const { line, index } = cellLineAtOffset(cell, offset);
  return { cell, line, lineIndex: index, row: cell.row, column: cell.column };
}

// The flat offset closest to `x` on one laid-out line.
export function lineOffsetAtX(line, x, character) {
  if (!line || !line.fragments.length) {
    return line ? line.offsetStart || 0 : 0;
  }
  if (character) {
    const fragment = line.fragments.find((part) => x < xForOffset(part, part.end)) ?? line.fragments.at(-1);
    const boundaries = graphemeBoundaries(fragment.text);
    return fragment.start + boundaries[graphemeAtX(fragment, x, boundaries)];
  }
  let best = { offset: line.fragments[0].start, distance: Infinity };
  for (const fragment of line.fragments) {
    for (const offset of offsetCandidates(fragment, x)) {
      const distance = Math.abs(xForOffset(fragment, offset) - x);
      if (distance < best.distance || (distance === best.distance && offset < best.offset)) {
        best = { offset, distance };
      }
    }
  }
  return best.offset;
}

function tablePointToOffset(entry, x, y, options) {
  const table = entry.table;
  let row = table.rows[table.rows.length - 1];
  for (const candidate of table.rows) {
    if (y < candidate.top + candidate.height) {
      row = candidate;
      break;
    }
  }
  let cell = row.cells[row.cells.length - 1];
  for (const candidate of row.cells) {
    if (x < candidate.x + candidate.width) {
      cell = candidate;
      break;
    }
  }
  if (!cell.lines.length) {
    return cell.offsetStart;
  }
  let line = cell.lines[cell.lines.length - 1];
  for (const candidate of cell.lines) {
    if (y < candidate.y + candidate.height) {
      line = candidate;
      break;
    }
  }
  if (!line.fragments.length) {
    return line.offsetStart || cell.offsetStart;
  }
  return lineOffsetAtX(line, x, options && options.character);
}

/* --------------------------------------------------------------------------
   Document layout
   -------------------------------------------------------------------------- */

export function layoutDocument(blocks, columnWidth) {
  let obstacles = [];
  let layout = null;

  // Text widths depend on where the images are, and an image is anchored to
  // the flow position of its block, which depends on the text. Two or three
  // passes settle it; the last one is the layout we keep.
  for (let pass = 0; pass < 3; pass += 1) {
    layout = layoutPass(blocks, columnWidth, obstacles, false);
    const next = collectObstacles(layout);
    if (sameObstacles(next, obstacles)) {
      layout.obstacles = next;
      return layout;
    }
    obstacles = next;
  }

  // Not settled (usually several wrapped images whose anchors keep moving):
  // lay the text out against the last positions and keep the images there, so
  // no line can end up under an image.
  layout = layoutPass(blocks, columnWidth, obstacles, true);
  layout.obstacles = obstacles;
  return layout;
}

// A blank line the writer typed with Enter is an empty paragraph. It keeps its
// place in the flow like any other paragraph, but leaves no paragraph gap below
// it, so it adds exactly one line of space instead of a line plus a gap.
//
// The gap above it must not depend on its own emptiness: the caret Enter moves
// onto the new line has to stay there when the first character arrives. A blank
// line that skipped the margin above would sit one line higher than the same
// line once it holds text, and the text would jump a line down as it was typed.
function isBlankLine(block) {
  return block.type === "p" && block.source !== true && blockText(block).length === 0;
}

function listMarkerText(blocks, index) {
  const block = blocks[index];
  if (!block.ordered) {
    return "\u2022";
  }
  let number = 1;
  for (let cursor = index - 1; cursor >= 0; cursor -= 1) {
    const previous = blocks[cursor];
    if (previous.type !== "list") {
      break;
    }
    if (previous.depth > block.depth) {
      continue;
    }
    if (previous.depth !== block.depth || !previous.ordered) {
      break;
    }
    number += 1;
  }
  return number + ".";
}

function layoutPass(blocks, columnWidth, obstacles, pinned) {
  const laid = [];
  let y = DOC_TOP;
  let previousAfter = 0;
  let maxImageBottom = 0;
  let obstacleIndex = 0;
  let tableObstacles;

  for (let index = 0; index < blocks.length; index += 1) {
    const block = blocks[index];
    const style = styleFor(block);
    const blank = isBlankLine(block);

    if (block.type === "image") {
      const width = imageWidthFor(block, columnWidth);
      const height = imageHeightFor(block, width);

      if (block.mode !== "block") {
        const anchorTop = y;
        const preferredX = Number.isFinite(block.x) ? block.x : (columnWidth - width) / 2;
        const presetX =
          block.mode === "left" ? 0 : block.mode === "right" ? columnWidth - width : clamp(preferredX, 0, Math.max(0, columnWidth - width));
        // A free image keeps the document position it was dropped at, so text
        // around it can be laid out once and cannot chase the image. Presets
        // still sit at the flow position of their block.
        let preferredY =
          block.mode === "free" && Number.isFinite(block.y) ? Math.max(DOC_TOP, block.y) : anchorTop;
        let imageX = presetX;

        const fixed = pinned ? obstacles[obstacleIndex] : null;
        if (fixed) {
          imageX = fixed.x;
          preferredY = fixed.y;
        }
        obstacleIndex += 1;

        maxImageBottom = Math.max(maxImageBottom, preferredY + height);
        laid.push({
          block,
          index,
          top: anchorTop,
          height: 0,
          lines: [],
          image: { x: imageX, y: preferredY, width, height },
        });
        previousAfter = 0;
        continue;
      }

      y += Math.max(previousAfter, 26);
      laid.push({
        block,
        index,
        top: y,
        height,
        lines: [],
        image: { x: (columnWidth - width) / 2, y, width, height },
      });
      y += height;
      previousAfter = 26;
      continue;
    }

    if (block.type === "divider") {
      y += Math.max(previousAfter, DIVIDER_BEFORE);
      laid.push({
        block,
        index,
        top: y,
        height: DIVIDER_HEIGHT,
        lines: [],
        divider: true,
      });
      y += DIVIDER_HEIGHT;
      previousAfter = DIVIDER_AFTER;
      continue;
    }

    // Every block, blank line included, starts after the gap the block above it
    // leaves. A blank line then leaves no gap of its own (see previousAfter
    // below), so it keeps exactly one line of space.
    y += Math.max(previousAfter, index === 0 ? 0 : style.before);

    if (block.type === "code") {
      const code = layoutCodeBlock(block, columnWidth, y, style, obstacles);
      laid.push({
        block,
        index,
        top: y,
        height: code.height,
        lines: code.lines,
        box: { x: 0, y, width: columnWidth, height: code.height },
      });
      y += code.height;
      previousAfter = style.after;
      continue;
    }

    if (block.type === "table") {
      // Keep the original order for matching pinned images to their blocks.
      tableObstacles ??= obstacles.slice().sort((a, b) => a.y - b.y);
      const table = layoutTable(block, columnWidth, y, tableObstacles);
      laid.push({
        block,
        index,
        top: table.top,
        height: table.height,
        lines: table.lines,
        table: table.table,
      });
      y = table.top + table.height;
      previousAfter = style.after;
      continue;
    }

    const lines = layoutRichBlock(block, columnWidth, y, obstacles, style);
    const height = lines.length ? lines[lines.length - 1].y + lines[lines.length - 1].height - y : 0;
    laid.push({
      block,
      index,
      top: y,
      height,
      lines,
      quote: block.type === "quote",
      list: block.type === "list",
      marker: block.type === "list"
        ? {
            x: (lines.length ? lines[0].x : indentFor(block)) - 14,
            y: lines.length ? lines[0].y : y,
            text: listMarkerText(blocks, index),
          }
        : null,
    });
    y += height;
    // A blank line leaves no paragraph gap below it; whatever follows keeps its
    // own space above. Together with the gap above, that is its one line.
    previousAfter = blank ? 0 : style.after;
  }

  return { blocks: laid, height: Math.max(y, maxImageBottom), width: columnWidth };
}

function collectObstacles(layout) {
  const obstacles = [];
  for (const entry of layout.blocks) {
    if (entry.block.type === "image" && entry.block.mode !== "block" && entry.image) {
      obstacles.push({
        x: entry.image.x,
        y: entry.image.y,
        width: entry.image.width,
        height: entry.image.height,
      });
    }
  }
  return obstacles;
}

function sameObstacles(a, b) {
  if (a.length !== b.length) {
    return false;
  }
  for (let index = 0; index < a.length; index += 1) {
    if (Math.abs(a[index].x - b[index].x) > 0.5 || Math.abs(a[index].y - b[index].y) > 0.5) {
      return false;
    }
  }
  return true;
}

function clamp(value, min, max) {
  return Math.min(Math.max(value, min), max);
}

/* --------------------------------------------------------------------------
   Queries
   -------------------------------------------------------------------------- */

export function blockEntry(layout, index) {
  return layout.blocks[index] || layout.blocks[layout.blocks.length - 1] || null;
}

export function entryAtY(layout, y) {
  for (const entry of layout.blocks) {
    if (y < entry.top + entry.height) {
      return entry;
    }
  }
  return layout.blocks[layout.blocks.length - 1] || null;
}

export function lineAtY(entry, y) {
  if (!entry || !entry.lines.length) {
    return null;
  }
  for (const line of entry.lines) {
    if (y < line.y + line.height) {
      return line;
    }
  }
  return entry.lines[entry.lines.length - 1];
}

export function pointToOffset(entry, x, y, { character = false } = {}) {
  if (!entry || isAtomicBlock(entry.block)) {
    return 0;
  }
  if (entry.table) {
    return tablePointToOffset(entry, x, y, { character });
  }
  const line = lineAtY(entry, y);
  if (!line) {
    return 0;
  }
  if (!line.fragments.length) {
    return line.offsetStart || 0;
  }

  if (character) {
    // A double-click targets the character under the pointer, while a normal
    // click can place the caret on either side of it.
    const fragment = line.fragments.find((part) => x < xForOffset(part, part.end)) ?? line.fragments.at(-1);
    const boundaries = graphemeBoundaries(fragment.text);
    return fragment.start + boundaries[graphemeAtX(fragment, x, boundaries)];
  }

  let best = { offset: line.fragments[0].start, distance: Infinity };
  for (const fragment of line.fragments) {
    for (const offset of offsetCandidates(fragment, x)) {
      const distance = Math.abs(xForOffset(fragment, offset) - x);
      if (distance < best.distance || (distance === best.distance && offset < best.offset)) {
        best = { offset, distance };
      }
    }
  }
  return best.offset;
}

// The boundaries on either side of a click inside a fragment, plus the
// fragment's own edges. Choosing between them by distance makes a click on the
// right half of a glyph put the caret after it, as every text editor does.
function offsetCandidates(fragment, x) {
  const offsets = [fragment.start, fragment.end];
  if (x > fragment.x && x < fragment.x + fragmentTextWidth(fragment, fragment.text)) {
    const boundaries = graphemeBoundaries(fragment.text);
    const hit = graphemeAtX(fragment, x, boundaries);
    offsets.push(fragment.start + boundaries[hit], fragment.start + boundaries[hit + 1]);
  }
  return offsets;
}

function graphemeAtX(fragment, x, boundaries) {
  let low = 0;
  let high = boundaries.length - 2;
  while (low < high) {
    const middle = Math.ceil((low + high) / 2);
    if (xForOffset(fragment, fragment.start + boundaries[middle]) <= x) {
      low = middle;
    } else {
      high = middle - 1;
    }
  }
  return low;
}

function xForOffset(fragment, offset) {
  const cut = Math.max(0, Math.min(fragment.text.length, offset - fragment.start));
  return fragment.x + fragmentTextWidth(fragment, fragment.text.slice(0, cut));
}

export function caretPoint(entry, offset, hintLine) {
  if (!entry || isAtomicBlock(entry.block) || !entry.lines.length) {
    return null;
  }

  let fallback = null;
  const lastLine = entry.lines[entry.lines.length - 1];

  for (let index = 0; index < entry.lines.length; index += 1) {
    const line = entry.lines[index];
    if (!line.fragments.length) {
      // An empty line owns the offset it starts at. The very end of a block
      // that stops on a hard break belongs to its last painted empty line,
      // because the final empty segment opens no further line.
      if (offset === line.offsetStart || (line === lastLine && offset === entryOffsetEnd(entry))) {
        fallback = { x: line.x, y: line.y, height: line.height, line };
      }
      continue;
    }

    const first = line.fragments[0];
    const last = line.fragments[line.fragments.length - 1];

    // A soft wrap shares one offset between the end of a line and the start of
    // the next. The caller's hint decides which side shows the caret: moving
    // down or clicking onto the new line works at its start, while typing a
    // space at the end of a line keeps the caret at that line's end.
    const next = entry.lines[index + 1];
    if (
      hintLine === next &&
      next &&
      next.fragments.length &&
      offset === line.offsetEnd &&
      next.offsetStart === offset
    ) {
      continue;
    }

    if (offset < first.start) {
      fallback = fallback || { x: first.x, y: line.y, height: line.height, line };
      continue;
    }
    if (offset > last.end) {
      fallback = { x: last.x + fragmentTextWidth(last, last.text), y: line.y, height: line.height, line };
      continue;
    }

    for (const fragment of line.fragments) {
      if (offset <= fragment.end) {
        return {
          x: xForOffset(fragment, offset),
          y: line.y,
          height: line.height,
          line,
        };
      }
    }
  }

  return fallback;
}

export function entryOffsetEnd(entry) {
  if (!entry || !entry.block || isAtomicBlock(entry.block)) {
    return 0;
  }
  return blockText(entry.block).length;
}

export function selectionRects(entry, start, end) {
  const rects = [];
  if (!entry || isAtomicBlock(entry.block)) {
    return rects;
  }
  for (const line of entry.lines) {
    if (!line.fragments.length) {
      continue;
    }
    const lineStart = line.fragments[0].start;
    const lineEnd = line.fragments[line.fragments.length - 1].end;
    if (end <= lineStart || start >= lineEnd) {
      continue;
    }
    const from = xClamp(line, Math.max(start, lineStart));
    const to = xClamp(line, Math.min(end, lineEnd));
    if (to > from) {
      rects.push({ x: from, y: line.y, width: to - from, height: line.height });
    }
  }
  return rects;
}

function xClamp(line, offset) {
  for (const fragment of line.fragments) {
    if (offset <= fragment.end) {
      return xForOffset(fragment, offset);
    }
  }
  const last = line.fragments[line.fragments.length - 1];
  return last.x + fragmentTextWidth(last, last.text);
}

let segmenter = null;
let segmenterChecked = false;

function ensureGraphemeSegmenter() {
  if (!segmenterChecked) {
    segmenterChecked = true;
    try {
      segmenter = new Intl.Segmenter("en", { granularity: "grapheme" });
    } catch (error) {
      segmenter = null;
    }
  }
  return segmenter;
}

export function graphemeBoundaries(text) {
  if (!text) {
    return [0];
  }
  const splitter = ensureGraphemeSegmenter();
  if (!splitter) {
    const points = [];
    // Pretext already ships Unicode character-break tables. Use the full
    // table here so caret movement can also reach nonprinting characters.
    findGraphemeEnds("chromium/char", text, 0, text.length, points);
    points.unshift(0);
    return points;
  }
  const points = [0];
  for (const part of splitter.segment(text)) {
    points.push(part.index + part.segment.length);
  }
  return points;
}

export function graphemeBoundaryAtOrAfter(text, offset) {
  const splitter = ensureGraphemeSegmenter();
  if (splitter) {
    const part = splitter.segment(text).containing(offset);
    return part && part.index < offset ? part.index + part.segment.length : offset;
  }
  return graphemeBoundaries(text).find((boundary) => boundary >= offset) ?? offset;
}
