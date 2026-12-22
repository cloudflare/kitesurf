// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Chart libraries measure what they draw: they add a label, read its size and place it by that,
// all in one task.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const LABELS = ["0", "25%", "a longer label", "100"];

const AXIS = `<!doctype html><style>body { margin: 0 }</style>
<div style="height: 300px"></div>
<svg width="600" height="100" viewBox="0 0 300 50" font-family="monospace" font-size="10">
  <g id="axis" transform="translate(5,30)"></g>
</svg><div style="height: 2000px"></div>
<script>
  const numbers = ({ x, y, width, height }) => [x, y, width, height];
  window.__drawAxis = () => {
    scrollTo(0, 100);
    const axis = document.getElementById("axis");
    const svg = axis.ownerSVGElement;
    let edge = 0;
    const measured = ${JSON.stringify(LABELS)}.map((text) => {
      const label = document.createElementNS(svg.namespaceURI, "text");
      label.textContent = text;
      axis.appendChild(label);
      const { width } = label.getBBox();
      const length = label.getComputedTextLength();
      const half = label.getSubStringLength(0, Math.floor(text.length / 2));
      label.setAttribute("x", edge);
      edge += width + 10;
      return { width, length, half };
    });
    const matrix = axis.getScreenCTM();
    const corner = svg.createSVGPoint();
    const labels = Array.from(axis.children, (label, i) => {
      Object.assign(corner, { x: label.getBBox().x, y: label.getBBox().y });
      const { x, y } = corner.matrixTransform(matrix);
      return { ...measured[i], x, y, shown: numbers(label.getBoundingClientRect()) };
    });
    return {
      labels,
      edge,
      bounds: numbers(axis.getBBox()),
      isRect: axis.getBBox() instanceof SVGRect,
      matrix: [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f],
    };
  };
</script>`;

interface Label {
  width: number;
  length: number;
  half: number;
  x: number;
  y: number;
  shown: [number, number, number, number];
}

interface Axis {
  labels: Label[];
  edge: number;
  bounds: number[];
  isRect: boolean;
  matrix: number[];
}

test("an axis places the labels that it adds by their size", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, AXIS);
  const axis = (await page.evaluate("window.__drawAxis()")) as Axis;
  expect(axis.matrix).toEqual([2, 0, 0, 2, 10, 260]);
  expect(axis.isRect).toBe(true);
  expect(axis.bounds[0]).toBeCloseTo(0, 3);
  expect(axis.bounds[2]).toBeCloseTo(axis.edge - 10, 1);
  const letter = axis.labels[0]?.width ?? 0;
  expect(letter).toBeGreaterThan(4);
  let left = 10;
  for (const [i, { length: count }] of LABELS.entries()) {
    const label = axis.labels[i];
    if (!label) throw new Error("the axis has too few labels");
    const { width, length, half, x, y, shown } = label;
    expect(width).toBeCloseTo(letter * count, 1);
    expect(length).toBeCloseTo(width, 1);
    expect(half).toBeCloseTo(letter * Math.floor(count / 2), 1);
    expect(x).toBeCloseTo(left, 1);
    expect(shown[0]).toBeCloseTo(left, 0);
    expect(Math.abs(shown[1] - y)).toBeLessThan(1.5);
    expect(shown[2]).toBeCloseTo(width * 2, 0);
    left += (width + 10) * 2;
  }
}, 60_000);

const NODE = `<!doctype html><style>body { margin: 0 }</style>
<svg width="200" height="100"><g id="node" transform="translate(10,20) scale(2)">
  <rect width="20" height="10"/></g>
  <path id="edge" d="M0 0H100" fill="none" stroke="black"/></svg>
<script>
  window.__move = () => {
    const [node, edge] = [document.getElementById("node"), document.getElementById("edge")];
    const middle = edge.getPointAtLength(edge.getTotalLength() / 2);
    const own = node.transform.baseVal.consolidate();
    const { matrix } = own;
    matrix.e = middle.x;
    own.setMatrix(matrix);
    const { x, y, width, height } = node.getBoundingClientRect();
    return {
      attribute: node.getAttribute("transform"),
      rect: [x, y, width, height],
      box: node.getBBox().width,
      isPath: edge instanceof SVGPathElement && edge instanceof SVGGeometryElement,
      isRect: edge instanceof SVGRectElement,
    };
  };
</script>`;

test("a script moves an element through its transform list", async ({ page }) => {
  await setContent(page, NODE);
  expect(await page.evaluate("window.__move()")).toEqual({
    attribute: "matrix(2 0 0 2 50 20)",
    rect: [50, 20, 40, 20],
    box: 20,
    isPath: true,
    isRect: false,
  });
}, 60_000);
