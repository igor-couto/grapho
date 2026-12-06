import assert from "node:assert/strict";
import { test } from "node:test";
import {
  DRAWING_COORDINATE_LIMIT, drawingTextLayout, elementAngle, elementBounds, elementCenter,
  elementLocalPoint, elementMidpoint, elementTransform, elementWithAngle, elementWorldBounds, elementWorldPoint,
  flipElement, hitsSegment, hitTest, isCornerHandle, moveElement, normalizeAngle, renderElement,
  resizeCentered, resizeElement, resizeRotatedElement, rotatePoint, selectionHandles, simulatedPencilPressure,
} from "../assets/draw-geometry.js";

// The geometry module measures text with a canvas, which Node does not have.
// This stub gives every character half the font size in width so scaling can be
// checked without a browser. It also builds plain nodes for renderElement, whose
// output the background test reads like an SVG tree.
function svgNode(tag) {
  return {
    tagName: tag, attributes: {}, children: [], dataset: {}, value: "",
    setAttribute(name, value) { this.attributes[name] = String(value); },
    setAttributeNS(_namespace, name, value) { this.attributes[name] = String(value); },
    getAttribute(name) { return Object.hasOwn(this.attributes, name) ? this.attributes[name] : null; },
    append(...children) { this.children.push(...children); },
    get textContent() { return this.value + this.children.map(child => child.textContent).join(""); },
    set textContent(value) { this.value = String(value); },
  };
}

globalThis.document ??= {
  createElement: () => {
    const context = {
      font: "",
      measureText(text) {
        return { width: text.length * (Number.parseFloat(context.font) || 0) / 2 };
      },
    };
    return { getContext: () => context };
  },
  createElementNS: (_namespace, tag) => svgNode(tag),
};

test("an outlined shape can be selected inside, and only inside its actual contour", () => {
  const box = { start: [240, 200], end: [40, 100] };
  for (const type of ["rectangle", "diamond", "ellipse"]) {
    const element = { ...box, type };
    assert.equal(hitTest(element, [140, 150], 0), true);
    assert.equal(hitTest(element, [140, 98], 3), true);
    assert.equal(hitTest(element, [140, 90], 3), false);
    assert.equal(hitTest(element, [41, 101], 0), type === "rectangle");
  }
});

test("a fast eraser sweep catches crossing lines, curves, strokes, and dots between samples", () => {
  const start = [300, 100], end = [300, 500];
  const shapes = [
    { type: "line", start, end },
    { type: "arrow", start, end },
    { type: "diamond", start: [250, 100], end: [350, 500] },
    { type: "ellipse", start: [250, 100], end: [350, 500] },
    { type: "pencil", points: [[280, 120], [340, 420], [410, 490]] },
    { type: "pencil", points: [[320, 300]] },
  ];
  for (const element of shapes) {
    assert.equal(hitsSegment(element, [100, 300], [700, 300], 0), true, element.type);
    assert.equal(hitsSegment(element, [100, 40], [700, 60], 12), false, element.type);
  }
});

test("an arrowhead is part of its bounds and counts as a pointer hit", () => {
  const arrow = { type: "arrow", start: [50, 100], end: [350, 100] };
  assert.ok(elementBounds(arrow).top < 92);
  assert.equal(hitTest(arrow, [333, 108], 2), true);
  assert.equal(hitTest({ ...arrow, type: "line" }, [333, 108], 2), false);
});

test("selection and erasing use the curved or elbow route", () => {
  const curved = { type: "arrow", start: [100, 300], end: [500, 300], style: { route: "curved" } };
  assert.equal(hitTest(curved, [300, 372], 1), true);
  assert.equal(hitTest(curved, [300, 300], 1), false);

  const elbow = { type: "arrow", start: [120, 200], end: [480, 380], style: { route: "elbow" } };
  assert.equal(hitsSegment(elbow, [290, 295], [315, 295], 0), true);
  assert.equal(hitTest(elbow, [210, 245], 1), false);
});

test("each arrowhead changes hit testing at its own endpoint", () => {
  const arrow = {
    type: "arrow", start: [100, 100], end: [500, 100],
    style: { start_head: "bar", end_head: "none" },
  };
  assert.equal(hitTest(arrow, [100, 92], 0), true);
  assert.equal(hitTest(arrow, [482, 108], 1), false);
  assert.equal(elementBounds(arrow).top < 92, true);
});

test("a line uses its intermediate points, trims rounded joins, and fills only a closed path", () => {
  const line = { type: "line", start: [100, 100], vertices: [[300, 100]], end: [300, 300] };
  assert.equal(hitTest(line, [300, 100], 0), true);
  assert.equal(hitTest({ ...line, style: { edges: "rounded" } }, [300, 100], 0), false);
  assert.equal(hitTest(line, [300, 250], 0), true);
  const filled = { ...line, style: { fill: "#f0c879" } };
  assert.equal(hitTest(filled, [260, 180], 0), false);
  assert.equal(hitTest({ ...filled, closed: true }, [260, 180], 0), true);
  assert.deepEqual(moveElement(line, 50, 25).vertices, [[350, 125]]);
  assert.deepEqual(resizeElement(line, "vertex-0", [400, 120]).vertices, [[400, 120]]);
});

test("a pencil background extends picking to the filled area between its ends", () => {
  const pencil = { type: "pencil", points: [[100, 120], [300, 120], [300, 320]] };
  assert.equal(hitTest(pencil, [240, 180], 0), false);
  assert.equal(hitTest({ ...pencil, style: { fill: "#f0c879" } }, [240, 180], 0), true);
  assert.ok(simulatedPencilPressure([0, 0], [5, 0]) > simulatedPencilPressure([0, 0], [80, 0]));
});

test("translation preserves every point, including when dragging against the page border", () => {
  const pencil = { id: "a", type: "pencil", points: [[20, 30], [100, 70], [975, 120]] };
  assert.equal(moveElement(pencil, 0, 0), pencil);
  assert.deepEqual(moveElement(pencil, 100, -50).points, [[45, 0], [125, 40], [1000, 90]]);
  assert.deepEqual(pencil.points, [[20, 30], [100, 70], [975, 120]]);
});

test("images can be hit and resized without stretching or crossing the opposite corner", () => {
  const picture = { type: "image", start: [300, 275], end: [500, 375] };
  assert.equal(hitTest(picture, [420, 320], 0), true);
  assert.equal(hitTest(picture, [420, 440], 0), false);
  const larger = resizeElement(picture, "se", [700, 465]);
  assert.deepEqual(larger.start, picture.start);
  assert.ok(Math.abs((larger.end[0] - 300) / (larger.end[1] - 275) - 2) < 0.02);
  const behind = resizeElement(picture, "se", [150, 200]);
  assert.deepEqual(behind.start, picture.start);
  assert.deepEqual(behind.end, [302, 276]);
});

test("movement and image resizing respect negative viewport bounds", () => {
  const view = { left: -400, top: -250, right: 600, bottom: 750 };
  const picture = { type: "image", start: [-200, -160], end: [0, -60] };
  assert.deepEqual(moveElement(picture, -250, -125, view).start, [-400, -250]);
  assert.deepEqual(resizeElement(picture, "nw", [-390, -240], view), {
    ...picture, start: [-380, -250],
  });
});

test("every image corner preserves its opposite anchor and aspect ratio on a panned canvas", () => {
  const view = { left: -400, top: -300, right: 600, bottom: 200 };
  const image = { type: "image", start: [-100, -100], end: [100, 0] };
  // Each drag goes beyond both edges. The edge reached first must limit both axes.
  const cases = [
    ["nw", [-1000, -1000], [-400, -250], [100, 0]],
    ["ne", [1000, -1000], [-100, -300], [500, 0]],
    ["sw", [-1000, 1000], [-400, -100], [100, 150]],
    ["se", [1000, 1000], [-100, -100], [500, 200]],
  ];
  for (const [handle, pointer, start, end] of cases) {
    const resized = resizeElement(image, handle, pointer, view);
    assert.deepEqual([resized.start, resized.end], [start, end], handle);
  }
  assert.deepEqual([image.start, image.end], [[-100, -100], [100, 0]]);
});

test("resizing a pressure-sensitive stroke keeps samples paired with points and preserves the undo snapshot", () => {
  const stroke = {
    id: "stroke", type: "pencil", style: { pressure: "variable", width: 3 },
    points: [[120, 140], [130, 160], [160, 180]], pressures: [30, 200, 75],
  };
  const before = structuredClone(stroke);
  const resized = resizeElement(stroke, "se", [200, 260]);
  assert.deepEqual(resized, { ...before, points: [[120, 140], [140, 200], [200, 260]] });
  assert.deepEqual(stroke, before);
});

test("corner resizing preserves the opposite anchor and can cross it", () => {
  const shape = { type: "rectangle", start: [200, 100], end: [100, 200] };
  const resize = resizeElement(shape, "sw", [245, 80]);
  assert.deepEqual(resize.start, shape.start);
  assert.deepEqual(resize.end, [245, 80]);
  assert.deepEqual(shape.end, [100, 200]);
  const pencil = { type: "pencil", points: [[80, 50], [80, 100], [80, 150]] };
  assert.deepEqual(selectionHandles(pencil).map(h => h.name), ["nw", "se"]);
  assert.deepEqual(resizeElement(pencil, "se", [100, 200]).points, [[80, 50], [90, 125], [100, 200]]);
});

test("line endpoints resize independently and keep their direction after crossing", () => {
  const arrow = { type: "arrow", start: [500, 80], end: [600, 250] };
  assert.deepEqual(selectionHandles(arrow).map(h => h.name), ["start", "end", "midpoint"]);
  assert.deepEqual(resizeElement(arrow, "end", [28.2, -20]), { ...arrow, end: [28, 0] });
});

test("a two-point line offers round ends and a midpoint, not a frame", () => {
  const line = { type: "line", start: [100, 100], end: [300, 200] };
  const handles = selectionHandles(line);
  assert.deepEqual(handles.map(handle => handle.name), ["start", "end", "midpoint"]);
  assert.deepEqual(handles.at(-1).point, [200, 150]);
  assert.deepEqual(elementMidpoint(line), [200, 150]);
  // An elbow is made of right angles, so it has no bend handle.
  assert.equal(elementMidpoint({ type: "arrow", start: [0, 0], end: [100, 100], style: { route: "elbow" } }), null);
});

test("a curved route places the midpoint handle on its arc", () => {
  const arrow = { type: "arrow", start: [400, 760], end: [900, 760], style: { route: "curved" } };
  const [x, y] = elementMidpoint(arrow);
  assert.ok(closeTo(x, 650) && closeTo(y, 840), `${x}, ${y}`);
});

test("dragging the midpoint bends a line through the pointer", () => {
  const line = { type: "line", start: [100, 100], end: [300, 100] };
  const bent = resizeElement(line, "midpoint", [200, 60]);
  assert.deepEqual(bent.bend, [200, 60]);
  assert.equal(line.bend, undefined);
  assert.equal(hitTest(bent, [200, 60], 0), true);
  assert.equal(elementBounds(bent).top, 60);
  assert.equal(renderElement(bent).getAttribute("d"), "M100 100Q200 20 300 100");
  // More than two points brings the frame's corner handles back, and the bend
  // itself joins the round point handles.
  assert.deepEqual(selectionHandles(bent).map(handle => handle.name),
    ["start", "bend", "end", "nw", "ne", "se", "sw"]);
  // Moving and resizing the frame carry the bend with every other point.
  assert.deepEqual(moveElement(bent, 10, 25).bend, [210, 85]);
  assert.deepEqual(resizeElement(bent, "bend", [240, 90]).bend, [240, 90]);
  assert.deepEqual(elementBounds(resizeElement(bent, "se", [400, 160])),
    { left: 100, top: 60, right: 400, bottom: 160 });
});

test("a bent arrow stores the curved route and its heads follow the curve", () => {
  const arrow = { type: "arrow", start: [0, 100], end: [400, 100] };
  const bent = resizeElement(arrow, "midpoint", [200, 40]);
  assert.deepEqual(bent.bend, [200, 40]);
  assert.deepEqual(bent.style, { route: "curved" });
  assert.equal(hitTest(bent, [200, 40], 0), true);
  assert.equal(hitTest(bent, [200, 100], 0), false);
  const node = renderElement(bent);
  assert.equal(node.tagName, "g");
  assert.equal(node.children[0].getAttribute("d"), "M0 100Q200 -20 400 100");
  // The arrowhead is still drawn at the end of the curve.
  assert.ok(node.children[1].getAttribute("d").startsWith("M"));
  // A line with vertices cannot also carry a bend.
  const drawn = { type: "line", start: [100, 100], end: [300, 300], vertices: [[200, 100]] };
  assert.deepEqual(selectionHandles(drawn).map(handle => handle.name),
    ["start", "vertex-0", "end", "nw", "ne", "se", "sw"]);
  assert.equal(elementMidpoint(drawn), null);
});

function closeTo(actual, expected, tolerance = 0.001) {
  return Math.abs(actual - expected) <= tolerance;
}

test("rotation math keeps angles bounded and leaves an unrotated element alone", () => {
  const rectangle = { type: "rectangle", start: [100, 100], end: [200, 200] };
  assert.equal(elementAngle(rectangle), 0);
  assert.deepEqual(rotatePoint([200, 150], [150, 150], 0), [200, 150]);
  const quarter = rotatePoint([200, 150], [150, 150], Math.PI / 2);
  assert.ok(closeTo(quarter[0], 150) && closeTo(quarter[1], 200));
  assert.equal(normalizeAngle(0), 0);
  assert.equal(normalizeAngle(Math.PI), Math.PI);
  assert.equal(normalizeAngle(-Math.PI), Math.PI);
  assert.ok(closeTo(normalizeAngle(Math.PI * 3 / 2), -Math.PI / 2));
  assert.ok(closeTo(normalizeAngle(-Math.PI * 3 / 2), Math.PI / 2));

  const turned = elementWithAngle(rectangle, Math.PI / 2);
  assert.equal(turned.angle, Math.PI / 2);
  assert.equal(turned.start, rectangle.start);
  assert.equal(rectangle.angle, undefined);
  assert.equal(elementWithAngle(rectangle, Math.PI * 2).angle, undefined);
  assert.equal(elementWithAngle(rectangle, Math.PI * 4 + 0.25).angle, 0.25);
  const roundTrip = elementLocalPoint(turned, elementWorldPoint(turned, [130, 170]));
  assert.ok(closeTo(roundTrip[0], 130) && closeTo(roundTrip[1], 170));
});

test("hit testing and world bounds follow a rotated element", () => {
  const square = { type: "rectangle", start: [100, 100], end: [200, 200] };
  assert.equal(hitTest(square, [100, 100], 0), true);
  const turned = elementWithAngle(square, Math.PI / 4);
  // The old top-left corner swings out of the rotated square.
  assert.equal(hitTest(turned, [100, 100], 0), false);
  // A rotated corner now sits at the top centre.
  assert.equal(hitTest(turned, [150, 79.5], 1), true);
  assert.equal(hitTest(turned, [150, 70], 1), false);
  assert.equal(hitsSegment(turned, [40, 150], [260, 150], 0), true);
  assert.equal(hitsSegment(turned, [40, 40], [260, 40], 0), false);
  const world = elementWorldBounds(turned);
  assert.ok(world.top < 80 && world.left < 80 && world.bottom > 220 && world.right > 220);
  assert.deepEqual(elementWorldBounds(square), elementBounds(square));
});

test("rotated resizing holds the opposite corner in place on the page", () => {
  const view = { left: -1000, top: -1000, right: 1000, bottom: 1000 };
  const picture = elementWithAngle({ type: "image", start: [100, 100], end: [200, 200] }, 0.6);
  const anchor = elementWorldPoint(picture, [100, 100]);
  const larger = resizeRotatedElement(picture, "se", [340, 300], view);
  const nextAnchor = elementWorldPoint(larger, [elementBounds(larger).left, elementBounds(larger).top]);
  assert.ok(Math.hypot(nextAnchor[0] - anchor[0], nextAnchor[1] - anchor[1]) <= 2);
  assert.ok(elementBounds(larger).right - elementBounds(larger).left > 100);
  assert.equal(elementBounds(picture).right - elementBounds(picture).left, 100);

  const crossed = resizeRotatedElement(picture, "se", [20, 20], view);
  const crossedAnchor = elementWorldPoint(crossed, crossed.start);
  assert.ok(Math.hypot(crossedAnchor[0] - anchor[0], crossedAnchor[1] - anchor[1]) <= 2);
  assert.ok(elementBounds(crossed).right - elementBounds(crossed).left < 100);

  const upright = { type: "rectangle", start: [100, 100], end: [200, 200] };
  assert.deepEqual(resizeRotatedElement(upright, "se", [240, 260], view), resizeElement(upright, "se", [240, 260], view));
});

test("a text label offers four corner handles and resizes by its font scale", () => {
  // Five characters at the small preset measure 60 by 30.
  const text = { type: "text", at: [100, 100], text: "Hello" };
  assert.deepEqual(selectionHandles(text).map(handle => handle.name), ["nw", "ne", "se", "sw"]);
  assert.deepEqual(elementBounds(text), { left: 100, top: 100, right: 160, bottom: 130 });
  assert.equal(drawingTextLayout(text).fontSize, 24);

  const larger = resizeElement(text, "se", [220, 160]);
  assert.equal(larger.scale, 2);
  assert.deepEqual(larger.at, [100, 100]);
  assert.deepEqual(elementBounds(larger), { left: 100, top: 100, right: 220, bottom: 160 });
  assert.equal(drawingTextLayout(larger).fontSize, 48);

  const smaller = resizeElement(text, "nw", [130, 115]);
  assert.equal(smaller.scale, 0.5);
  assert.deepEqual(smaller.at, [130, 115]);
  assert.deepEqual(elementBounds(smaller), { left: 130, top: 115, right: 160, bottom: 130 });

  // Growing the preset first multiplies the label's base size.
  const largePreset = resizeElement({ ...text, style: { font_size: "xl" } }, "se", [400, 250]);
  assert.equal(largePreset.scale, 2);
  assert.equal(drawingTextLayout(largePreset).fontSize, 120);
});

test("a text background and border follow the label's own layout box", () => {
  const label = {
    id: "label", type: "text", at: [100, 100], text: "Hello",
    style: { fill: "#f0c879", border: "#307bd2", opacity: 60 },
  };
  const node = renderElement(label);
  assert.equal(node.tagName, "g");
  assert.equal(node.dataset.elementId, "label");
  const [background, writing] = node.children;
  assert.equal(background.tagName, "rect");
  assert.deepEqual(
    ["x", "y", "width", "height"].map(name => Number(background.getAttribute(name))),
    [100, 100, 60, 30],
  );
  assert.equal(background.getAttribute("fill"), "#f0c879");
  assert.equal(background.getAttribute("stroke"), "#307bd2");
  assert.equal(background.getAttribute("vector-effect"), "non-scaling-stroke");
  // Opacity fades the fill, the border, and the writing as one label.
  assert.equal(node.getAttribute("opacity"), "0.6");
  assert.equal(writing.tagName, "text");
  assert.equal(writing.textContent, "Hello");
  assert.equal(writing.getAttribute("opacity"), null);

  // A background alone must not inherit the ink group's stroke: its box has
  // an explicit "none" instead of a border.
  const filled = renderElement({ ...label, style: { fill: "#f0c879" } });
  assert.equal(filled.children[0].getAttribute("stroke"), "none");
  assert.equal(filled.children[0].getAttribute("fill"), "#f0c879");

  // A border on its own still paints an outlined box behind the writing.
  const outlined = renderElement({ ...label, style: { border: "#d94b58" } });
  const [outline] = outlined.children;
  assert.equal(outline.getAttribute("fill"), "none");
  assert.equal(outline.getAttribute("stroke"), "#d94b58");
  assert.equal(outlined.getAttribute("opacity"), "1");

  const plain = renderElement({ ...label, style: undefined });
  assert.equal(plain.tagName, "text");
  assert.equal(plain.getAttribute("opacity"), "1");
});

test("text resizing keeps the opposite corner fixed and stays inside the drag limits", () => {
  const text = { type: "text", at: [100, 100], text: "Hello" };
  for (const [handle, target, fixed] of [
    ["se", [220, 160], [100, 100]],
    ["ne", [220, 40], [100, 130]],
    ["sw", [-20, 160], [160, 100]],
    ["nw", [-20, 40], [160, 130]],
  ]) {
    const resized = resizeElement(text, handle, target);
    const box = elementBounds(resized);
    const corner = {
      nw: [box.left, box.top], ne: [box.right, box.top],
      se: [box.right, box.bottom], sw: [box.left, box.bottom],
    }[handle === "se" ? "nw" : handle === "nw" ? "se" : handle === "ne" ? "sw" : "ne"];
    assert.ok(Math.hypot(corner[0] - fixed[0], corner[1] - fixed[1]) <= 1, handle);
  }

  // A label cannot be dragged smaller or larger than the stored scale range.
  const tiny = resizeElement(text, "se", [0, 0]);
  assert.equal(tiny.scale, 0.25);
  const huge = resizeElement(text, "se", [1000, 1000]);
  assert.ok(huge.scale <= 16 && huge.scale > 2);
});

test("Alt resizing keeps the label's centre and works on a turned label", () => {
  const text = { type: "text", at: [100, 100], text: "Hello" };
  const center = [(100 + 160) / 2, (100 + 130) / 2];
  const larger = resizeCentered(text, "se", [220, 160]);
  assert.equal(larger.scale, 3);
  const box = elementBounds(larger);
  assert.deepEqual([(box.left + box.right) / 2, (box.top + box.bottom) / 2], center);
  assert.deepEqual([box.left, box.top], [40, 70]);

  const turned = elementWithAngle(text, 0.6);
  const centered = resizeCentered(turned, "se", elementWorldPoint(turned, [220, 160]));
  assert.equal(centered.scale, 3);
  assert.deepEqual(elementCenter(centered), elementCenter(turned));
  assert.equal(elementAngle(centered), 0.6);
});

test("Alt resizing scales every corner-resizable object around its centre", () => {
  // A shape's dragged corner follows the pointer and the opposite corner mirrors.
  const rectangle = { type: "rectangle", start: [200, 100], end: [100, 200] };
  const grown = resizeCentered(rectangle, "se", [250, 180]);
  assert.deepEqual([grown.start, grown.end], [[250, 120], [50, 180]]);
  assert.deepEqual(elementCenter(grown), elementCenter(rectangle));

  // The round point handles keep their ordinary drag, so Alt does nothing there.
  assert.equal(isCornerHandle("se"), true);
  assert.equal(isCornerHandle("end"), false);
  const arrow = { type: "arrow", start: [500, 80], end: [600, 250] };
  assert.deepEqual(resizeCentered(arrow, "end", [28.2, -20]), resizeElement(arrow, "end", [28.2, -20]));

  // A path with frame corners scales every point from the centre.
  const path = { type: "line", start: [100, 100], vertices: [[200, 100]], end: [300, 300] };
  const scaled = resizeCentered(path, "se", [400, 250]);
  assert.deepEqual(scaled.start, [0, 150]);
  assert.deepEqual(scaled.vertices, [[200, 150]]);
  assert.deepEqual(scaled.end, [400, 250]);
  assert.deepEqual(elementCenter(scaled), elementCenter(path));

  // An exactly vertical stroke uses its one factor on both axes.
  const stroke = { type: "pencil", points: [[80, 50], [80, 100], [80, 150]] };
  const stretched = resizeCentered(stroke, "se", [120, 250]);
  assert.deepEqual(stretched.points, [[80, -50], [80, 100], [80, 250]]);
  assert.deepEqual(elementCenter(stretched), elementCenter(stroke));

  // An image keeps its aspect ratio while both sides move away from the centre.
  const picture = { type: "image", start: [300, 275], end: [500, 375] };
  const pictureCenter = elementCenter(picture);
  const bigger = resizeCentered(picture, "se", [700, 465]);
  const [width, height] = bigger.end.map((value, index) => value - bigger.start[index]);
  assert.ok(width > 200 && Math.abs(width / height - 2) < 0.02);
  assert.deepEqual(elementCenter(bigger), pictureCenter);

  // A turned element keeps its rotation centre and angle on the page.
  const turned = elementWithAngle(picture, 0.6);
  const turnedBigger = resizeCentered(turned, "se", elementWorldPoint(turned, [700, 465]));
  assert.equal(elementAngle(turnedBigger), 0.6);
  assert.deepEqual(elementCenter(turnedBigger), elementCenter(turned));
  const [turnedWidth, turnedHeight] = turnedBigger.end.map((value, index) => value - turnedBigger.start[index]);
  assert.ok(Math.abs(turnedWidth / turnedHeight - 2) < 0.02);

  // Growing from the centre never pushes a coordinate past the drawable range.
  const tiny = { type: "pencil", points: [[60000, 60000], [60001, 60000]] };
  const huge = resizeCentered(tiny, "se", [-DRAWING_COORDINATE_LIMIT, -DRAWING_COORDINATE_LIMIT]);
  for (const [x, y] of huge.points) {
    assert.ok(Math.abs(x) <= DRAWING_COORDINATE_LIMIT && Math.abs(y) <= DRAWING_COORDINATE_LIMIT, `${x}, ${y}`);
  }
});

test("a mirror flip paints, picks, and converts points in the element's own frame", () => {
  const label = { type: "text", at: [100, 100], text: "Hello" };
  assert.equal(elementTransform(label), "");
  const mirrored = flipElement(label, "horizontal");
  assert.deepEqual(mirrored, { ...label, flip_x: true });
  // A second flip removes the flag instead of stacking mirrors.
  assert.deepEqual(flipElement(mirrored, "horizontal"), label);
  assert.deepEqual(flipElement(mirrored, "vertical"), { ...label, flip_x: true, flip_y: true });
  assert.equal(elementTransform(mirrored), "translate(260 0) scale(-1 1)");
  assert.equal(
    elementTransform(Object.assign(elementWithAngle(label, 1), { flip_y: true })),
    `rotate(${1 * 180 / Math.PI} 130 115) translate(0 230) scale(1 -1)`,
  );
  // The label's own left edge is the page's right edge once it is mirrored.
  assert.deepEqual(elementWorldPoint(mirrored, [100, 100]), [160, 100]);
  assert.deepEqual(elementLocalPoint(mirrored, [160, 100]), [100, 100]);
  assert.deepEqual(elementWorldBounds(mirrored), elementBounds(label));

  // A triangle's filled area moves to the other side of its bounds centre.
  const triangle = {
    type: "line", start: [100, 100], vertices: [[200, 100]], end: [100, 200], closed: true,
    style: { fill: "#f0c879" },
  };
  const flipped = flipElement(triangle, "horizontal");
  assert.equal(hitTest(triangle, [120, 120], 0), true);
  assert.equal(hitTest(flipped, [115, 185], 0), false);
  assert.equal(hitTest(flipped, [185, 115], 0), true);
  assert.deepEqual(elementBounds(flipped), elementBounds(triangle));

  // A drag moves the painted object, not its stored frame, in both directions.
  const moved = moveElement(flipped, 40, 10);
  assert.deepEqual(moved.start, [140, 110]);
  assert.equal(hitTest(moved, [225, 125], 0), true);

  const rendered = renderElement({ ...flipped, id: "mirror" });
  assert.equal(rendered.dataset.locked, undefined);
  assert.match(rendered.getAttribute("transform"), /scale\(-1 1\)$/);
  const locked = renderElement({ ...label, id: "locked", locked: true });
  assert.equal(locked.dataset.locked, "true");
});

test("a flipped element resizes and rotates around its own frame", () => {
  const view = { left: -1000, top: -1000, right: 1000, bottom: 1000 };
  const picture = flipElement(elementWithAngle({ type: "image", start: [100, 100], end: [200, 200] }, 0.6), "horizontal");
  const anchor = elementWorldPoint(picture, [100, 100]);
  const larger = resizeRotatedElement(picture, "se", elementWorldPoint(picture, [260, 260]), view);
  const anchorAfter = elementWorldPoint(larger, [elementBounds(larger).left, elementBounds(larger).top]);
  assert.ok(Math.hypot(anchorAfter[0] - anchor[0], anchorAfter[1] - anchor[1]) <= 2);
  assert.ok(elementBounds(larger).right - elementBounds(larger).left > 100);

  // Alt-resizing a mirrored label from a world point keeps its centre and
  // returns the same font scale it would get without the mirror.
  const text = flipElement({ type: "text", at: [100, 100], text: "Hello" }, "vertical");
  const centered = resizeCentered(text, "se", elementWorldPoint(text, [220, 160]));
  assert.equal(centered.scale, 3);
  assert.deepEqual(elementCenter(centered), elementCenter(text));

  // A flipped shape's corner handle drags the corner under the pointer because
  // draw-tools hands resizeElement the target in the element's frame.
  const shape = flipElement({ type: "rectangle", start: [100, 100], end: [200, 200] }, "horizontal");
  const worldCorner = elementWorldPoint(shape, [200, 200]);
  const resized = resizeElement(shape, "se", elementLocalPoint(shape, [worldCorner[0] + 50, worldCorner[1] + 40]));
  assert.deepEqual(resized.start, [100, 100]);
  assert.deepEqual(resized.end, [150, 240]);
});

