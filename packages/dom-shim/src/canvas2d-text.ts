// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas 2D spaced text drawing and CSS length/grapheme helpers.

import { asciiLowercase } from "./util/strings.js";
import { unrestrictedDouble } from "./canvas2d-shared.js";

const MAX_SPACED_CLUSTERS = 512;
// Right-to-left and joining scripts must stay one draw for shaping and order.
const RTL_OR_JOINING = /[\u0590-\u08FF\u200C-\u200F\uFB1D-\uFDFF\uFE70-\uFEFF\u{10800}-\u{10FFF}]/u;

const FIXED_LENGTH_PX = new Map<string, number>([
  ["px", 1],
  ["pt", 96 / 72],
  ["pc", 16],
  ["in", 96],
  ["cm", 96 / 2.54],
  ["mm", 96 / 25.4],
  ["q", 96 / 101.6],
]);

export function spacingUnitToPx(
  unit: string,
  value: number,
  fontSizePx: number,
  rootFontSizePx: number,
): number {
  const fixed = FIXED_LENGTH_PX.get(unit);
  if (fixed !== undefined) return value * fixed;
  switch (unit) {
    case "em":
      return value * fontSizePx;
    case "rem":
      return value * rootFontSizePx;
    case "ex":
    case "ch":
      return value * fontSizePx * 0.5;
    case "ic":
      return value * fontSizePx;
    default:
      // Viewport, container, and line-height units need layout context the shim
      // does not have here, so they contribute no spacing.
      return 0;
  }
}

export function resolveSpacingPx(
  cssLength: string,
  fontSizePx: number,
  rootFontSizePx = 16,
): number {
  const s = asciiLowercase(String(cssLength).trim());
  const match = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)([a-z%]+)$/.exec(s);
  if (!match) return 0;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value === 0) return 0;
  const px = spacingUnitToPx(match[2] ?? "", value, fontSizePx, rootFontSizePx);
  return Number.isFinite(px) ? px : 0;
}

let cachedSegmenter: Intl.Segmenter | null | undefined;

export function segmentGraphemeClusters(text: string): string[] {
  if (cachedSegmenter === undefined) {
    cachedSegmenter = null;
    if (typeof Intl.Segmenter === "function") {
      try {
        cachedSegmenter = new Intl.Segmenter("en", { granularity: "grapheme" });
      } catch {
        cachedSegmenter = null;
      }
    }
  }
  if (cachedSegmenter === null) return Array.from(text);
  const clusters: string[] = [];
  for (const part of cachedSegmenter.segment(text)) clusters.push(part.segment);
  return clusters;
}

export interface TextDrawContext {
  save(): void;
  restore(): void;
  translate(x: number, y: number): void;
  scale(x: number, y: number): void;
  measureText(text: string): object;
}

export interface TextDrawState {
  letterSpacing: string;
  wordSpacing: string;
  textAlign: string;
  direction: string;
}

export type TextOp = "fillText" | "strokeText";

export interface TextDrawTarget {
  readonly state: TextDrawState;
  readonly context: TextDrawContext;
  fontSizePx(): number;
  enqueue(op: TextOp, text: string, x: number, y: number, maxWidth?: number): void;
}

function textAlignOffset(align: string, rtl: boolean, totalWidth: number): number {
  if (align === "center") return -totalWidth / 2;
  if (align === "right" || (align === "start" && rtl) || (align === "end" && !rtl)) {
    return -totalWidth;
  }
  return 0;
}

function clusterAdvances(
  target: TextDrawTarget,
  clusters: readonly string[],
  lsPx: number,
  wsPx: number,
): number[] {
  const { context, state } = target;
  const widths = new Map<string, number>();
  const advances: number[] = [];
  const savedLetterSpacing = state.letterSpacing;
  const savedWordSpacing = state.wordSpacing;
  // Measure each cluster without the spacing so its advance is added once.
  state.letterSpacing = "0px";
  state.wordSpacing = "0px";
  try {
    for (const cluster of clusters) {
      let width = widths.get(cluster);
      if (width === undefined) {
        try {
          const metrics = context.measureText(cluster);
          const measured = Number(Reflect.get(metrics, "width"));
          width = Number.isFinite(measured) ? measured : 0;
        } catch {
          width = 0;
        }
        widths.set(cluster, width);
      }
      advances.push(width + lsPx + (cluster === " " ? wsPx : 0));
    }
  } finally {
    state.letterSpacing = savedLetterSpacing;
    state.wordSpacing = savedWordSpacing;
  }
  return advances;
}

export function drawCanvasText(
  target: TextDrawTarget,
  op: TextOp,
  text: unknown,
  x: unknown,
  y: unknown,
  maxWidth: unknown,
  argc: number,
): void {
  if (argc < 3) {
    throw new TypeError(
      `Failed to execute '${op}' on 'CanvasRenderingContext2D': 3 arguments required, but only ${argc} present.`,
    );
  }
  const px = unrestrictedDouble(x);
  const py = unrestrictedDouble(y);
  if (!Number.isFinite(px) || !Number.isFinite(py)) return;
  let limit: number | null = null;
  if (maxWidth !== undefined) {
    const width = unrestrictedDouble(maxWidth);
    if (!Number.isFinite(width) || width <= 0) return;
    limit = width;
  }
  const { state, context } = target;
  // Fast path: default "0px" spacing skips font lookup, spacing parsing, and grapheme splitting.
  if (Number.parseFloat(state.letterSpacing) === 0 && Number.parseFloat(state.wordSpacing) === 0) {
    target.enqueue(op, String(text), px, py, limit ?? undefined);
    return;
  }
  const fontSize = target.fontSizePx();
  const lsPx = resolveSpacingPx(state.letterSpacing, fontSize);
  const wsPx = resolveSpacingPx(state.wordSpacing, fontSize);
  // Zero spacing takes the direct path with no measure, save, or cluster work.
  if (lsPx === 0 && wsPx === 0) {
    target.enqueue(op, String(text), px, py, limit ?? undefined);
    return;
  }
  const content = String(text);
  if (content.length === 0) return;
  if (state.direction === "rtl" || RTL_OR_JOINING.test(content)) {
    target.enqueue(op, content, px, py, limit ?? undefined);
    return;
  }
  const clusters = segmentGraphemeClusters(content);
  if (clusters.length > MAX_SPACED_CLUSTERS) {
    target.enqueue(op, content, px, py, limit ?? undefined);
    return;
  }
  const advances = clusterAdvances(target, clusters, lsPx, wsPx);
  let totalWidth = 0;
  for (const advance of advances) totalWidth += advance;
  const scaleX = limit !== null && totalWidth > limit && totalWidth > 0 ? limit / totalWidth : 1;
  const offsetX = textAlignOffset(state.textAlign, state.direction === "rtl", totalWidth);
  context.save();
  try {
    context.translate(px, py);
    if (scaleX !== 1) context.scale(scaleX, 1);
    Reflect.set(context, "textAlign", "left");
    let cursorX = offsetX;
    for (const [i, cluster] of clusters.entries()) {
      target.enqueue(op, cluster, cursorX, 0);
      cursorX += advances[i] ?? 0;
    }
  } finally {
    context.restore();
  }
}
