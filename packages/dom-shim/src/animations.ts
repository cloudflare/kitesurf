// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Animations (web-animations-1): Element.animate, Animation, KeyframeEffect, timelines.
// Timing math and interpolation live in Rust (core waapi.rs); this owns the playback model.

import type * as Idl from "./idl/types.generated.js";
import { KsEvent, setEventCurrentTarget, setEventTarget } from "./events/event.js";
import { isEventListenerAllowed } from "./events/dispatch.js";
import { bumpMutationSeq } from "./mutations/seq.js";
import { dom, ksGlobal, opts } from "./state.js";
import { ksInternals } from "./internals.js";
import { finalizeInterface } from "./webidl.js";

type TaskScheduler = (fn: () => void, ms: number) => unknown;
type Direction = "normal" | "reverse" | "alternate" | "alternate-reverse";
type Fill = "none" | "forwards" | "backwards" | "both" | "auto";
type Composite = "replace" | "add" | "accumulate" | "auto";

const DIRECTIONS: readonly Direction[] = ["normal", "reverse", "alternate", "alternate-reverse"];
const FILLS: readonly Fill[] = ["none", "forwards", "backwards", "both", "auto"];
const COMPOSITES: readonly Composite[] = ["replace", "add", "accumulate", "auto"];
const RESERVED_KEYFRAME_KEYS = new Set(["offset", "easing", "composite"]);
// Properties that exist but do not animate. Keyframe processing must not read them at all,
// so a getter defined on one is never invoked (web-animations-1 §5.3.1 step 1).
const NON_ANIMATABLE_KEYFRAME_PROPS = new Set([
  "animation",
  "animationComposition",
  "animationDelay",
  "animationDirection",
  "animationDuration",
  "animationFillMode",
  "animationIterationCount",
  "animationName",
  "animationPlayState",
  "animationTimeline",
  "animationTimingFunction",
  "contain",
  "direction",
  "textCombineUpright",
  "textOrientation",
  "transition",
  "transitionBehavior",
  "transitionDelay",
  "transitionDuration",
  "transitionProperty",
  "transitionTimingFunction",
  "unicodeBidi",
  "willChange",
  "writingMode",
]);
const ILLEGAL = Symbol("ks-animation-internal");

// Page-script hands over the timer wheel's setTimeout so finish/cancel events share the
// page's task FIFO; the raw timer only covers animations started before that handover.
let scheduleTask: TaskScheduler = (fn, ms) => setTimeout(fn, ms);
export function setAnimationTaskScheduler(scheduler: TaskScheduler): void {
  scheduleTask = scheduler;
}

// Rust samples the same clock (now_for_animations), so the epoch start time JS hands
// over and the time Rust measures from it agree. In production Date.now freezes within a
// turn, so deltas around synchronous work read 0.
// Captured at load: a page that moves Date.now must not latch the timeline's high-water mark.
const nativeDateNow = Date.now.bind(Date);

function clockMs(): number {
  // updateClockFloor only ever stores a finite number.
  return Math.max(nativeDateNow(), ksInternals.clockFloorMs ?? 0);
}

function domException(message: string, name: string): Error {
  return new ksGlobal.DOMException(message, name);
}

interface TimingState {
  delay: number;
  endDelay: number;
  fill: Fill;
  iterationStart: number;
  iterations: number;
  duration: number | "auto";
  direction: Direction;
  easing: string;
}

function defaultTiming(): TimingState {
  return {
    delay: 0,
    endDelay: 0,
    fill: "auto",
    iterationStart: 0,
    iterations: 1,
    duration: "auto",
    direction: "normal",
    easing: "linear",
  };
}

function timingArray(t: TimingState): number[] {
  const fill = t.fill === "auto" ? 0 : FILLS.indexOf(t.fill);
  const duration = t.duration === "auto" ? 0 : t.duration;
  return [
    t.delay,
    t.endDelay,
    duration,
    t.iterations,
    t.iterationStart,
    DIRECTIONS.indexOf(t.direction),
    fill,
  ];
}

// The Rust parser is the easing grammar of record: anything stylo can't compute as an
// <easing-function> would sample as linear, so it has to be the TypeError Chrome throws.
function checkEasing(easing: string): void {
  try {
    dom.waapiComputedTiming(new Float64Array(timingArray(defaultTiming())), easing, undefined, 1);
  } catch (e) {
    throw new TypeError(
      e instanceof Error ? e.message : `'${easing}' is not a valid value for easing`,
    );
  }
}

function finiteDouble(value: unknown, member: string): number {
  const n = Number(value);
  if (!Number.isFinite(n)) {
    throw new TypeError(
      `Failed to read the '${member}' property from 'EffectTiming': The provided double value is non-finite.`,
    );
  }
  return n;
}

function enumValue<T extends string>(value: unknown, allowed: readonly T[], type: string): T {
  const s = String(value);
  const member = allowed.find((a) => a === s);
  if (member === undefined) {
    throw new TypeError(`The provided value '${s}' is not a valid enum value of type ${type}.`);
  }
  return member;
}

// Members are read in IDL dictionary order (alphabetical), then validated together so a
// bad member leaves the timing untouched, as updateTiming() requires.
function applyTiming(state: TimingState, input: unknown): void {
  if (input === undefined || input === null) return;
  if (typeof input !== "object" && typeof input !== "function") {
    throw new TypeError("Failed to convert value to 'OptionalEffectTiming'.");
  }
  const read = (member: string): unknown => Reflect.get(input, member);
  const next = { ...state };
  const delay = read("delay");
  if (delay !== undefined) next.delay = finiteDouble(delay, "delay");
  const direction = read("direction");
  if (direction !== undefined)
    next.direction = enumValue(direction, DIRECTIONS, "PlaybackDirection");
  const duration = read("duration");
  if (duration !== undefined) {
    if (typeof duration === "string") {
      if (duration !== "auto") throw new TypeError(`Invalid duration '${duration}'.`);
      next.duration = "auto";
    } else {
      const n = Number(duration);
      if (Number.isNaN(n) || n < 0)
        throw new TypeError("Effect duration must be a non-negative number or 'auto'.");
      next.duration = n;
    }
  }
  const easing = read("easing");
  if (easing !== undefined) next.easing = String(easing);
  const endDelay = read("endDelay");
  if (endDelay !== undefined) next.endDelay = finiteDouble(endDelay, "endDelay");
  const fill = read("fill");
  if (fill !== undefined) next.fill = enumValue(fill, FILLS, "FillMode");
  const iterationStart = read("iterationStart");
  if (iterationStart !== undefined) {
    const n = finiteDouble(iterationStart, "iterationStart");
    if (n < 0) throw new TypeError("iterationStart must be non-negative.");
    next.iterationStart = n;
  }
  const iterations = read("iterations");
  if (iterations !== undefined) {
    const n = Number(iterations);
    if (Number.isNaN(n) || n < 0) throw new TypeError("iterations must be non-negative.");
    next.iterations = n;
  }
  if (next.easing !== state.easing) checkEasing(next.easing);
  Object.assign(state, next);
}

interface Keyframe {
  offset: number | null;
  computedOffset: number;
  easing: string;
  composite: Composite;
  props: Map<string, string>;
}

// IDL attribute names only: `backgroundColor`, `cssFloat`, `--custom`. Chrome ignores the
// hyphenated CSS spelling as a keyframe key, so `background-color` maps to nothing.
function cssPropertyName(key: string): string | null {
  if (key.startsWith("--")) return key;
  if (key === "cssFloat") return "float";
  if (key === "cssOffset") return "offset";
  if (key.includes("-") || key === "float") return null;
  const css = key.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
  return css.startsWith("webkit-") ? "-" + css : css;
}

// Bounded so a page that feeds random property names cannot grow the cache without limit.
const MAX_KEYFRAME_PROPERTY_CACHE = 1024;
const animatablePropertyCache = new Map<string, boolean>();

// Whether the property animates at all. Without a canonicalizer the name cannot be checked,
// so unknown names are kept rather than silently dropped.
function cssPropertyAnimates(property: string): boolean {
  const cached = animatablePropertyCache.get(property);
  if (cached !== undefined) return cached;
  const canon = opts?.canonicalizeInlineStyle;
  if (typeof canon !== "function") return true;
  let animates: boolean;
  try {
    animates = canon(`${property}: initial`).length > 0;
  } catch {
    animates = false;
  }
  if (animatablePropertyCache.size >= MAX_KEYFRAME_PROPERTY_CACHE) animatablePropertyCache.clear();
  animatablePropertyCache.set(property, animates);
  return animates;
}

// A keyframe key is read only when it names an animatable CSS property; the check happens
// before Reflect.get, so accessors on anything else are never invoked.
function isAnimatableKeyframeKey(key: string): boolean {
  if (RESERVED_KEYFRAME_KEYS.has(key) || NON_ANIMATABLE_KEYFRAME_PROPS.has(key)) return false;
  const css = cssPropertyName(key);
  return css !== null && cssPropertyAnimates(css);
}

function keyframeOffset(value: unknown): number | null {
  if (value === undefined || value === null) return null;
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError("Keyframe offsets must be finite numbers.");
  return n;
}

function isIterable(value: unknown): value is Iterable<unknown> {
  const holder = (typeof value === "object" && value !== null) || typeof value === "function";
  return holder && typeof Reflect.get(value, Symbol.iterator) === "function";
}

function toList(value: unknown): unknown[] {
  return typeof value === "object" && isIterable(value) ? Array.from(value) : [value];
}

// web-animations-1 §5.3.3 "compute missing keyframe offsets": the ends default to 0
// and 1, and the keyframes between two known offsets spread evenly across them.
function computeMissingOffsets(frames: Keyframe[]): void {
  if (frames.length === 0) return;
  for (const f of frames) f.computedOffset = f.offset ?? NaN;
  const first = frames[0];
  if (first !== undefined && frames.length > 1 && Number.isNaN(first.computedOffset)) {
    first.computedOffset = 0;
  }
  const last = frames[frames.length - 1];
  if (last === undefined) return;
  if (Number.isNaN(last.computedOffset)) last.computedOffset = 1;
  let prev = 0;
  for (let i = 1; i < frames.length; i++) {
    const frame = frames[i];
    if (frame === undefined || Number.isNaN(frame.computedOffset)) continue;
    const span = i - prev;
    const start = frames[prev];
    const a = start === undefined ? 0 : start.computedOffset;
    for (let j = prev + 1; j < i; j++) {
      const target = frames[j];
      if (target === undefined) continue;
      target.computedOffset = a + ((frame.computedOffset - a) * (j - prev)) / span;
    }
    prev = i;
  }
}

function validateOffsets(frames: Keyframe[]): void {
  let floor = -Infinity;
  for (const f of frames) {
    if (f.offset === null) continue;
    if (f.offset < 0 || f.offset > 1)
      throw new TypeError("Offsets must be null or in the range [0,1].");
    if (f.offset < floor) throw new TypeError("Offsets must be monotonically non-decreasing.");
    floor = f.offset;
  }
}

function processKeyframes(input: unknown): Keyframe[] {
  if (input === undefined || input === null) return [];
  if (typeof input !== "object" && typeof input !== "function") {
    throw new TypeError("Keyframes argument must be an object.");
  }
  const method: unknown = Reflect.get(input, Symbol.iterator);
  const frames: Keyframe[] = [];
  if (method !== undefined && method !== null) {
    if (!isIterable(input)) throw new TypeError("Keyframes argument is not iterable.");
    for (const entry of Array.from(input)) {
      let k: object;
      if (entry === undefined || entry === null) k = {};
      else if (typeof entry === "object") k = entry;
      else throw new TypeError("Keyframes must be objects.");
      const props = new Map<string, string>();
      for (const key of Object.keys(k)) {
        if (isAnimatableKeyframeKey(key)) props.set(key, String(Reflect.get(k, key)));
      }
      const easing: unknown = Reflect.get(k, "easing");
      const composite: unknown = Reflect.get(k, "composite");
      frames.push({
        offset: keyframeOffset(Reflect.get(k, "offset")),
        computedOffset: NaN,
        easing: easing === undefined ? "linear" : String(easing),
        composite:
          composite === undefined || composite === null
            ? "auto"
            : enumValue(composite, COMPOSITES, "CompositeOperationOrAuto"),
        props,
      });
    }
  } else {
    const byOffset = new Map<number, Map<string, string>>();
    for (const key of Object.keys(input).sort()) {
      if (!isAnimatableKeyframeKey(key)) continue;
      const values = toList(Reflect.get(input, key)).map(String);
      values.forEach((value, i) => {
        const at = values.length === 1 ? 1 : i / (values.length - 1);
        let props = byOffset.get(at);
        if (!props) byOffset.set(at, (props = new Map()));
        props.set(key, value);
      });
    }
    for (const [at, props] of [...byOffset.entries()].sort((a, b) => a[0] - b[0])) {
      frames.push({ offset: null, computedOffset: at, easing: "linear", composite: "auto", props });
    }
    const offset: unknown = Reflect.get(input, "offset");
    const offsets = offset === undefined ? [] : toList(offset);
    if (offsets.length > frames.length) {
      throw new TypeError("Offsets must not have more items than the keyframes they apply to.");
    }
    offsets.forEach((o, i) => {
      const frame = frames[i];
      if (frame !== undefined) frame.offset = keyframeOffset(o);
    });
    const easing: unknown = Reflect.get(input, "easing");
    const easings = easing === undefined ? [] : toList(easing).map(String);
    if (easings.length)
      frames.forEach((f, i) => {
        f.easing = easings[i % easings.length] ?? "";
      });
    const composite: unknown = Reflect.get(input, "composite");
    const composites = composite === undefined ? [] : toList(composite);
    if (composites.length) {
      frames.forEach((f, i) => {
        f.composite = enumValue(
          composites[i % composites.length],
          COMPOSITES,
          "CompositeOperationOrAuto",
        );
      });
    }
    if (offsets.length === 0) {
      for (const f of frames) f.offset = null;
      validateOffsets(frames);
      for (const f of frames) checkEasing(f.easing);
      return frames;
    }
  }
  validateOffsets(frames);
  computeMissingOffsets(frames);
  for (const f of frames) checkEasing(f.easing);
  return frames;
}

function keyframesJson(frames: Keyframe[]): string {
  return JSON.stringify(
    frames.map((f) => ({
      offset: f.computedOffset,
      easing: f.easing === "linear" ? null : f.easing,
      props: [...f.props].flatMap(([key, value]) => {
        const css = cssPropertyName(key);
        return css ? [[css, value]] : [];
      }),
    })),
  );
}

function nodeIdOf(target: unknown): number {
  const id: unknown =
    typeof target === "object" && target !== null ? Reflect.get(target, "_id") : undefined;
  return typeof id === "number" && id > 0 ? id : 0;
}

function isEventHandler(value: unknown): value is Idl.EventHandlerNonNull {
  return typeof value === "function";
}

export class KsAnimationTimeline {
  constructor(token?: unknown) {
    if (token !== ILLEGAL) throw new TypeError("Illegal constructor");
  }
  get currentTime(): number | null {
    return null;
  }
  // Epoch ms the timeline's zero sits at. Start times cross to Rust as epoch ms, because
  // Rust measures them against the animation clock, not against this timeline.
  get _originEpoch(): number {
    return 0;
  }
}

export class KsDocumentTimeline extends KsAnimationTimeline implements Idl.DocumentTimeline {
  #origin: number;
  constructor(options?: { originTime?: number }) {
    super(ILLEGAL);
    const originTime =
      options?.originTime === undefined ? 0 : finiteDouble(options.originTime, "originTime");
    this.#origin = documentTimelineOriginMs() + originTime;
  }
  override get currentTime(): number | null {
    return timelineNowMs() - this.#origin;
  }
  override get _originEpoch(): number {
    return this.#origin;
  }
}

let timelineHighWaterMs = 0;

// During an animation frame the timelines take the frame's timestamp; otherwise the live clock.
// The high-water mark keeps time monotonic when the clock floor ran ahead of the frame sample.
function timelineNowMs(): number {
  const now = ksInternals.animationFrameTimeMs ?? clockMs();
  if (now > timelineHighWaterMs) timelineHighWaterMs = now;
  return timelineHighWaterMs;
}

// The time origin, as performance.now() and so rAF timestamps count from it; frames publish
// their time on the same base. page-script publishes pageTimeOriginMs at install; before that
// the native timeOrigin (when it is a real epoch base) or the load-time clock stands in.
function documentTimelineOriginMs(): number {
  const pageOrigin = ksInternals.pageTimeOriginMs;
  if (pageOrigin !== undefined && pageOrigin > 0) return pageOrigin;
  const nativeOrigin =
    typeof performance !== "undefined" && typeof performance.timeOrigin === "number"
      ? performance.timeOrigin
      : 0;
  return nativeOrigin > 0 ? nativeOrigin : clockMs();
}
let documentTimeline: KsDocumentTimeline | null = null;
export function getDocumentTimeline(): KsDocumentTimeline {
  return (documentTimeline ??= new KsDocumentTimeline());
}

export class KsAnimationEffect implements Idl.AnimationEffect {
  _timing: TimingState = defaultTiming();
  _animation: KsAnimation | null = null;
  constructor(token?: unknown) {
    if (token !== ILLEGAL) throw new TypeError("Illegal constructor");
  }
  getTiming(): Idl.EffectTiming & Record<string, unknown> {
    const t = this._timing;
    return {
      delay: t.delay,
      endDelay: t.endDelay,
      fill: t.fill,
      iterationStart: t.iterationStart,
      iterations: t.iterations,
      duration: t.duration,
      direction: t.direction,
      easing: t.easing,
    };
  }
  getComputedTiming(): Idl.ComputedEffectTiming & Record<string, unknown> {
    const t = this._timing;
    const anim = this._animation;
    const localTime = anim ? anim.currentTime : null;
    const out = dom.waapiComputedTiming(
      new Float64Array(timingArray(t)),
      t.easing,
      localTime ?? undefined,
      anim ? anim.playbackRate : 1,
    );
    const orNull = (n: number) => (Number.isNaN(n) ? null : n);
    return {
      ...this.getTiming(),
      // The computed timing reports a resolved start time; an effect alone starts at zero.
      startTime: 0,
      fill: t.fill === "auto" ? "none" : t.fill,
      duration: t.duration === "auto" ? 0 : t.duration,
      activeDuration: this._activeDuration(),
      endTime: this._endTime(),
      localTime,
      progress: orNull(out[3] ?? Number.NaN),
      currentIteration: orNull(out[4] ?? Number.NaN),
    };
  }
  updateTiming(timing?: Idl.OptionalEffectTiming): void {
    applyTiming(this._timing, timing);
    this._changed();
  }
  // 0 * Infinity is NaN, but a zero-duration effect has no active time at all.
  _activeDuration(): number {
    const t = this._timing;
    const duration = t.duration === "auto" ? 0 : t.duration;
    if (duration === 0 || t.iterations === 0) return 0;
    return duration * t.iterations;
  }
  _endTime(): number {
    const t = this._timing;
    return Math.max(t.delay + this._activeDuration() + t.endDelay, 0);
  }
  _changed(): void {
    this._animation?._effectChanged();
  }
}

// A shim node carries a node id and nodeIdOf reads 0 for anything else, which is
// the check an effect's target must pass.
function isTargetElement(value: unknown): value is Idl.Element {
  return typeof value === "object" && value !== null && nodeIdOf(value) !== 0;
}

function isStyleDeclaration(value: unknown): value is Idl.CSSStyleDeclaration {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "setProperty") === "function"
  );
}

// Pseudo-elements a keyframe effect may target. The name is matched case-insensitively and
// serialized lowercase; an argument keeps its case (::highlight(camelCase)).
const SIMPLE_PSEUDO_ELEMENTS = new Set([
  "after",
  "backdrop",
  "before",
  "checkmark",
  "column",
  "cue",
  "cue-region",
  "details-content",
  "file-selector-button",
  "first-letter",
  "first-line",
  "grammar-error",
  "marker",
  "picker",
  "picker-icon",
  "placeholder",
  "scroll-marker",
  "scroll-marker-group",
  "search-text",
  "selection",
  "spelling-error",
  "target-text",
  "view-transition",
]);
const LEGACY_PSEUDO_ELEMENTS = new Set(["after", "before", "first-letter", "first-line"]);
const FUNCTIONAL_PSEUDO_ELEMENTS = new Set([
  "cue",
  "cue-region",
  "highlight",
  "part",
  "slotted",
  "view-transition-group",
  "view-transition-image-pair",
  "view-transition-new",
  "view-transition-old",
]);

// web-animations-1 §5.3 "valid pseudo-element": null stays null, the four single-colon
// spellings are legacy aliases, and anything that is not a known pseudo-element throws.
function normalizePseudoElement(value: string | null): string | null {
  if (value === null) return null;
  const text = String(value);
  const singleColon = text.startsWith(":") && !text.startsWith("::");
  if (!singleColon && !text.startsWith("::")) {
    throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
  }
  const body = text.slice(singleColon ? 1 : 2);
  const open = body.indexOf("(");
  const name = (open < 0 ? body : body.slice(0, open)).toLowerCase();
  if (!name || !/^[a-z][a-z0-9-]*$/.test(name)) {
    throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
  }
  if (singleColon) {
    if (open >= 0 || !LEGACY_PSEUDO_ELEMENTS.has(name)) {
      throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
    }
    return `::${name}`;
  }
  if (open < 0) {
    if (!SIMPLE_PSEUDO_ELEMENTS.has(name)) {
      throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
    }
    return `::${name}`;
  }
  if (!body.endsWith(")") || !FUNCTIONAL_PSEUDO_ELEMENTS.has(name)) {
    throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
  }
  const argument = body.slice(open + 1, -1).trim();
  if (!argument) throw domException(`'${text}' is not a valid pseudo-element.`, "SyntaxError");
  return `::${name}(${argument})`;
}

export class KsKeyframeEffect extends KsAnimationEffect implements Idl.KeyframeEffect {
  #target: Idl.Element | null = null;
  #composite: "replace" | "add" | "accumulate" = "replace";
  #pseudoElement: string | null = null;
  _keyframes: Keyframe[] = [];
  // The copy constructor's KeyframeEffect source, or a target element.
  constructor(
    target: Idl.Element | Idl.KeyframeEffect | null,
    keyframes?: object | null,
    options?: number | Idl.KeyframeEffectOptions,
  ) {
    super(ILLEGAL);
    if (target instanceof KsKeyframeEffect) {
      this.#target = target.#target;
      this.#composite = target.#composite;
      this.#pseudoElement = target.#pseudoElement;
      this._keyframes = target._keyframes.map((f) => ({ ...f, props: new Map(f.props) }));
      this._timing = { ...target._timing };
      return;
    }
    if (target !== null && !isTargetElement(target)) {
      throw new TypeError(
        "Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.",
      );
    }
    this.#target = target;
    this._keyframes = processKeyframes(keyframes);
    if (typeof options === "number") {
      applyTiming(this._timing, { duration: options });
    } else if (options !== undefined && options !== null) {
      applyTiming(this._timing, options);
      const composite = typeof options === "object" ? options.composite : undefined;
      if (composite !== undefined)
        this.#composite = enumValue(
          composite,
          ["replace", "add", "accumulate"] as const,
          "CompositeOperation",
        );
      const pseudoElement = typeof options === "object" ? options.pseudoElement : undefined;
      if (pseudoElement !== undefined && pseudoElement !== null) {
        this.#pseudoElement = normalizePseudoElement(pseudoElement);
      }
    }
  }
  get target(): Idl.Element | null {
    return this.#target;
  }
  set target(value: Idl.Element | null) {
    if (value !== null && nodeIdOf(value) === 0)
      throw new TypeError("target must be an Element or null.");
    this.#target = value;
    this._changed();
  }
  // Limitation: the Rust side attaches script animations to an element's own animation set,
  // never to its ::before/::after sets, so a pseudo-element target does not draw yet.
  get pseudoElement(): string | null {
    return this.#pseudoElement;
  }
  set pseudoElement(value: string | null) {
    const pseudo = normalizePseudoElement(value);
    if (pseudo === this.#pseudoElement) return;
    this.#pseudoElement = pseudo;
    this._changed();
  }
  get composite(): "replace" | "add" | "accumulate" {
    return this.#composite;
  }
  // Limitation: add and accumulate composite as replace. Stylo samples each effect into
  // one map, last writer wins, with no underlying value to add to.
  set composite(value: "replace" | "add" | "accumulate") {
    this.#composite = enumValue(
      value,
      ["replace", "add", "accumulate"] as const,
      "CompositeOperation",
    );
  }
  getKeyframes(): object[] {
    return this._keyframes.map((f) => {
      const out: Record<string, unknown> = {
        offset: f.offset,
        computedOffset: f.computedOffset,
        easing: f.easing,
        composite: f.composite,
      };
      for (const [key, value] of f.props) out[key] = value;
      return out;
    });
  }
  setKeyframes(keyframes: object | null): void {
    this._keyframes = processKeyframes(keyframes);
    this._changed();
  }
}

export class KsAnimationPlaybackEvent extends KsEvent {
  readonly #currentTime: number | null;
  readonly #timelineTime: number | null;
  constructor(
    type: string,
    init?: ({ currentTime?: number | null; timelineTime?: number | null } & Idl.EventInit) | null,
  ) {
    super(type, init);
    this.#currentTime = init?.currentTime ?? null;
    this.#timelineTime = init?.timelineTime ?? null;
  }
  get currentTime(): number | null {
    return this.#currentTime;
  }
  get timelineTime(): number | null {
    return this.#timelineTime;
  }
}

type ListenerEntry = { callback: Idl.EventListener | null; once: boolean; handler?: string };

let nextAnimationId = 1;
// Animations a page started but no longer references keep playing (they stay relevant),
// so the document holds them until they cancel, or finish without filling.
const relevantAnimations = new Set<KsAnimation>();
const released =
  typeof FinalizationRegistry === "function"
    ? new FinalizationRegistry<number>((id) => {
        try {
          dom.waapiRemove(id);
        } catch {
          /* handle gone */
        }
      })
    : null;

type PendingTask = "none" | "play" | "pause";

export class KsAnimation implements Idl.Animation {
  readonly _ksId = nextAnimationId++;
  #id = "";
  #effect: KsAnimationEffect | null = null;
  #timeline: KsAnimationTimeline | null;
  #startTime: number | null = null;
  #holdTime: number | null = null;
  #rate = 1;
  #previousCurrentTime: number | null = null;
  #ready!: Promise<KsAnimation>;
  #finished!: Promise<KsAnimation>;
  #resolveFinished!: (a: KsAnimation) => void;
  #rejectFinished!: (e: unknown) => void;
  #finishedSettled = false;
  #finishTimer = 0;
  // The pending play/pause task (web-animations-1 §4.4.12). A new task replaces the old one:
  // the generation bump makes the superseded frame callback a no-op.
  #pendingTask: PendingTask = "none";
  #pendingPlaybackRate: number | null = null;
  #readySettled = true;
  #resolveReady!: (a: KsAnimation) => void;
  #rejectReady!: (e: unknown) => void;
  #pendingGeneration = 0;
  #listeners = new Map<string, ListenerEntry[]>();
  #handlers = new Map<string, Idl.EventHandlerNonNull>();
  #pushedEffect = false;
  #effectStale = false;

  constructor(effect: KsAnimationEffect | null = null, timeline?: KsAnimationTimeline | null) {
    this.#timeline = timeline === undefined ? getDocumentTimeline() : timeline;
    this.#ready = Promise.resolve(this);
    this.#newFinishedPromise();
    if (effect) this.effect = effect;
    released?.register(this, this._ksId);
  }

  get id(): string {
    return this.#id;
  }
  set id(value: string) {
    this.#id = String(value);
  }
  get effect(): KsAnimationEffect | null {
    return this.#effect;
  }
  set effect(value: KsAnimationEffect | null) {
    if (value === this.#effect) return;
    if (value !== null && !(value instanceof KsAnimationEffect))
      throw new TypeError("effect must be an AnimationEffect or null.");
    if (this.#effect) this.#effect._animation = null;
    if (value?._animation) value._animation.effect = null;
    this.#effect = value;
    if (value) value._animation = this;
    this._effectChanged();
  }
  get timeline(): KsAnimationTimeline | null {
    return this.#timeline;
  }
  set timeline(value: KsAnimationTimeline | null) {
    const previous = this.currentTime;
    this.#timeline = value;
    if (previous !== null) this.#silentlySetCurrentTime(previous);
    // A play() issued without a timeline could not schedule its task; attaching one starts it.
    if (value !== null && this.#pendingTask !== "none") {
      this.#schedulePendingTask(this.#pendingTask);
    }
    this.#updateFinishedState(false, false);
  }
  get startTime(): number | null {
    return this.#startTime;
  }
  set startTime(value: number | null) {
    const time = value === null ? null : finiteDouble(value, "startTime");
    const timelineTime = this.#timeline?.currentTime ?? null;
    if (timelineTime === null && time !== null) this.#holdTime = null;
    const previous = this.currentTime;
    // Setting a start time completes any pending play or pause task synchronously.
    this.#abortPendingTask();
    this.#startTime = time;
    if (time !== null) this.#holdTime = this.#rate !== 0 ? null : previous;
    else this.#holdTime = previous;
    this.#updateFinishedState(true, false);
  }
  get currentTime(): number | null {
    if (this.#holdTime !== null) return this.#holdTime;
    const timelineTime = this.#timeline?.currentTime ?? null;
    if (timelineTime === null || this.#startTime === null) return null;
    return (timelineTime - this.#startTime) * this.#rate;
  }
  set currentTime(value: number | null) {
    if (value === null) {
      if (this.currentTime !== null) throw new TypeError("currentTime cannot be set to null.");
      return;
    }
    const time = finiteDouble(value, "currentTime");
    // Seeking a pause-pending animation completes the pause before the seek is applied.
    if (this.#pendingTask === "pause") this.#commitPendingTask();
    this.#silentlySetCurrentTime(time);
    this.#updateFinishedState(true, false);
  }
  get playbackRate(): number {
    return this.#rate;
  }
  set playbackRate(value: number) {
    const previous = this.currentTime;
    this.#rate = finiteDouble(value, "playbackRate");
    this.#pendingPlaybackRate = null;
    if (previous !== null) this.#silentlySetCurrentTime(previous);
    this.#updateFinishedState(true, false);
  }
  get playState(): "idle" | "running" | "paused" | "finished" {
    const rate = this.#pendingPlaybackRate ?? this.#rate;
    const current = this.currentTime;
    const pendingPlay = this.#pendingTask === "play";
    if (current === null && this.#startTime === null && this.#pendingTask === "none") return "idle";
    if (this.#pendingTask === "pause") return "paused";
    if (this.#startTime === null && !pendingPlay) return "paused";
    const end = this.#effect?._endTime() ?? 0;
    if (current !== null && ((rate > 0 && current >= end) || (rate < 0 && current <= 0)))
      return "finished";
    return "running";
  }
  get replaceState(): "active" {
    return "active";
  }
  get pending(): boolean {
    return this.#pendingTask !== "none";
  }
  get ready(): Promise<KsAnimation> {
    return this.#ready;
  }
  get finished(): Promise<KsAnimation> {
    return this.#finished;
  }
  get onfinish(): Idl.EventHandler {
    return this.#handler("finish");
  }
  set onfinish(v: Idl.EventHandler) {
    this.#setHandler("finish", v);
  }
  get oncancel(): Idl.EventHandler {
    return this.#handler("cancel");
  }
  set oncancel(v: Idl.EventHandler) {
    this.#setHandler("cancel", v);
  }
  get onremove(): Idl.EventHandler {
    return this.#handler("remove");
  }
  set onremove(v: Idl.EventHandler) {
    this.#setHandler("remove", v);
  }

  play(): void {
    const rate = this.#pendingPlaybackRate ?? this.#rate;
    // Aborting a pause keeps the ready promise (and the start time) it was created with.
    if (this.#pendingTask === "pause") {
      this.#holdTime = this.currentTime;
      this.#pendingTask = "none";
      ++this.#pendingGeneration;
      this.#applyPendingPlaybackRate();
    }
    const end = this.#effect?._endTime() ?? 0;
    const current = this.currentTime;
    let seek: number | null = null;
    if (rate > 0 && (current === null || current < 0 || current >= end)) seek = 0;
    else if (rate < 0 && (current === null || current <= 0 || current > end)) {
      if (end === Infinity)
        throw domException(
          "Cannot play reversed Animation with infinite target effect end.",
          "InvalidStateError",
        );
      seek = end;
    } else if (rate === 0 && current === null) seek = 0;
    if (seek !== null) {
      this.#holdTime = seek;
      this.#startTime = null;
    }
    relevantAnimations.add(this);
    if (this.#holdTime !== null && this.#timeline !== null) this.#schedulePendingTask("play");
    this.#updateFinishedState(false, false);
  }
  pause(): void {
    if (this.playState === "paused" && this.#pendingTask === "none") return;
    let current = this.currentTime;
    if (current === null) {
      if (this.#rate >= 0) current = 0;
      else {
        const end = this.#effect?._endTime() ?? 0;
        if (end === Infinity)
          throw domException(
            "Cannot pause reversed Animation with infinite target effect end.",
            "InvalidStateError",
          );
        current = end;
      }
    }
    this.#holdTime = current;
    relevantAnimations.add(this);
    this.#schedulePendingTask("pause");
    this.#updateFinishedState(false, false);
  }
  finish(): void {
    this.#applyPendingPlaybackRate();
    const end = this.#effect?._endTime() ?? 0;
    if (this.#rate === 0 || (this.#rate > 0 && end === Infinity)) {
      throw domException(
        "Cannot finish Animation with a playbackRate of 0 or an infinite target effect end.",
        "InvalidStateError",
      );
    }
    const limit = this.#rate > 0 ? end : 0;
    this.#abortPendingTask();
    const now = this.#timeline?.currentTime ?? null;
    this.#holdTime = limit;
    if (this.#startTime === null && now !== null) {
      this.#startTime = now - limit / this.#rate;
      this.#holdTime = null;
    }
    this.#updateFinishedState(true, true);
  }
  cancel(): void {
    if (this.playState !== "idle" || this.#pendingTask !== "none") {
      this.#rejectReadyPromise();
      if (!this.#finishedSettled) {
        this.#rejectFinished(domException("The user aborted a request.", "AbortError"));
      }
      this.#newFinishedPromise();
      const timelineTime = this.#timeline?.currentTime ?? null;
      scheduleTask(() => this.#fire("cancel", null, timelineTime), 0);
    }
    this.#pendingTask = "none";
    this.#pendingPlaybackRate = null;
    ++this.#pendingGeneration;
    ++this.#finishTimer;
    this.#holdTime = null;
    this.#startTime = null;
    this.#previousCurrentTime = null;
    relevantAnimations.delete(this);
    this.#sync();
  }
  reverse(): void {
    if (this.#timeline === null)
      throw domException("Cannot reverse an Animation with no timeline.", "InvalidStateError");
    const rate = this.#pendingPlaybackRate ?? this.#rate;
    const end = this.#effect?._endTime() ?? 0;
    const current = this.currentTime;
    if (current === null && end === Infinity && rate > 0)
      throw domException(
        "Cannot reverse an Animation with an infinite target effect end.",
        "InvalidStateError",
      );
    const previousPending = this.#pendingPlaybackRate;
    const previousHold = this.#holdTime;
    const previousStart = this.#startTime;
    if (rate !== 0) this.#pendingPlaybackRate = -rate;
    if (current !== null) this.#holdTime = current;
    try {
      this.play();
    } catch (error) {
      this.#pendingPlaybackRate = previousPending;
      this.#holdTime = previousHold;
      this.#startTime = previousStart;
      throw error;
    }
  }
  updatePlaybackRate(rate: number): void {
    const value = finiteDouble(rate, "playbackRate");
    const previous = this.playState;
    this.#pendingPlaybackRate = value;
    // A pending pause is not a settled pause: its rate must wait for the pause to complete.
    const settled =
      previous === "idle" ||
      (previous === "paused" && this.#pendingTask !== "pause") ||
      previous === "finished" ||
      this.#timeline === null ||
      this.currentTime === null;
    if (settled) {
      this.#applyPendingPlaybackRate();
      if (previous === "finished") this.#updateFinishedState(false, false);
      return;
    }
    this.#schedulePendingTask("play");
  }
  persist(): void {}
  commitStyles(): void {
    const effect = this.#effect;
    if (!(effect instanceof KsKeyframeEffect) || !effect.target) return;
    const style: unknown = Reflect.get(effect.target, "style");
    if (!isStyleDeclaration(style)) return;
    const computed = ksGlobal.getComputedStyle(effect.target);
    const names = new Set(
      effect._keyframes.flatMap((f) => [...f.props.keys()].map((k) => cssPropertyName(k) ?? "")),
    );
    for (const name of names) if (name) style.setProperty(name, computed.getPropertyValue(name));
  }

  addEventListener(
    type: string,
    callback: Idl.EventListener | null,
    options?: boolean | Idl.AddEventListenerOptions,
  ): void {
    if (callback === null || callback === undefined) return;
    const list = this.#listeners.get(type) ?? [];
    if (list.some((l) => l.callback === callback && !l.handler)) return;
    list.push({ callback, once: typeof options === "object" && !!options?.once });
    this.#listeners.set(type, list);
  }
  removeEventListener(type: string, callback: Idl.EventListener | null): void {
    const list = this.#listeners.get(type);
    const at = list?.findIndex((l) => l.callback === callback && !l.handler) ?? -1;
    if (list && at >= 0) list.splice(at, 1);
  }
  dispatchEvent(event: Idl.Event): boolean {
    if (!isEventListenerAllowed()) return true;
    const list = this.#listeners.get(event.type);
    setEventTarget(event, this);
    setEventCurrentTarget(event, this);
    for (const entry of list ? list.slice() : []) {
      if (entry.once) this.removeEventListener(event.type, entry.callback);
      const cb = entry.handler ? this.#handlers.get(entry.handler) : entry.callback;
      try {
        if (typeof cb === "function") cb.call(this, event);
        else if (typeof cb === "object" && cb !== null) {
          const handleEvent = cb.handleEvent;
          if (typeof handleEvent === "function") Reflect.apply(handleEvent, cb, [event]);
        }
      } catch (err) {
        try {
          console.error("[kitesurf] animation listener threw:", err);
        } catch {
          /* console clobbered */
        }
      }
    }
    setEventCurrentTarget(event, null);
    return !event.defaultPrevented;
  }

  #handler(type: string): Idl.EventHandler {
    return this.#handlers.get(type) ?? null;
  }

  #setHandler(type: string, value: unknown): void {
    const fn = isEventHandler(value) ? value : null;
    const list = this.#listeners.get(type) ?? [];
    const at = list.findIndex((l) => l.handler === type);
    if (fn === null) {
      this.#handlers.delete(type);
      if (at >= 0) list.splice(at, 1);
    } else {
      this.#handlers.set(type, fn);
      if (at < 0) list.push({ callback: null, once: false, handler: type });
    }
    this.#listeners.set(type, list);
  }

  #fire(type: string, currentTime: number | null, timelineTime: number | null): void {
    this.dispatchEvent(new KsAnimationPlaybackEvent(type, { currentTime, timelineTime }));
  }

  #newFinishedPromise(): void {
    this.#finishedSettled = false;
    this.#finished = new Promise<KsAnimation>((resolve, reject) => {
      this.#resolveFinished = resolve;
      this.#rejectFinished = reject;
    });
    // cancel() rejects the finished promise; an unobserved rejection must not surface.
    this.#finished.catch(() => {});
  }

  // web-animations-1 §4.4.12: a pending task owns a fresh ready promise, and a second task
  // requested before the first settles reuses that same promise rather than replacing it.
  #ensurePendingReadyPromise(): void {
    if (!this.#readySettled) return;
    this.#readySettled = false;
    this.#ready = new Promise<KsAnimation>((resolve, reject) => {
      this.#resolveReady = resolve;
      this.#rejectReady = reject;
    });
    this.#ready.catch(() => {});
  }

  #resolveReadyPromise(): void {
    if (this.#readySettled) return;
    this.#readySettled = true;
    this.#resolveReady(this);
  }

  #rejectReadyPromise(): void {
    if (this.#readySettled) return;
    this.#readySettled = true;
    this.#rejectReady(domException("The user aborted a request.", "AbortError"));
    this.#ready = Promise.resolve(this);
  }

  // Cancels a pending play or pause task: its frame callback becomes a no-op and the ready
  // promise it was waiting on resolves now.
  #abortPendingTask(): void {
    if (this.#pendingTask === "none") return;
    this.#pendingTask = "none";
    ++this.#pendingGeneration;
    this.#resolveReadyPromise();
  }

  #schedulePendingTask(kind: PendingTask): void {
    this.#pendingTask = kind;
    this.#ensurePendingReadyPromise();
    const generation = ++this.#pendingGeneration;
    const run = () => {
      if (generation !== this.#pendingGeneration || this.#pendingTask !== kind) return;
      this.#commitPendingTask();
    };
    const raf = ksGlobal.requestAnimationFrame;
    if (typeof raf === "function") raf.call(ksGlobal, run);
    else scheduleTask(run, 0);
  }

  // web-animations-1 §4.4.13: the task's frame arrives. Resolve the start/hold time, apply
  // the pending playback rate, and settle the ready promise.
  #commitPendingTask(): void {
    const kind = this.#pendingTask;
    this.#pendingTask = "none";
    this.#applyPendingPlaybackRate();
    const now = this.#timeline?.currentTime ?? null;
    if (kind === "play") {
      if (this.#holdTime !== null && now !== null) {
        this.#startTime = this.#rate === 0 ? now : now - this.#holdTime / this.#rate;
        if (this.#rate !== 0) this.#holdTime = null;
      }
    } else if (kind === "pause") {
      if (this.#holdTime === null && this.#startTime !== null && now !== null) {
        this.#holdTime = (now - this.#startTime) * this.#rate;
      }
      this.#startTime = null;
    }
    this.#resolveReadyPromise();
    this.#updateFinishedState(false, false);
  }

  // web-animations-1 §4.4.10: switching rates adjusts the start time so the current time
  // does not jump. A zero rate freezes the current time in the hold time instead.
  #applyPendingPlaybackRate(): void {
    const pending = this.#pendingPlaybackRate;
    if (pending === null) return;
    const current = this.currentTime;
    const now = this.#timeline?.currentTime ?? null;
    this.#rate = pending;
    this.#pendingPlaybackRate = null;
    if (this.#startTime === null || current === null) return;
    if (pending === 0) {
      this.#holdTime = current;
    } else if (now !== null) {
      this.#startTime = now - current / pending;
    }
  }

  #silentlySetCurrentTime(seek: number): void {
    const now = this.#timeline?.currentTime ?? null;
    if (this.#holdTime !== null || this.#startTime === null || now === null || this.#rate === 0) {
      this.#holdTime = seek;
    } else {
      this.#startTime = now - seek / this.#rate;
    }
    if (now === null) this.#startTime = null;
    this.#previousCurrentTime = null;
  }

  // web-animations-1 §4.4.14. A natural finish freezes current time at the end via the hold
  // time; the timer stands in for the per-frame update a browser would run to notice it.
  #updateFinishedState(didSeek: boolean, synchronously: boolean): void {
    const end = this.#effect?._endTime() ?? 0;
    let unconstrained = this.currentTime;
    if (!didSeek && this.#holdTime !== null && this.#startTime !== null) {
      const now = this.#timeline?.currentTime ?? null;
      unconstrained = now === null ? null : (now - this.#startTime) * this.#rate;
    }
    if (unconstrained !== null && this.#startTime !== null) {
      if (this.#rate > 0 && unconstrained >= end) {
        this.#holdTime = didSeek ? unconstrained : Math.max(this.#previousCurrentTime ?? end, end);
      } else if (this.#rate < 0 && unconstrained <= 0) {
        this.#holdTime = didSeek ? unconstrained : Math.min(this.#previousCurrentTime ?? 0, 0);
      } else if (this.#rate !== 0 && this.#timeline?.currentTime != null) {
        if (didSeek && this.#holdTime !== null) {
          this.#startTime = this.#timeline.currentTime - this.#holdTime / this.#rate;
        }
        this.#holdTime = null;
      }
    }
    this.#previousCurrentTime = this.currentTime;
    const finished = this.playState === "finished";
    if (finished && !this.#finishedSettled) {
      const notify = () => {
        if (this.playState !== "finished" || this.#finishedSettled) return;
        this.#finishedSettled = true;
        this.#resolveFinished(this);
        const current = this.currentTime;
        const timelineTime = this.#timeline?.currentTime ?? null;
        scheduleTask(() => this.#fire("finish", current, timelineTime), 0);
        this.#sync();
      };
      if (synchronously) notify();
      else queueMicrotask(notify);
    } else if (!finished && this.#finishedSettled) {
      this.#newFinishedPromise();
    }
    this.#armFinishTimer();
    this.#sync();
  }

  #armFinishTimer(): void {
    const generation = ++this.#finishTimer;
    if (this.playState !== "running") return;
    const current = this.currentTime ?? 0;
    const end = this.#effect?._endTime() ?? 0;
    const remaining = this.#rate > 0 ? (end - current) / this.#rate : current / -this.#rate;
    if (!Number.isFinite(remaining)) return;
    scheduleTask(
      () => {
        if (generation === this.#finishTimer) this.#updateFinishedState(false, false);
      },
      Math.max(0, Math.ceil(remaining)),
    );
  }

  _effectChanged(): void {
    this.#effectStale = true;
    this.#updateFinishedState(false, false);
  }

  // Mirrors this animation into Rust: the effect while it can draw, the playback always.
  // A finished animation that doesn't fill forwards draws nothing, so it lets go.
  #sync(): void {
    const effect = this.#effect;
    const state = this.playState;
    const fill = effect?._timing.fill;
    const fills = fill === "forwards" || fill === "both";
    const draws =
      effect instanceof KsKeyframeEffect &&
      !!effect.target &&
      state !== "idle" &&
      (state !== "finished" || fills || this.#rate < 0);
    try {
      if (!draws) {
        if (this.#pushedEffect) dom.waapiRemove(this._ksId);
        this.#pushedEffect = false;
        this.#effectStale = false;
        if (state === "finished" && !fills) relevantAnimations.delete(this);
      } else {
        if (!this.#pushedEffect || this.#effectStale) {
          const t = effect._timing;
          dom.waapiSetEffect(
            this._ksId,
            nodeIdOf(effect.target),
            keyframesJson(effect._keyframes),
            new Float64Array(timingArray(t)),
            t.easing,
          );
          this.#pushedEffect = true;
          this.#effectStale = false;
        }
        const origin = this.#timeline?._originEpoch;
        const start =
          this.#startTime !== null && origin !== undefined ? origin + this.#startTime : undefined;
        dom.waapiSetPlayback(this._ksId, start, this.#holdTime ?? undefined, this.#rate);
      }
    } catch {
      /* the handle is gone with its navigate */
    }
    bumpMutationSeq("style");
  }
}

export function animateElement(
  element: Idl.Element,
  keyframes: object | null,
  options?: number | Idl.KeyframeAnimationOptions,
): KsAnimation {
  const effect = new KsKeyframeEffect(element, keyframes, options);
  const animation = new KsAnimation(effect, getDocumentTimeline());
  if (options !== null && typeof options === "object") {
    const id = options.id;
    if (id !== undefined) animation.id = String(id);
  }
  animation.play();
  return animation;
}

// getAnimations(): live animations whose effect targets `root`, or with `subtree` any
// element inside it, in composite order (creation order, as ids are minted).
export function animationsFor(root: unknown, subtree: boolean): KsAnimation[] {
  const out: KsAnimation[] = [];
  for (const animation of relevantAnimations) {
    if (isRelevantInRoot(animation, root, subtree)) out.push(animation);
  }
  return out.sort((a, b) => a._ksId - b._ksId);
}

// The relevance filter `getAnimations()` applies: which effects draw, and where they draw.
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

function isRelevantInRoot(animation: KsAnimation, root: unknown, subtree: boolean): boolean {
  return isAnimationRelevant(animation) && matchesRoot(root, subtree, targetOf(animation));
}

// CSS Animations 2 / CSS Transitions 2: the CSSAnimation and CSSTransition interfaces. No
// producer materializes them yet, so they stay interfaces and no instance can be created.

const CSS_ANIMATION_TOKEN = Symbol("kitesurf.css-animation");
const CSS_TRANSITION_TOKEN = Symbol("kitesurf.css-transition");

/** CSS Animations 2 `CSSAnimation`, an Animation carrying the `@keyframes` name. */
export class KsCSSAnimation extends KsAnimation {
  // No producer materializes one yet, so no page path constructs it; the token keeps the
  // super call unreachable.
  constructor(token?: unknown) {
    if (token !== CSS_ANIMATION_TOKEN) throw new TypeError("Illegal constructor");
    super();
  }
  get animationName(): string {
    throw new TypeError("Illegal invocation");
  }
}

/** CSS Transitions 2 `CSSTransition`, an Animation carrying the transitioned property. */
export class KsCSSTransition extends KsAnimation {
  constructor(token?: unknown) {
    if (token !== CSS_TRANSITION_TOKEN) throw new TypeError("Illegal constructor");
    super();
  }
  get transitionProperty(): string {
    throw new TypeError("Illegal invocation");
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
