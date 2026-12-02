// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Legacy geometry window aliases point at the modern constructors.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("SVGMatrix, WebKitCSSMatrix, SVGPoint, and SVGRect alias the geometry classes", async ({
  page,
}) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => ({
    matrix: SVGMatrix === DOMMatrix,
    webkitMatrix: WebKitCSSMatrix === DOMMatrix,
    point: SVGPoint === DOMPoint,
    rect: SVGRect === DOMRect,
    matrixInstance: new SVGMatrix() instanceof DOMMatrix,
    pointInstance: new SVGPoint(1, 2) instanceof DOMPoint,
    rectInstance: new SVGRect(1, 2, 3, 4) instanceof DOMRect,
    windowAliases: [
      new window.SVGMatrix() instanceof DOMMatrix,
      new window.WebKitCSSMatrix() instanceof DOMMatrix,
      new window.SVGPoint(1, 2) instanceof DOMPoint,
      new window.SVGRect(1, 2, 3, 4) instanceof DOMRect,
    ],
    windowNames: [
      window.SVGMatrix.name,
      window.WebKitCSSMatrix.name,
      window.SVGPoint.name,
      window.SVGRect.name,
    ],
  }));

  expect(result).toEqual({
    matrix: true,
    webkitMatrix: true,
    point: true,
    rect: true,
    matrixInstance: true,
    pointInstance: true,
    rectInstance: true,
    windowAliases: [true, true, true, true],
    windowNames: ["DOMMatrix", "DOMMatrix", "DOMPoint", "DOMRect"],
  });
}, 60_000);
