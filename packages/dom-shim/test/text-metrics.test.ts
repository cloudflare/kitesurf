// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { makeCanvas2DContext } from "../src/canvas2d.js";
import { canvas2dCache } from "../src/registries.js";

const batches = vi.hoisted(() => [] as string[]);
const measured = vi.hoisted(() => ({ json: "" }));
vi.mock("../src/internals.js", () => ({
  ksInternals: {},
  nativeDateNow: () => Date.now(),
  nativeDate: Date,
}));
vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: {
    nodeInfo: () => ({ localName: "canvas", attributes: [] }),
    parentId: () => -1,
    canvasApplyOps: (_id: number, json: string) => (batches.push(json), 1),
    canvasMeasureText: () => measured.json,
  },
}));

const metrics = {
  width: 100,
  actualBoundingBoxLeft: -2,
  actualBoundingBoxRight: 98,
  actualBoundingBoxAscent: 30,
  actualBoundingBoxDescent: 5,
  fontBoundingBoxAscent: 30,
  fontBoundingBoxDescent: 10,
  emHeightAscent: 30,
  emHeightDescent: 10,
  hangingBaseline: 20,
  ideographicBaseline: 5,
  alphabeticBaseline: 0,
  inkDelta: 0,
  clusters: [
    {
      start: 0,
      end: 1,
      x: 0,
      width: 50,
      inkLeft: 2,
      inkRight: 48,
      inkAscent: 30,
      inkDescent: 5,
      ink: true,
      rtl: false,
    },
    {
      start: 1,
      end: 2,
      x: 50,
      width: 50,
      inkLeft: 52,
      inkRight: 98,
      inkAscent: 30,
      inkDescent: 5,
      ink: true,
      rtl: false,
    },
  ],
};

function expectIndexSizeError(fn: () => unknown): void {
  try {
    fn();
  } catch (error) {
    expect((error as Error).name).toBe("IndexSizeError");
    return;
  }
  throw new Error("expected an IndexSizeError");
}

function makeContext() {
  const canvas = { _id: 1, width: 200, height: 100, isConnected: true };
  canvas2dCache.set(1, { deref: () => canvas });
  const ctx = makeCanvas2DContext(canvas);
  ctx.font = "50px sans-serif";
  ctx.textAlign = "left";
  ctx.textBaseline = "top";
  return {
    ctx,
    measure: (text: string) => ctx.measureText(text),
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  batches.length = 0;
  measured.json = JSON.stringify(metrics);
  canvas2dCache.clear();
});

afterEach(() => {
  vi.useRealTimers();
  vi.clearAllTimers();
  canvas2dCache.clear();
});

it("keeps the existing metrics and exposes the cluster surface", () => {
  const { measure } = makeContext();
  const tm = measure("AB");
  // Negative control: the pre-existing fields are forwarded unchanged.
  expect(tm.width).toBe(100);
  expect(tm.actualBoundingBoxLeft).toBe(-2);
  expect(tm.actualBoundingBoxRight).toBe(98);
  expect(tm.actualBoundingBoxAscent).toBe(30);
  expect(tm.actualBoundingBoxDescent).toBe(5);
  expect(tm.fontBoundingBoxAscent).toBe(30);
  expect(tm.fontBoundingBoxDescent).toBe(10);
  expect(tm.emHeightAscent).toBe(30);
  expect(tm.emHeightDescent).toBe(10);
  expect(tm.hangingBaseline).toBe(20);
  expect(tm.ideographicBaseline).toBe(5);
  expect(tm.alphabeticBaseline).toBe(0);

  const clusters = tm.getTextClusters();
  expect(clusters.map((cluster) => [cluster.start, cluster.end])).toEqual([
    [0, 1],
    [1, 2],
  ]);
  expect(clusters[0].x).toBe(0);
  expect(clusters[0].y).toBe(0);
  expect(clusters[0].align).toBe("left");
  expect(clusters[0].baseline).toBe("top");
  expect(tm.getTextClusters({ align: "center" })[0].x).toBe(25);
  expect(tm.getTextClusters({ align: "right" })[0].x).toBe(50);
  expect(tm.getTextClusters({ baseline: "middle" })[0].y).toBe(20);
  expect(tm.getTextClusters({ baseline: "bottom" })[0].y).toBe(40);
  expect(tm.getTextClusters({ baseline: "alphabetic" })[0].y).toBe(30);
  expect(tm.getTextClusters(1, 2).map((cluster) => cluster.start)).toEqual([1]);
});

it("maps an offset to the nearest cluster boundary", () => {
  const { measure } = makeContext();
  const tm = measure("AB");
  expect(tm.getIndexFromOffset(-10)).toBe(0);
  expect(tm.getIndexFromOffset(0)).toBe(0);
  expect(tm.getIndexFromOffset(25)).toBe(0);
  expect(tm.getIndexFromOffset(25.1)).toBe(1);
  expect(tm.getIndexFromOffset(50)).toBe(1);
  expect(tm.getIndexFromOffset(75.1)).toBe(2);
  expect(tm.getIndexFromOffset(100)).toBe(2);
  expect(tm.getIndexFromOffset(500)).toBe(2);
});

it("accounts for textAlign and direction when mapping an offset", () => {
  const { ctx, measure } = makeContext();
  ctx.textAlign = "center";
  let tm = measure("AB");
  expect(tm.getIndexFromOffset(0)).toBe(1);
  expect(tm.getIndexFromOffset(-100)).toBe(0);
  expect(tm.getIndexFromOffset(100)).toBe(2);

  ctx.textAlign = "right";
  tm = measure("AB");
  expect(tm.getIndexFromOffset(0)).toBe(2);
  expect(tm.getIndexFromOffset(-50)).toBe(1);

  ctx.textAlign = "left";
  ctx.direction = "rtl";
  tm = measure("AB");
  // The visual left edge is the end of the string for RTL.
  expect(tm.getIndexFromOffset(0)).toBe(2);
  expect(tm.getIndexFromOffset(50)).toBe(1);
  expect(tm.getIndexFromOffset(100)).toBe(0);
});

it("returns selection rectangles in the text origin's coordinates", () => {
  const { measure } = makeContext();
  const tm = measure("AB");
  const whole = tm.getSelectionRects(0, 2);
  expect(whole.length).toBe(1);
  expect(whole[0].x).toBe(0);
  expect(whole[0].width).toBe(100);
  expect(whole[0].top).toBe(-30);
  expect(whole[0].bottom).toBe(10);
  expect(whole[0].height).toBe(40);

  const first = tm.getSelectionRects(0, 1);
  expect(first.length).toBe(1);
  expect(first[0].x).toBe(0);
  expect(first[0].width).toBe(50);

  const reversed = tm.getSelectionRects(1, 0);
  expect(reversed.length).toBe(1);
  expect(reversed[0].width).toBe(0);
});

it("builds the bounding box for a subrange from the cluster ink", () => {
  const { measure } = makeContext();
  const tm = measure("AB");
  const full = tm.getActualBoundingBox(0, 2);
  expect(full.x).toBe(-tm.actualBoundingBoxLeft);
  expect(full.y).toBe(-tm.actualBoundingBoxAscent);
  expect(full.width).toBe(tm.actualBoundingBoxLeft + tm.actualBoundingBoxRight);
  expect(full.height).toBe(tm.actualBoundingBoxAscent + tm.actualBoundingBoxDescent);

  const first = tm.getActualBoundingBox(0, 1);
  expect(first.x).toBe(2);
  expect(first.y).toBe(-30);
  expect(first.width).toBe(46);
  expect(first.height).toBe(35);

  const second = tm.getActualBoundingBox(1, 2);
  expect(second.x).toBe(52);
  expect(second.width).toBe(46);
});

it("rejects invalid ranges like the IDL bindings do", () => {
  const { measure } = makeContext();
  const tm = measure("AB");
  expect(() => tm.getActualBoundingBox(-1, 0)).toThrow(TypeError);
  expect(() => tm.getTextClusters(-1, 0)).toThrow(TypeError);
  expect(() => tm.getSelectionRects(-1, 0)).toThrow(TypeError);
  expectIndexSizeError(() => tm.getActualBoundingBox(2, 0));
  expectIndexSizeError(() => tm.getActualBoundingBox(0, 3));
  expectIndexSizeError(() => tm.getTextClusters(2, 0));
  expectIndexSizeError(() => tm.getTextClusters(0, 3));
  expectIndexSizeError(() => tm.getSelectionRects(3, 0));
  expectIndexSizeError(() => tm.getSelectionRects(0, 3));
});

it("draws a cluster through the stored align and baseline", () => {
  const { ctx, measure } = makeContext();
  const tm = measure("AB");
  const cluster = tm.getTextClusters()[0];

  ctx.fillTextCluster(cluster, 50, 50, { align: "right", baseline: "bottom" });
  ctx.__ksFlushForRead();
  const fill = JSON.parse(batches[batches.length - 1]).find(
    (op: { o: string }) => op.o === "fillText",
  );
  expect(fill.s).toBe("A");
  expect(fill.a[0]).toBeCloseTo(0);
  expect(fill.a[1]).toBeCloseTo(10);

  batches.length = 0;
  ctx.strokeTextCluster(cluster, 0, 100, { x: 10, y: 10 });
  ctx.__ksFlushForRead();
  const stroke = JSON.parse(batches[batches.length - 1]).find(
    (op: { o: string }) => op.o === "strokeText",
  );
  expect(stroke.s).toBe("A");
  expect(stroke.a[0]).toBeCloseTo(10);
  expect(stroke.a[1]).toBeCloseTo(110);
});

it("rejects a value that did not come from getTextClusters", () => {
  const { ctx } = makeContext();
  expect(() => ctx.fillTextCluster({ x: 0, y: 0 }, 0, 0)).toThrow(TypeError);
  expect(() => ctx.strokeTextCluster({ x: 0, y: 0 }, 0, 0)).toThrow(TypeError);
});
