// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSS Animations 2 / CSS Transitions 2: CSSAnimation, CSSTransition, the tracker that
// materializes them from lifecycle events, composite-ordered getAnimations(), and the
// KeyframeEffect composite/pseudo-element parity helpers.

import type * as Idl from "./idl/types.generated.js";
import { KsAnimation, KsKeyframeEffect } from "./animations.js";
import type { KsAnimationEffect, KsAnimationTimeline } from "./animations.js";
import { ksGlobal } from "./state.js";
import { finalizeInterface } from "./webidl.js";

export const MAX_TRACKED_CSS_ANIMATIONS = 4096;
export const MAX_PSEUDO_EFFECTS_PER_ELEMENT = 32;
export const ANIMATION_ORIGIN_PRIORITY = {
  transition: 0,
  cssAnimation: 1,
  script: 2,
} as const;

export type AnimationOrigin = "transition" | "cssAnimation" | "script";

const DOCUMENT_POSITION_PRECEDING = 2;
const DOCUMENT_POSITION_FOLLOWING = 4;
const KEYFRAME_RESERVED_KEYS = new Set(["offset", "computedOffset", "easing", "composite"]);
const PSEUDO_ELEMENT_ORDER = new Map<string, number>([
  ["::marker", 1],
  ["::before", 2],
  ["::after", 3],
]);

function domException(message: string, name: string): Error {
  return new ksGlobal.DOMException(message, name);
}

// A shim node carries a node id; anything else reads 0, which never matches a tracked entry.
function nodeIdOf(target: unknown): number {
  const id: unknown =
    typeof target === "object" && target !== null ? Reflect.get(target, "_id") : undefined;
  return typeof id === "number" && id > 0 ? id : 0;
}

function clamp(value: number, low: number, high: number): number {
  return Math.min(high, Math.max(low, value));
}

function clamp01(value: number): number {
  return clamp(value, 0, 1);
}

// Serializes a computed number without float noise or a trailing `.0`.
function formatNumber(value: number): string {
  const rounded = Math.round(value * 1e6) / 1e6;
  return Object.is(rounded, -0) ? "0" : String(rounded);
}

interface NumberValue {
  readonly value: number;
  readonly unit: string;
}

const NUMBER_VALUE_PATTERN = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)([a-z%]*)$/i;

function parseNumberValue(text: string): NumberValue | null {
  const match = NUMBER_VALUE_PATTERN.exec(text.trim());
  if (match === null) return null;
  const value = Number(match[1]);
  if (!Number.isFinite(value)) return null;
  return { value, unit: match[2].toLowerCase() };
}

interface RgbaColor {
  readonly r: number;
  readonly g: number;
  readonly b: number;
  readonly a: number;
}

const HEX_COLOR_PATTERN = /^#([0-9a-f]{3,8})$/i;
const RGB_COLOR_PATTERN = /^rgba?\(([^)]*)\)$/i;

function parseColorChannel(text: string, maximum: number): number | null {
  if (text.endsWith("%")) {
    const percent = Number(text.slice(0, -1));
    return Number.isFinite(percent) ? (percent / 100) * maximum : null;
  }
  const value = Number(text);
  return Number.isFinite(value) ? value : null;
}

function parseHexColor(hex: string): RgbaColor | null {
  if (hex.length !== 3 && hex.length !== 4 && hex.length !== 6 && hex.length !== 8) return null;
  const short = hex.length === 3 || hex.length === 4;
  const step = short ? 1 : 2;
  const channel = (index: number): number => {
    const part = hex.slice(index * step, index * step + step);
    const value = Number.parseInt(short ? part + part : part, 16);
    return Number.isFinite(value) ? value : 0;
  };
  const hasAlpha = hex.length === 4 || hex.length === 8;
  return { r: channel(0), g: channel(1), b: channel(2), a: hasAlpha ? channel(3) / 255 : 1 };
}

function parseColor(text: string): RgbaColor | null {
  const source = text.trim().toLowerCase();
  const hex = HEX_COLOR_PATTERN.exec(source);
  if (hex !== null) return parseHexColor(hex[1]);
  const rgb = RGB_COLOR_PATTERN.exec(source);
  if (rgb === null) return null;
  const parts = rgb[1]
    .replace("/", " ")
    .split(/[\s,]+/u)
    .filter((part) => part !== "");
  if (parts.length !== 3 && parts.length !== 4) return null;
  const red = parseColorChannel(parts[0], 255);
  const green = parseColorChannel(parts[1], 255);
  const blue = parseColorChannel(parts[2], 255);
  if (red === null || green === null || blue === null) return null;
  const alpha = parts.length === 4 ? parseColorChannel(parts[3], 1) : 1;
  if (alpha === null) return null;
  return { r: red, g: green, b: blue, a: alpha };
}

function serializeColor(color: RgbaColor): string {
  const red = Math.round(clamp(color.r, 0, 255));
  const green = Math.round(clamp(color.g, 0, 255));
  const blue = Math.round(clamp(color.b, 0, 255));
  const alpha = clamp(color.a, 0, 1);
  if (alpha >= 1) return `rgb(${red}, ${green}, ${blue})`;
  return `rgba(${red}, ${green}, ${blue}, ${formatNumber(alpha)})`;
}

function addColors(left: RgbaColor, right: RgbaColor): RgbaColor {
  return { r: left.r + right.r, g: left.g + right.g, b: left.b + right.b, a: left.a + right.a };
}

function lerpColor(from: RgbaColor, to: RgbaColor, t: number): RgbaColor {
  const mix = (start: number, end: number): number => start + (end - start) * t;
  return { r: mix(from.r, to.r), g: mix(from.g, to.g), b: mix(from.b, to.b), a: mix(from.a, to.a) };
}

interface TransformFunction {
  readonly name: string;
  readonly args: readonly string[];
}

const SCALE_TRANSFORM_FUNCTIONS = new Set(["scale", "scalex", "scaley", "scalez", "scale3d"]);
const ADDITIVE_TRANSFORM_FUNCTIONS = new Set([
  "translate",
  "translatex",
  "translatey",
  "translatez",
  "translate3d",
  "rotate",
  "rotatex",
  "rotatey",
  "rotatez",
  "skew",
  "skewx",
  "skewy",
]);

function matchingParen(text: string, open: number): number {
  let depth = 0;
  for (let index = open; index < text.length; index++) {
    const char = text[index];
    if (char === "(") depth++;
    else if (char === ")") {
      depth--;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function splitTransformArgs(text: string): string[] {
  const args: string[] = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index < text.length; index++) {
    const char = text[index];
    if (char === "(") depth++;
    else if (char === ")") depth = Math.max(0, depth - 1);
    else if (char === "," && depth === 0) {
      args.push(text.slice(start, index).trim());
      start = index + 1;
    }
  }
  const tail = text.slice(start).trim();
  if (tail !== "") args.push(tail);
  return args;
}

function parseTransformList(text: string): TransformFunction[] | null {
  const source = text.trim();
  if (source === "" || source === "none") return null;
  const functions: TransformFunction[] = [];
  let index = 0;
  while (index < source.length) {
    while (index < source.length && /\s/u.test(source[index])) index++;
    if (index >= source.length) break;
    const nameStart = index;
    while (index < source.length && /[a-z0-9-]/iu.test(source[index])) index++;
    if (index === nameStart) return null;
    const name = source.slice(nameStart, index);
    while (index < source.length && /\s/u.test(source[index])) index++;
    if (source[index] !== "(") return null;
    const close = matchingParen(source, index);
    if (close < 0) return null;
    functions.push({ name, args: splitTransformArgs(source.slice(index + 1, close)) });
    index = close + 1;
  }
  return functions.length > 0 ? functions : null;
}

function serializeTransformFunction(fn: TransformFunction): string {
  return `${fn.name}(${fn.args.join(", ")})`;
}

function combineTransformArgs(
  left: readonly string[],
  right: readonly string[],
  combine: (a: number, b: number) => number,
): string[] | null {
  if (left.length !== right.length) return null;
  const args: string[] = [];
  for (let index = 0; index < left.length; index++) {
    const a = parseNumberValue(left[index]);
    const b = parseNumberValue(right[index]);
    if (a === null || b === null) return null;
    if (a.unit !== b.unit && a.value !== 0 && b.value !== 0) return null;
    const unit = a.unit === "" ? b.unit : a.unit;
    args.push(`${formatNumber(combine(a.value, b.value))}${unit}`);
  }
  return args;
}

function accumulateTransformFunction(
  left: TransformFunction,
  right: TransformFunction,
): TransformFunction | null {
  if (left.name.toLowerCase() !== right.name.toLowerCase()) return null;
  if (SCALE_TRANSFORM_FUNCTIONS.has(left.name.toLowerCase())) {
    const args = combineTransformArgs(left.args, right.args, (a, b) => a + b - 1);
    return args === null ? null : { name: left.name, args };
  }
  if (!ADDITIVE_TRANSFORM_FUNCTIONS.has(left.name.toLowerCase())) return null;
  const args = combineTransformArgs(left.args, right.args, (a, b) => a + b);
  return args === null ? null : { name: left.name, args };
}

function interpolateTransformFunction(
  left: TransformFunction,
  right: TransformFunction,
  t: number,
): TransformFunction | null {
  if (left.name.toLowerCase() !== right.name.toLowerCase()) return null;
  const args = combineTransformArgs(left.args, right.args, (a, b) => a + (b - a) * t);
  return args === null ? null : { name: left.name, args };
}

// CSS Transforms 2: `add` concatenates lists, `accumulate` folds same-shaped lists.
function compositeTransform(
  underlying: string,
  effectValue: string,
  composite: "add" | "accumulate",
): string {
  const base = underlying.trim();
  const effect = effectValue.trim();
  if (composite === "accumulate") {
    const left = parseTransformList(base);
    const right = parseTransformList(effect);
    if (left !== null && right !== null && left.length === right.length) {
      const merged: TransformFunction[] = [];
      for (let index = 0; index < left.length; index++) {
        const fn = accumulateTransformFunction(left[index], right[index]);
        if (fn === null) {
          merged.length = 0;
          break;
        }
        merged.push(fn);
      }
      if (merged.length === left.length) return merged.map(serializeTransformFunction).join(" ");
    }
  }
  if (base === "" || base === "none") return effectValue;
  if (effect === "" || effect === "none") return underlying;
  return `${underlying} ${effectValue}`;
}

/** Applies a KeyframeEffect composite operation to one property value. */
export function compositePropertyValue(
  underlying: string,
  effectValue: string,
  composite: "replace" | "add" | "accumulate",
  property: string,
): string {
  if (composite === "replace") return effectValue;
  if (property === "transform") return compositeTransform(underlying, effectValue, composite);
  const left = parseNumberValue(underlying);
  const right = parseNumberValue(effectValue);
  if (left !== null && right !== null) {
    if (left.unit === right.unit || left.value === 0 || right.value === 0) {
      const unit = left.value === 0 ? right.unit : left.unit;
      return `${formatNumber(left.value + right.value)}${unit}`;
    }
    return `calc(${underlying.trim()} + ${effectValue.trim()})`;
  }
  const from = parseColor(underlying);
  const to = parseColor(effectValue);
  if (from !== null && to !== null) return serializeColor(addColors(from, to));
  // Discrete values cannot combine; replace semantics keep the effect value.
  return effectValue;
}

// IDL keyframe names only: `backgroundColor` is `background-color`, `background-color` is not.
function cssPropertyNameOf(key: string): string | null {
  if (key.startsWith("--")) return key;
  if (key === "cssFloat") return "float";
  if (key === "cssOffset") return "offset";
  if (key.includes("-") || key === "float") return null;
  const css = key.replace(/[A-Z]/g, (char) => "-" + char.toLowerCase());
  return css.startsWith("webkit-") ? "-" + css : css;
}

interface KeyframeSnapshot {
  readonly offset: number;
  readonly composite: string;
  readonly props: ReadonlyMap<string, string>;
}

function snapshotKeyframes(effect: KsKeyframeEffect): KeyframeSnapshot[] {
  const frames: KeyframeSnapshot[] = [];
  for (const frame of effect.getKeyframes()) {
    const props = new Map<string, string>();
    for (const key of Object.keys(frame)) {
      if (KEYFRAME_RESERVED_KEYS.has(key)) continue;
      const property = cssPropertyNameOf(key);
      if (property === null) continue;
      const value: unknown = Reflect.get(frame, key);
      if (typeof value === "string") props.set(property, value);
    }
    const rawOffset: unknown = Reflect.get(frame, "computedOffset");
    const offset = typeof rawOffset === "number" && Number.isFinite(rawOffset) ? rawOffset : 0;
    const rawComposite: unknown = Reflect.get(frame, "composite");
    frames.push({
      offset,
      composite: typeof rawComposite === "string" ? rawComposite : "auto",
      props,
    });
  }
  return frames.sort((a, b) => a.offset - b.offset);
}

interface FramePair {
  readonly left: KeyframeSnapshot;
  readonly right: KeyframeSnapshot;
  readonly t: number;
}

function bracketFrames(frames: readonly KeyframeSnapshot[], progress: number): FramePair | null {
  const first = frames[0];
  const last = frames[frames.length - 1];
  if (first === undefined || last === undefined) return null;
  if (progress <= first.offset) return { left: first, right: first, t: 0 };
  if (progress >= last.offset) return { left: last, right: last, t: 0 };
  for (let index = 0; index < frames.length - 1; index++) {
    const left = frames[index];
    const right = frames[index + 1];
    if (progress >= left.offset && progress <= right.offset) {
      const span = right.offset - left.offset;
      return { left, right, t: span <= 0 ? 0 : (progress - left.offset) / span };
    }
  }
  return { left: last, right: last, t: 0 };
}

function interpolateValue(from: string, to: string, t: number): string {
  const left = parseNumberValue(from);
  const right = parseNumberValue(to);
  if (left !== null && right !== null) {
    if (left.unit === right.unit || left.value === 0 || right.value === 0) {
      const unit = left.value === 0 ? right.unit : left.unit;
      return `${formatNumber(left.value + (right.value - left.value) * t)}${unit}`;
    }
  }
  const fromColor = parseColor(from);
  const toColor = parseColor(to);
  if (fromColor !== null && toColor !== null)
    return serializeColor(lerpColor(fromColor, toColor, t));
  const fromTransform = parseTransformList(from);
  const toTransform = parseTransformList(to);
  if (
    fromTransform !== null &&
    toTransform !== null &&
    fromTransform.length === toTransform.length
  ) {
    const merged: TransformFunction[] = [];
    for (let index = 0; index < fromTransform.length; index++) {
      const fn = interpolateTransformFunction(fromTransform[index], toTransform[index], t);
      if (fn === null) {
        merged.length = 0;
        break;
      }
      merged.push(fn);
    }
    if (merged.length === fromTransform.length) {
      return merged.map(serializeTransformFunction).join(" ");
    }
  }
  return t < 0.5 ? from : to;
}

function effectiveComposite(
  frameComposite: string,
  effectComposite: "replace" | "add" | "accumulate",
): "replace" | "add" | "accumulate" {
  if (frameComposite === "replace" || frameComposite === "add" || frameComposite === "accumulate") {
    return frameComposite;
  }
  return effectComposite;
}

/** Samples one effect at `progress`, folding the effect composite over the underlying style. */
export function sampleKeyframeEffectAt(
  effect: KsKeyframeEffect,
  progress: number,
  underlyingLookup: (cssProp: string) => string,
): Map<string, string> {
  const result = new Map<string, string>();
  const pair = bracketFrames(snapshotKeyframes(effect), clamp01(progress));
  if (pair === null) return result;
  const properties = new Set<string>([...pair.left.props.keys(), ...pair.right.props.keys()]);
  for (const property of properties) {
    const left = pair.left.props.get(property);
    const right = pair.right.props.get(property);
    const single = left ?? right;
    if (single === undefined) continue;
    const value =
      left !== undefined && right !== undefined ? interpolateValue(left, right, pair.t) : single;
    const frameComposite = left !== undefined ? pair.left.composite : pair.right.composite;
    const composite = effectiveComposite(frameComposite, effect.composite);
    result.set(
      property,
      composite === "replace"
        ? value
        : compositePropertyValue(underlyingLookup(property), value, composite, property),
    );
  }
  return result;
}

function fillOf(effect: KsKeyframeEffect): string {
  const fill = effect._timing.fill;
  return fill === "auto" ? "none" : fill;
}

function targetOf(animation: KsAnimation): Idl.Element | null {
  const effect = animation.effect;
  return effect instanceof KsKeyframeEffect ? effect.target : null;
}

// Web Animations 1 §6.4: idle effects, and finished effects that do not fill, draw nothing.
function isAnimationRelevant(animation: KsAnimation): boolean {
  const effect = animation.effect;
  if (!(effect instanceof KsKeyframeEffect) || effect.target === null) return false;
  const state = animation.playState;
  if (state === "idle") return false;
  if (state !== "finished") return true;
  const fill = fillOf(effect);
  if (fill === "forwards" || fill === "both") return true;
  const current = animation.currentTime ?? 0;
  return animation.playbackRate < 0 && current > 0;
}

function matchesRoot(root: unknown, subtree: boolean, target: Idl.Element | null): boolean {
  if (target === null) return false;
  if (target === root) return true;
  if (!subtree || typeof root !== "object" || root === null) return false;
  const contains: unknown = Reflect.get(root, "contains");
  return typeof contains === "function" && Reflect.apply(contains, root, [target]) === true;
}

function defaultCompareTreeOrder(left: Idl.Element, right: Idl.Element): number {
  if (left === right) return 0;
  const compare: unknown = Reflect.get(left, "compareDocumentPosition");
  if (typeof compare === "function") {
    const position = Number(Reflect.apply(compare, left, [right]));
    if ((position & DOCUMENT_POSITION_FOLLOWING) !== 0) return -1;
    if ((position & DOCUMENT_POSITION_PRECEDING) !== 0) return 1;
  }
  return nodeIdOf(left) - nodeIdOf(right);
}

function pseudoRank(pseudo: string | null): number {
  return pseudo === null ? 0 : (PSEUDO_ELEMENT_ORDER.get(pseudo) ?? 4);
}

function comparePseudoElements(left: string | null, right: string | null): number {
  const rank = pseudoRank(left) - pseudoRank(right);
  if (rank !== 0) return rank;
  return (left ?? "").localeCompare(right ?? "");
}

export interface CssAnimationMeta {
  readonly origin: AnimationOrigin;
  readonly target: Idl.Element | null;
  readonly pseudoElement: string | null;
  readonly propertyName: string | null;
  readonly animationName: string | null;
  readonly animationIndex: number;
  readonly generation: number;
}

interface MutableCssAnimationMeta extends CssAnimationMeta {
  animationIndex: number;
}

export type CssAnimationMetaLookup = (animation: KsAnimation) => CssAnimationMeta | null;

interface RankedAnimation {
  readonly animation: KsAnimation;
  readonly meta: CssAnimationMeta | null;
}

function compareRankedAnimations(
  left: RankedAnimation,
  right: RankedAnimation,
  compareTreeOrder: (a: Idl.Element, b: Idl.Element) => number,
): number {
  const leftOrigin = left.meta?.origin ?? "script";
  const rightOrigin = right.meta?.origin ?? "script";
  const rank = ANIMATION_ORIGIN_PRIORITY[leftOrigin] - ANIMATION_ORIGIN_PRIORITY[rightOrigin];
  if (rank !== 0) return rank;
  if (leftOrigin === "script") return left.animation._ksId - right.animation._ksId;
  const leftTarget = left.meta?.target ?? null;
  const rightTarget = right.meta?.target ?? null;
  if (leftTarget !== null && rightTarget !== null && leftTarget !== rightTarget) {
    const treeOrder = compareTreeOrder(leftTarget, rightTarget);
    if (treeOrder !== 0) return treeOrder;
  }
  const pseudo = comparePseudoElements(
    left.meta?.pseudoElement ?? null,
    right.meta?.pseudoElement ?? null,
  );
  if (pseudo !== 0) return pseudo;
  if (leftOrigin === "transition") {
    const generation = (left.meta?.generation ?? 0) - (right.meta?.generation ?? 0);
    if (generation !== 0) return generation;
    const property = (left.meta?.propertyName ?? "").localeCompare(right.meta?.propertyName ?? "");
    if (property !== 0) return property;
  } else {
    const index = (left.meta?.animationIndex ?? 0) - (right.meta?.animationIndex ?? 0);
    if (index !== 0) return index;
  }
  return left.animation._ksId - right.animation._ksId;
}

/** Web Animations §5.5: CSS transitions, then CSS animations, then script animations. */
export function sortAnimationsInCompositeOrder(
  animations: readonly KsAnimation[],
  metaLookup: CssAnimationMetaLookup | null,
  compareTreeOrder: (a: Idl.Element, b: Idl.Element) => number = defaultCompareTreeOrder,
): KsAnimation[] {
  const ranked = animations.map((animation) => ({
    animation,
    meta: metaLookup === null ? null : metaLookup(animation),
  }));
  ranked.sort((left, right) => compareRankedAnimations(left, right, compareTreeOrder));
  return ranked.map((entry) => entry.animation);
}

/** Unified getAnimations() collection for a Document or an Element subtree. */
export function collectAnimations(
  root: unknown,
  subtree: boolean,
  tracker: CssAnimationTracker | null,
  scriptAnimations: readonly KsAnimation[],
  compareTreeOrder?: (a: Idl.Element, b: Idl.Element) => number,
): KsAnimation[] {
  if (tracker !== null) {
    return tracker.getAnimations(root, subtree, scriptAnimations, compareTreeOrder);
  }
  const relevant = scriptAnimations.filter(
    (animation) =>
      isAnimationRelevant(animation) && matchesRoot(root, subtree, targetOf(animation)),
  );
  return sortAnimationsInCompositeOrder(relevant, null, compareTreeOrder);
}

const CSS_ANIM_INTERNAL = Symbol("ks-css-anim-internal");

interface CssAnimationMetadata {
  readonly animationName: string;
  animationIndex: number;
  readonly onCancel: (() => void) | null;
}

interface CssTransitionMetadata {
  readonly transitionProperty: string;
  readonly generation: number;
  readonly onCancel: (() => void) | null;
}

const cssAnimationMetadata = new WeakMap<object, CssAnimationMetadata>();
const cssTransitionMetadata = new WeakMap<object, CssTransitionMetadata>();

/** CSS Animations 2 `CSSAnimation`, an Animation carrying the `@keyframes` name. */
export class KsCSSAnimation extends KsAnimation {
  constructor(
    token?: unknown,
    effect?: KsAnimationEffect | null,
    timeline?: KsAnimationTimeline | null,
  ) {
    if (token !== CSS_ANIM_INTERNAL) throw new TypeError("Illegal constructor");
    super(effect ?? null, timeline);
  }
  get animationName(): string {
    const meta = cssAnimationMetadata.get(this);
    if (meta === undefined) throw new TypeError("Illegal invocation");
    return meta.animationName;
  }
  override cancel(): void {
    super.cancel();
    cssAnimationMetadata.get(this)?.onCancel?.();
  }
}

/** CSS Transitions 2 `CSSTransition`, an Animation carrying the transitioned property. */
export class KsCSSTransition extends KsAnimation {
  constructor(
    token?: unknown,
    effect?: KsAnimationEffect | null,
    timeline?: KsAnimationTimeline | null,
  ) {
    if (token !== CSS_ANIM_INTERNAL) throw new TypeError("Illegal constructor");
    super(effect ?? null, timeline);
  }
  get transitionProperty(): string {
    const meta = cssTransitionMetadata.get(this);
    if (meta === undefined) throw new TypeError("Illegal invocation");
    return meta.transitionProperty;
  }
  override cancel(): void {
    super.cancel();
    cssTransitionMetadata.get(this)?.onCancel?.();
  }
}

finalizeInterface(KsCSSAnimation, {
  name: "CSSAnimation",
  length: 0,
  parent: KsAnimation,
  brandAttrs: true,
});
finalizeInterface(KsCSSTransition, {
  name: "CSSTransition",
  length: 0,
  parent: KsAnimation,
  brandAttrs: true,
});

/** The CSSAnimation/CSSTransition interface objects the page global installs. */
export const CSS_ANIMATIONS_INTERFACES = {
  CSSAnimation: KsCSSAnimation,
  CSSTransition: KsCSSTransition,
} as const;

export interface CssAnimationInit {
  readonly target: Idl.Element;
  readonly animationName: string;
  readonly pseudoElement?: string | null;
  readonly durationMs?: number;
  readonly delayMs?: number;
  readonly iterations?: number;
  readonly direction?: "normal" | "reverse" | "alternate" | "alternate-reverse";
  readonly fill?: "none" | "forwards" | "backwards" | "both" | "auto";
  readonly easing?: string;
  readonly keyframes?: object | null;
  readonly timeline?: KsAnimationTimeline | null;
  readonly animationIndex?: number;
  readonly onCancel?: () => void;
}

export interface CssTransitionInit {
  readonly target: Idl.Element;
  readonly transitionProperty: string;
  readonly pseudoElement?: string | null;
  readonly durationMs?: number;
  readonly delayMs?: number;
  readonly easing?: string;
  readonly fromValue?: string;
  readonly toValue?: string;
  readonly timeline?: KsAnimationTimeline | null;
  readonly generation?: number;
  readonly onCancel?: () => void;
}

function applyInitTiming(
  effect: KsKeyframeEffect,
  durationMs: number | undefined,
  delayMs: number | undefined,
  extra: Idl.OptionalEffectTiming = {},
): void {
  const timing: Idl.OptionalEffectTiming = {
    ...extra,
    duration: durationMs ?? 0,
    delay: delayMs ?? 0,
  };
  effect.updateTiming(timing);
}

/** Materializes a CSSAnimation for one declared `animation-name` entry. */
export function createCSSAnimation(init: CssAnimationInit): KsCSSAnimation {
  const effect = new KsKeyframeEffect(init.target, init.keyframes ?? null, {
    pseudoElement: init.pseudoElement ?? null,
  });
  applyInitTiming(effect, init.durationMs, init.delayMs, {
    iterations: init.iterations,
    direction: init.direction,
    fill: init.fill,
    easing: init.easing,
  });
  const animation = new KsCSSAnimation(CSS_ANIM_INTERNAL, effect, init.timeline);
  cssAnimationMetadata.set(animation, {
    animationName: init.animationName,
    animationIndex: init.animationIndex ?? 0,
    onCancel: init.onCancel ?? null,
  });
  return animation;
}

function transitionKeyframes(
  property: string,
  fromValue: string | undefined,
  toValue: string | undefined,
): object | null {
  if (fromValue === undefined && toValue === undefined) return null;
  return [{ [property]: fromValue ?? "" }, { [property]: toValue ?? "" }];
}

/** Materializes a CSSTransition for one transitioned property. */
export function createCSSTransition(init: CssTransitionInit): KsCSSTransition {
  const effect = new KsKeyframeEffect(
    init.target,
    transitionKeyframes(init.transitionProperty, init.fromValue, init.toValue),
    { pseudoElement: init.pseudoElement ?? null },
  );
  applyInitTiming(effect, init.durationMs, init.delayMs, { easing: init.easing });
  const animation = new KsCSSTransition(CSS_ANIM_INTERNAL, effect, init.timeline);
  cssTransitionMetadata.set(animation, {
    transitionProperty: init.transitionProperty,
    generation: init.generation ?? 0,
    onCancel: init.onCancel ?? null,
  });
  return animation;
}

export interface CssTransitionEventRecord {
  readonly target: Idl.Element;
  readonly type: "transitionrun" | "transitionstart" | "transitionend" | "transitioncancel";
  readonly propertyName: string;
  readonly elapsedTime: number;
  readonly pseudoElement?: string;
  readonly durationMs?: number;
  readonly delayMs?: number;
}

export interface CssAnimationEventRecord {
  readonly target: Idl.Element;
  readonly type: "animationstart" | "animationiteration" | "animationend" | "animationcancel";
  readonly animationName: string;
  readonly elapsedTime: number;
  readonly pseudoElement?: string;
  readonly durationMs?: number;
  readonly delayMs?: number;
  readonly fill?: "none" | "forwards" | "backwards" | "both";
}

export interface CssAnimationTracker {
  onTransitionEvent(record: CssTransitionEventRecord): KsCSSTransition | null;
  onAnimationEvent(record: CssAnimationEventRecord): KsCSSAnimation | null;
  syncElementCssAnimations(
    target: Idl.Element,
    descriptors: readonly CssAnimationInit[],
  ): readonly KsCSSAnimation[];
  getAnimations(
    root: unknown,
    subtree: boolean,
    scriptAnimations: readonly KsAnimation[],
    compareTreeOrder?: (a: Idl.Element, b: Idl.Element) => number,
  ): KsAnimation[];
  removeForElement(target: Idl.Element): void;
  clear(): void;
  readonly size: number;
}

interface TrackedEntry {
  readonly animation: KsAnimation;
  readonly target: Idl.Element;
  readonly pseudoElement: string | null;
  readonly kind: "transition" | "cssAnimation";
  readonly name: string;
}

function trackerEntryKey(
  kind: "transition" | "cssAnimation",
  target: Idl.Element,
  pseudoElement: string | null,
  name: string,
): string {
  return `${kind}\u0000${nodeIdOf(target)}\u0000${pseudoElement ?? ""}\u0000${name}`;
}

function resumeAnimation(animation: KsAnimation): void {
  const state = animation.playState;
  if (state === "idle" || state === "finished") animation.play();
}

// A lifecycle event that already ended the effect must not leave it play-pending forever.
function finishQuietly(animation: KsAnimation): void {
  try {
    animation.finish();
  } catch {
    animation.cancel();
  }
}

/** Creates a per-document tracker for live CSS animations and transitions. */
export function createCssAnimationTracker(): CssAnimationTracker {
  const entries = new Map<string, TrackedEntry>();
  const perElement = new WeakMap<Idl.Element, Set<string>>();
  const metadata = new WeakMap<KsAnimation, MutableCssAnimationMeta>();
  let nextGeneration = 1;

  function indexKey(target: Idl.Element, key: string): void {
    let keys = perElement.get(target);
    if (keys === undefined) {
      keys = new Set();
      perElement.set(target, keys);
    }
    keys.add(key);
  }

  function drop(key: string): void {
    const entry = entries.get(key);
    if (entry === undefined) return;
    entries.delete(key);
    perElement.get(entry.target)?.delete(key);
  }

  // Bounded so a page cannot grow the tracker without limit: finished entries go first.
  function evictOne(): void {
    for (const [key, entry] of entries) {
      const state = entry.animation.playState;
      if (state === "finished" || state === "idle") {
        drop(key);
        return;
      }
    }
    const oldest = entries.keys().next();
    if (!oldest.done) drop(oldest.value);
  }

  function track(entry: TrackedEntry): void {
    if (entries.size >= MAX_TRACKED_CSS_ANIMATIONS) evictOne();
    const key = trackerEntryKey(entry.kind, entry.target, entry.pseudoElement, entry.name);
    entries.set(key, entry);
    indexKey(entry.target, key);
  }

  function countPseudoAnimations(target: Idl.Element): number {
    const keys = perElement.get(target);
    if (keys === undefined) return 0;
    let count = 0;
    for (const key of keys) {
      const entry = entries.get(key);
      if (entry !== undefined && entry.kind === "cssAnimation" && entry.pseudoElement !== null) {
        count++;
      }
    }
    return count;
  }

  function onTransitionEvent(record: CssTransitionEventRecord): KsCSSTransition | null {
    const pseudoElement = record.pseudoElement ?? null;
    const key = trackerEntryKey("transition", record.target, pseudoElement, record.propertyName);
    const existing = entries.get(key);
    if (record.type === "transitioncancel") {
      if (existing === undefined || !(existing.animation instanceof KsCSSTransition)) return null;
      existing.animation.cancel();
      drop(key);
      return existing.animation;
    }
    if (record.type === "transitionend") {
      if (existing === undefined || !(existing.animation instanceof KsCSSTransition)) return null;
      const animation = existing.animation;
      finishQuietly(animation);
      // CSS transitions never fill forwards, so the ended transition leaves the tracker.
      drop(key);
      return animation;
    }
    if (existing !== undefined && existing.animation instanceof KsCSSTransition) {
      resumeAnimation(existing.animation);
      return existing.animation;
    }
    const generation = nextGeneration++;
    const animation = createCSSTransition({
      target: record.target,
      transitionProperty: record.propertyName,
      pseudoElement,
      durationMs: record.durationMs,
      delayMs: record.delayMs,
      generation,
      onCancel: () => drop(key),
    });
    animation.play();
    track({
      animation,
      target: record.target,
      pseudoElement,
      kind: "transition",
      name: record.propertyName,
    });
    metadata.set(animation, {
      origin: "transition",
      target: record.target,
      pseudoElement,
      propertyName: record.propertyName,
      animationName: null,
      animationIndex: 0,
      generation,
    });
    return animation;
  }

  function onAnimationEvent(record: CssAnimationEventRecord): KsCSSAnimation | null {
    const pseudoElement = record.pseudoElement ?? null;
    const key = trackerEntryKey("cssAnimation", record.target, pseudoElement, record.animationName);
    const existing = entries.get(key);
    if (record.type === "animationcancel") {
      if (existing === undefined || !(existing.animation instanceof KsCSSAnimation)) return null;
      existing.animation.cancel();
      drop(key);
      return existing.animation;
    }
    if (record.type === "animationend") {
      if (existing === undefined || !(existing.animation instanceof KsCSSAnimation)) return null;
      const animation = existing.animation;
      finishQuietly(animation);
      const effect = animation.effect;
      const fill = effect instanceof KsKeyframeEffect ? fillOf(effect) : "none";
      if (fill !== "forwards" && fill !== "both") drop(key);
      return animation;
    }
    if (existing !== undefined && existing.animation instanceof KsCSSAnimation) {
      resumeAnimation(existing.animation);
      return existing.animation;
    }
    const animation = createCSSAnimation({
      target: record.target,
      animationName: record.animationName,
      pseudoElement,
      durationMs: record.durationMs,
      delayMs: record.delayMs,
      fill: record.fill,
      onCancel: () => drop(key),
    });
    animation.play();
    track({
      animation,
      target: record.target,
      pseudoElement,
      kind: "cssAnimation",
      name: record.animationName,
    });
    metadata.set(animation, {
      origin: "cssAnimation",
      target: record.target,
      pseudoElement,
      propertyName: null,
      animationName: record.animationName,
      animationIndex: 0,
      generation: 0,
    });
    return animation;
  }

  function syncElementCssAnimations(
    target: Idl.Element,
    descriptors: readonly CssAnimationInit[],
  ): readonly KsCSSAnimation[] {
    const wanted = new Map<string, CssAnimationInit>();
    descriptors.forEach((descriptor, index) => {
      if (wanted.has(descriptor.animationName)) return;
      wanted.set(descriptor.animationName, {
        ...descriptor,
        animationIndex: descriptor.animationIndex ?? index,
      });
    });
    const wantedKeys = new Set<string>();
    for (const descriptor of wanted.values()) {
      wantedKeys.add(
        trackerEntryKey(
          "cssAnimation",
          target,
          descriptor.pseudoElement ?? null,
          descriptor.animationName,
        ),
      );
    }
    const keys = perElement.get(target);
    if (keys !== undefined) {
      for (const key of [...keys]) {
        const entry = entries.get(key);
        if (entry === undefined || entry.kind !== "cssAnimation") continue;
        if (wantedKeys.has(key)) continue;
        drop(key);
        entry.animation.cancel();
      }
    }
    const out: KsCSSAnimation[] = [];
    for (const descriptor of wanted.values()) {
      const pseudoElement = descriptor.pseudoElement ?? null;
      const key = trackerEntryKey("cssAnimation", target, pseudoElement, descriptor.animationName);
      const existing = entries.get(key);
      if (existing !== undefined && existing.animation instanceof KsCSSAnimation) {
        const meta = metadata.get(existing.animation);
        if (meta !== undefined) meta.animationIndex = descriptor.animationIndex ?? 0;
        resumeAnimation(existing.animation);
        out.push(existing.animation);
        continue;
      }
      if (
        pseudoElement !== null &&
        countPseudoAnimations(target) >= MAX_PSEUDO_EFFECTS_PER_ELEMENT
      ) {
        continue;
      }
      const animation = createCSSAnimation({
        ...descriptor,
        onCancel: () => drop(key),
      });
      animation.play();
      track({
        animation,
        target,
        pseudoElement,
        kind: "cssAnimation",
        name: descriptor.animationName,
      });
      metadata.set(animation, {
        origin: "cssAnimation",
        target,
        pseudoElement,
        propertyName: null,
        animationName: descriptor.animationName,
        animationIndex: descriptor.animationIndex ?? 0,
        generation: 0,
      });
      out.push(animation);
    }
    return out;
  }

  function getAnimations(
    root: unknown,
    subtree: boolean,
    scriptAnimations: readonly KsAnimation[],
    compareTreeOrder?: (a: Idl.Element, b: Idl.Element) => number,
  ): KsAnimation[] {
    const collected: KsAnimation[] = [];
    for (const entry of entries.values()) {
      if (!isAnimationRelevant(entry.animation)) continue;
      if (!matchesRoot(root, subtree, entry.target)) continue;
      collected.push(entry.animation);
    }
    for (const animation of scriptAnimations) {
      if (!isAnimationRelevant(animation)) continue;
      if (!matchesRoot(root, subtree, targetOf(animation))) continue;
      collected.push(animation);
    }
    return sortAnimationsInCompositeOrder(
      collected,
      (animation) => metadata.get(animation) ?? null,
      compareTreeOrder,
    );
  }

  function removeForElement(target: Idl.Element): void {
    const keys = perElement.get(target);
    if (keys === undefined) return;
    for (const key of [...keys]) drop(key);
    perElement.delete(target);
  }

  function clear(): void {
    entries.clear();
  }

  return {
    onTransitionEvent,
    onAnimationEvent,
    syncElementCssAnimations,
    getAnimations,
    removeForElement,
    clear,
    get size(): number {
      return entries.size;
    },
  };
}

function animationProgress(animation: KsAnimation): number {
  const effect = animation.effect;
  if (!(effect instanceof KsKeyframeEffect)) return 0;
  const timing = effect._timing;
  const duration = timing.duration === "auto" ? 0 : timing.duration;
  const activeDuration = duration * timing.iterations;
  const current = animation.currentTime;
  if (current === null) return 0;
  if (activeDuration <= 0) {
    return animation.playState === "finished" && animation.playbackRate >= 0 ? 1 : 0;
  }
  return clamp01((current - timing.delay) / activeDuration);
}

/** Folds active effects targeting one element/pseudo-element over a base style. */
export function composeElementAnimations(
  element: Idl.Element,
  pseudoElement: string | null,
  animations: readonly KsAnimation[],
  baseStyleLookup: (cssProp: string) => string,
): Map<string, string> {
  const matching = animations.filter((animation) => {
    const effect = animation.effect;
    if (!(effect instanceof KsKeyframeEffect)) return false;
    if (effect.target !== element) return false;
    if ((effect.pseudoElement ?? null) !== pseudoElement) return false;
    return isAnimationRelevant(animation);
  });
  const result = new Map<string, string>();
  for (const animation of sortAnimationsInCompositeOrder(matching, null)) {
    const effect = animation.effect;
    if (!(effect instanceof KsKeyframeEffect)) continue;
    const sampled = sampleKeyframeEffectAt(
      effect,
      animationProgress(animation),
      (property) => result.get(property) ?? baseStyleLookup(property),
    );
    for (const [property, value] of sampled) result.set(property, value);
  }
  return result;
}

interface ComputedStyleLike {
  getPropertyValue(property: string): string;
}

interface StyleDeclarationLike {
  setProperty(property: string, value: string): void;
}

function isStyleDeclaration(value: unknown): value is StyleDeclarationLike {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "setProperty") === "function"
  );
}

function isDisconnected(target: Idl.Element): boolean {
  return Reflect.get(target, "isConnected") === false;
}

function animatedProperties(effect: KsKeyframeEffect): Set<string> {
  const names = new Set<string>();
  for (const frame of effect.getKeyframes()) {
    for (const key of Object.keys(frame)) {
      if (KEYFRAME_RESERVED_KEYS.has(key)) continue;
      const property = cssPropertyNameOf(key);
      if (property !== null) names.add(property);
    }
  }
  return names;
}

/** Web Animations 1 §4.4.18: writes the effect's computed values into the inline style. */
export function commitKeyframeEffectStyles(
  animation: KsAnimation,
  getComputed: (element: Idl.Element, pseudo?: string | null) => ComputedStyleLike,
): boolean {
  const effect = animation.effect;
  if (!(effect instanceof KsKeyframeEffect)) return false;
  const target = effect.target;
  if (target === null) {
    throw domException("The animation effect has no target element.", "InvalidStateError");
  }
  if (isDisconnected(target)) {
    throw domException("The target element is not connected.", "InvalidStateError");
  }
  if (effect.pseudoElement !== null) {
    throw domException(
      "A pseudo-element target cannot have a style attribute.",
      "NoModificationAllowedError",
    );
  }
  const style: unknown = Reflect.get(target, "style");
  if (!isStyleDeclaration(style)) {
    throw domException(
      "The target element cannot have a style attribute.",
      "NoModificationAllowedError",
    );
  }
  const computed = getComputed(target, null);
  for (const property of animatedProperties(effect)) {
    style.setProperty(property, computed.getPropertyValue(property));
  }
  return true;
}
