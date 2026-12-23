// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Media-element playback state, queued volumechange/ratechange tasks, WebIDL
// range checks, and text-track change events, behind one idempotent installer.

import { KsEvent } from "./events/event.js";
import type { Element } from "./element/element.js";
import {
  HTMLMediaElement,
  MediaError,
  TimeRanges,
  createMediaError,
  createTimeRanges,
} from "./element/media.js";
import { ksGlobalByKey } from "./state.js";

// event_volumechange.html sets muted and volume four times in one turn and
// expects four events, so the cap only stops unbounded timer growth.
const MAX_PENDING_MEDIA_TASKS = 256;
const MAX_PENDING_TRACK_CHANGES = 256;
const MAX_TIME_RANGES = 1024;

const MEDIA_ERROR_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["MEDIA_ERR_ABORTED", 1],
  ["MEDIA_ERR_NETWORK", 2],
  ["MEDIA_ERR_DECODE", 3],
  ["MEDIA_ERR_SRC_NOT_SUPPORTED", 4],
];

interface MediaPlaybackState {
  volume: number;
  // null follows the muted content attribute; a boolean is the script override.
  mutedOverride: boolean | null;
  playbackRate: number;
  defaultPlaybackRate: number;
  currentTime: number;
  preservesPitch: boolean;
  error: MediaError | null;
  loadGeneration: number;
  pendingTimers: Set<ReturnType<typeof setTimeout>>;
}

export interface TextTrackConstructorLike {
  readonly prototype: object;
}

export interface TextTrackListConstructorLike {
  readonly prototype: object;
}

export interface VTTCueFragmentLike {
  readonly textContent: string | null;
}

export interface VTTCueInstanceLike {
  startTime: number;
  endTime: number;
  text: string;
  position: number | "auto";
  size: number;
  getCueAsHTML(): VTTCueFragmentLike;
}

export interface VTTCueConstructorLike {
  new (startTime: number, endTime: number, text: string): VTTCueInstanceLike;
  readonly prototype: object;
}

export interface MediaPlaybackCompatTargets {
  readonly HTMLMediaElement?: typeof HTMLMediaElement;
  readonly TimeRanges?: typeof TimeRanges;
  readonly MediaError?: typeof MediaError;
  readonly TextTrack?: TextTrackConstructorLike;
  readonly TextTrackList?: TextTrackListConstructorLike;
  readonly VTTCue?: VTTCueConstructorLike;
  readonly globalTarget?: Record<string, unknown>;
}

export interface MediaPlaybackCompatResult {
  readonly VTTCue: VTTCueConstructorLike;
}

const mediaStates = new WeakMap<object, MediaPlaybackState>();

function mediaStateOf(media: object): MediaPlaybackState {
  let state = mediaStates.get(media);
  if (state === undefined) {
    state = {
      volume: 1,
      mutedOverride: null,
      playbackRate: 1,
      defaultPlaybackRate: 1,
      currentTime: 0,
      preservesPitch: true,
      error: null,
      loadGeneration: 0,
      pendingTimers: new Set(),
    };
    mediaStates.set(media, state);
  }
  return state;
}

// WebIDL double conversion: Symbol and BigInt are not numbers, and NaN or an
// infinity is not a finite double.
function toNumber(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("The value is not a number.");
  }
  return Number(value);
}

function toFiniteDouble(value: unknown, member: string): number {
  const number = toNumber(value);
  if (!Number.isFinite(number)) {
    throw new TypeError(`The '${member}' value must be a finite number.`);
  }
  return number;
}

// endTime is an unrestricted double: +Infinity is valid, NaN and -Infinity are not.
function toUnrestrictedDouble(value: unknown, member: string): number {
  const number = toNumber(value);
  if (Number.isNaN(number) || number === -Infinity) {
    throw new TypeError(`The '${member}' value must not be NaN or negative Infinity.`);
  }
  return number;
}

function normalizeZero(value: number): number {
  return value === 0 ? 0 : value;
}

// Legacy WPT checks both the name and the numeric INDEX_SIZE_ERR code.
function indexSizeError(message: string): DOMException {
  const error = new DOMException(message, "IndexSizeError");
  if (error.code !== 1) {
    Object.defineProperty(error, "code", {
      value: 1,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  return error;
}

function checkReceiver(prototype: object, receiver: unknown): void {
  if (receiver === null || receiver === undefined || !prototype.isPrototypeOf(receiver)) {
    throw new TypeError("Illegal invocation");
  }
}

function isObject(value: unknown): value is object {
  return typeof value === "object" && value !== null;
}

function isConstructor(value: unknown): value is { readonly prototype: object } {
  if (typeof value !== "function") return false;
  const prototype: unknown = Reflect.get(value, "prototype");
  return isObject(prototype);
}

function isVTTCueConstructor(value: unknown): value is VTTCueConstructorLike {
  return isConstructor(value);
}

function queueMediaTask(media: HTMLMediaElement, state: MediaPlaybackState, type: string): void {
  if (state.pendingTimers.size >= MAX_PENDING_MEDIA_TASKS) return;
  const generation = state.loadGeneration;
  const handle = setTimeout(() => {
    state.pendingTimers.delete(handle);
    if (state.loadGeneration !== generation) return;
    try {
      media.dispatchEvent(new KsEvent(type, { bubbles: false, cancelable: false }));
    } catch {}
  }, 0);
  state.pendingTimers.add(handle);
}

function cancelPendingMediaTasks(state: MediaPlaybackState): void {
  state.loadGeneration++;
  for (const handle of state.pendingTimers) clearTimeout(handle);
  state.pendingTimers.clear();
}

function mutedValueOf(media: HTMLMediaElement, state: MediaPlaybackState): boolean {
  return state.mutedOverride !== null ? state.mutedOverride : media.hasAttribute("muted");
}

interface MediaAccessors {
  get(this: HTMLMediaElement): unknown;
  set?(this: HTMLMediaElement, value: unknown): void;
}

function setFunctionName(fn: Function, name: string): void {
  Object.defineProperty(fn, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

function defineMediaAccessor(prototype: object, name: string, accessors: MediaAccessors): void {
  setFunctionName(accessors.get, `get ${name}`);
  if (accessors.set !== undefined) setFunctionName(accessors.set, `set ${name}`);
  Object.defineProperty(prototype, name, {
    configurable: true,
    enumerable: true,
    get: accessors.get,
    set: accessors.set,
  });
}

function ensureBooleanReflection(prototype: object, property: string, attribute: string): void {
  if (Object.getOwnPropertyDescriptor(prototype, property) !== undefined) return;
  Object.defineProperty(prototype, property, {
    configurable: true,
    enumerable: true,
    get(this: Element): boolean {
      return this.hasAttribute(attribute);
    },
    set(this: Element, value: unknown): void {
      if (value) this.setAttribute(attribute, "");
      else this.removeAttribute(attribute);
    },
  });
}

function ensureCrossOriginReflection(prototype: object): void {
  if (Object.getOwnPropertyDescriptor(prototype, "crossOrigin") !== undefined) return;
  Object.defineProperty(prototype, "crossOrigin", {
    configurable: true,
    enumerable: true,
    get(this: Element): string | null {
      const value = this.getAttribute("crossorigin");
      if (value === null) return null;
      return String(value).toLowerCase() === "use-credentials" ? "use-credentials" : "anonymous";
    },
    set(this: Element, value: unknown): void {
      if (value === null || value === undefined) {
        this.removeAttribute("crossorigin");
        return;
      }
      this.setAttribute("crossorigin", String(value));
    },
  });
}

const installedMediaPrototypes = new WeakSet<object>();

function installMediaPrototype(mediaCtor: typeof HTMLMediaElement): void {
  const prototype = mediaCtor.prototype;
  if (installedMediaPrototypes.has(prototype)) return;
  installedMediaPrototypes.add(prototype);

  ensureBooleanReflection(prototype, "autoplay", "autoplay");
  ensureBooleanReflection(prototype, "loop", "loop");
  ensureBooleanReflection(prototype, "controls", "controls");
  ensureBooleanReflection(prototype, "defaultMuted", "muted");
  ensureCrossOriginReflection(prototype);

  defineMediaAccessor(prototype, "muted", {
    get(this: HTMLMediaElement): boolean {
      checkReceiver(prototype, this);
      return mutedValueOf(this, mediaStateOf(this));
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      const state = mediaStateOf(this);
      const previous = mutedValueOf(this, state);
      const next = Boolean(value);
      // The override latches even when the value is unchanged: after the first
      // assignment the muted attribute stops affecting the property.
      state.mutedOverride = next;
      if (next !== previous) queueMediaTask(this, state, "volumechange");
    },
  });

  defineMediaAccessor(prototype, "volume", {
    get(this: HTMLMediaElement): number {
      checkReceiver(prototype, this);
      return mediaStateOf(this).volume;
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      const number = toFiniteDouble(value, "volume");
      if (number < 0 || number > 1) {
        throw indexSizeError(
          "Failed to set the 'volume' property on 'HTMLMediaElement': The volume provided (" +
            number +
            ") is outside the range [0, 1].",
        );
      }
      const state = mediaStateOf(this);
      const next = normalizeZero(number);
      if (next === state.volume) return;
      state.volume = next;
      queueMediaTask(this, state, "volumechange");
    },
  });

  defineMediaAccessor(prototype, "playbackRate", {
    get(this: HTMLMediaElement): number {
      checkReceiver(prototype, this);
      return mediaStateOf(this).playbackRate;
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      const state = mediaStateOf(this);
      const next = normalizeZero(toFiniteDouble(value, "playbackRate"));
      if (next === state.playbackRate) return;
      state.playbackRate = next;
      queueMediaTask(this, state, "ratechange");
    },
  });

  defineMediaAccessor(prototype, "defaultPlaybackRate", {
    get(this: HTMLMediaElement): number {
      checkReceiver(prototype, this);
      return mediaStateOf(this).defaultPlaybackRate;
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      const state = mediaStateOf(this);
      const next = normalizeZero(toFiniteDouble(value, "defaultPlaybackRate"));
      if (next === state.defaultPlaybackRate) return;
      state.defaultPlaybackRate = next;
      queueMediaTask(this, state, "ratechange");
    },
  });

  defineMediaAccessor(prototype, "currentTime", {
    get(this: HTMLMediaElement): number {
      checkReceiver(prototype, this);
      return mediaStateOf(this).currentTime;
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      // HAVE_NOTHING still stores the default playback start position.
      const state = mediaStateOf(this);
      state.currentTime = normalizeZero(toFiniteDouble(value, "currentTime"));
    },
  });

  defineMediaAccessor(prototype, "preservesPitch", {
    get(this: HTMLMediaElement): boolean {
      checkReceiver(prototype, this);
      return mediaStateOf(this).preservesPitch;
    },
    set(this: HTMLMediaElement, value: unknown): void {
      checkReceiver(prototype, this);
      mediaStateOf(this).preservesPitch = Boolean(value);
    },
  });

  defineMediaAccessor(prototype, "error", {
    get(this: HTMLMediaElement): MediaError | null {
      checkReceiver(prototype, this);
      return mediaStateOf(this).error;
    },
  });

  const originalLoad: unknown = Reflect.get(prototype, "load");
  if (typeof originalLoad !== "function") return;
  const wrappedLoad = function (this: HTMLMediaElement): void {
    checkReceiver(prototype, this);
    const state = mediaStateOf(this);
    cancelPendingMediaTasks(state);
    state.error = null;
    // Load algorithm step 11: playbackRate returns to defaultPlaybackRate.
    if (state.playbackRate !== state.defaultPlaybackRate) {
      state.playbackRate = state.defaultPlaybackRate;
    }
    Reflect.apply(originalLoad, this, []);
  };
  Object.defineProperty(prototype, "load", {
    value: wrappedLoad,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  setFunctionName(wrappedLoad, "load");
}

export function setMediaError(
  media: HTMLMediaElement,
  code: number | null,
  message?: string,
): void {
  const state = mediaStateOf(media);
  state.error = code === null ? null : createValidatedMediaError(code, message);
}

export function cancelPendingMediaTasksFor(media: HTMLMediaElement): void {
  const state = mediaStates.get(media);
  if (state !== undefined) cancelPendingMediaTasks(state);
}

export function createValidatedMediaError(code: number, message = ""): MediaError {
  if (!Number.isInteger(code)) {
    throw new TypeError("createValidatedMediaError: code must be an integer.");
  }
  return createMediaError(code, message);
}

const installedTimeRangesPrototypes = new WeakSet<object>();

function patchTimeRangesCompat(timeRangesCtor: typeof TimeRanges): void {
  const prototype = timeRangesCtor.prototype;
  if (installedTimeRangesPrototypes.has(prototype)) return;
  installedTimeRangesPrototypes.add(prototype);
  for (const name of ["start", "end"] as const) {
    const original: unknown = Reflect.get(prototype, name);
    if (typeof original !== "function") continue;
    const wrapped = function (this: TimeRanges, index: unknown): number {
      checkReceiver(prototype, this);
      if (arguments.length < 1) {
        throw new TypeError(
          `Failed to execute '${name}' on 'TimeRanges': 1 argument required, but only 0 present.`,
        );
      }
      if (typeof index === "bigint" || typeof index === "symbol") {
        throw new TypeError(
          `Failed to execute '${name}' on 'TimeRanges': the index is not a number.`,
        );
      }
      // WebIDL unsigned long: -1 wraps to 4294967295, which is out of range here.
      const position = Number(index) >>> 0;
      const length: unknown = Reflect.get(this, "length");
      if (typeof length !== "number" || position >= length) {
        throw indexSizeError("Index out of range");
      }
      const result: unknown = Reflect.apply(original, this, [position]);
      return typeof result === "number" ? result : Number(result);
    };
    Object.defineProperty(prototype, name, {
      value: wrapped,
      writable: true,
      enumerable: true,
      configurable: true,
    });
    setFunctionName(wrapped, name);
  }
}

interface NormalizedTimeRange {
  readonly start: number;
  readonly end: number;
}

function normalizedTimeRange(range: readonly [number, number], index: number): NormalizedTimeRange {
  const start = toFiniteDouble(range[0], `ranges[${index}][0]`);
  const end = toFiniteDouble(range[1], `ranges[${index}][1]`);
  if (start > end) {
    throw new TypeError(`createNormalizedTimeRanges: range ${index} starts after it ends.`);
  }
  return { start, end };
}

export function createNormalizedTimeRanges(
  ranges: readonly (readonly [number, number])[],
): TimeRanges {
  if (ranges.length > MAX_TIME_RANGES) {
    throw new RangeError(`createNormalizedTimeRanges: at most ${MAX_TIME_RANGES} ranges.`);
  }
  const sorted = ranges.map(normalizedTimeRange).sort((a, b) => a.start - b.start);
  const merged: Array<[number, number]> = [];
  for (const range of sorted) {
    const last = merged[merged.length - 1];
    if (last !== undefined && range.start <= last[1]) {
      if (range.end > last[1]) last[1] = range.end;
      continue;
    }
    merged.push([range.start, range.end]);
  }
  return createTimeRanges(merged);
}

const installedMediaErrorConstructors = new WeakSet<object>();

function defineConstant(target: object, name: string, value: number): void {
  if (Object.getOwnPropertyDescriptor(target, name) !== undefined) return;
  Object.defineProperty(target, name, {
    value,
    writable: false,
    enumerable: true,
    configurable: false,
  });
}

function ensureMediaErrorConstants(mediaErrorCtor: typeof MediaError): void {
  const prototype = mediaErrorCtor.prototype;
  if (installedMediaErrorConstructors.has(prototype)) return;
  installedMediaErrorConstructors.add(prototype);
  for (const [name, value] of MEDIA_ERROR_CONSTANTS) {
    defineConstant(mediaErrorCtor, name, value);
    defineConstant(prototype, name, value);
  }
  for (const name of ["code", "message"]) {
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    if (!descriptor) continue;
    const original = descriptor.get;
    if (typeof original !== "function") continue;
    const wrappedGet = function (this: MediaError): unknown {
      checkReceiver(prototype, this);
      return Reflect.apply(original, this, []);
    };
    setFunctionName(wrappedGet, `get ${name}`);
    Object.defineProperty(prototype, name, {
      configurable: true,
      enumerable: descriptor.enumerable ?? true,
      get: wrappedGet,
    });
  }
}

const trackOwnerLists = new WeakMap<object, object>();

function registerTrackOwnership(list: unknown, track: unknown): void {
  if (!isObject(list) || !isObject(track)) return;
  trackOwnerLists.set(track, list);
}

function registerListTracks(list: unknown): void {
  if (!isObject(list)) return;
  const length: unknown = Reflect.get(list, "length");
  if (typeof length !== "number") return;
  for (let index = 0; index < length; index++) {
    registerTrackOwnership(list, Reflect.get(list, index));
  }
}

const pendingTrackChanges = new WeakMap<object, Set<ReturnType<typeof setTimeout>>>();

function queueTrackChange(list: object): void {
  let pending = pendingTrackChanges.get(list);
  if (pending === undefined) {
    pending = new Set();
    pendingTrackChanges.set(list, pending);
  }
  if (pending.size >= MAX_PENDING_TRACK_CHANGES) return;
  const handle = setTimeout(() => {
    pending.delete(handle);
    const dispatch: unknown = Reflect.get(list, "dispatchEvent");
    if (typeof dispatch !== "function") return;
    try {
      Reflect.apply(dispatch, list, [new KsEvent("change", { bubbles: false, cancelable: false })]);
    } catch {}
  }, 0);
  pending.add(handle);
}

const installedTextTrackModePrototypes = new WeakSet<object>();

function installTextTrackMode(
  textTrackCtor: TextTrackConstructorLike,
  textTrackListCtor: TextTrackListConstructorLike | undefined,
): void {
  const prototype = textTrackCtor.prototype;
  if (installedTextTrackModePrototypes.has(prototype)) return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "mode");
  const originalSet = descriptor?.set;
  if (!descriptor || typeof originalSet !== "function") return;
  installedTextTrackModePrototypes.add(prototype);
  const originalGet = descriptor.get;
  const wrappedSet = function (this: object, value: unknown): void {
    const previous: unknown =
      typeof originalGet === "function" ? Reflect.apply(originalGet, this, []) : undefined;
    Reflect.apply(originalSet, this, [value]);
    const next: unknown =
      typeof originalGet === "function" ? Reflect.apply(originalGet, this, []) : undefined;
    if (next === previous) return;
    const owner = trackOwnerLists.get(this);
    if (owner === undefined) return;
    if (textTrackListCtor !== undefined && !textTrackListCtor.prototype.isPrototypeOf(owner)) {
      return;
    }
    queueTrackChange(owner);
  };
  Object.defineProperty(prototype, "mode", {
    configurable: true,
    enumerable: descriptor.enumerable ?? true,
    get: originalGet,
    set: wrappedSet,
  });
  setFunctionName(wrappedSet, "set mode");
}

const installedMediaTextTrackPrototypes = new WeakSet<object>();

function installMediaTextTrackMembers(mediaCtor: typeof HTMLMediaElement): void {
  const prototype = mediaCtor.prototype;
  if (installedMediaTextTrackPrototypes.has(prototype)) return;
  installedMediaTextTrackPrototypes.add(prototype);

  const textTracksDescriptor = Object.getOwnPropertyDescriptor(prototype, "textTracks");
  const originalTextTracks = textTracksDescriptor?.get;
  if (textTracksDescriptor && typeof originalTextTracks === "function") {
    const wrappedTextTracks = function (this: HTMLMediaElement): unknown {
      checkReceiver(prototype, this);
      const list: unknown = Reflect.apply(originalTextTracks, this, []);
      registerListTracks(list);
      return list;
    };
    setFunctionName(wrappedTextTracks, "get textTracks");
    Object.defineProperty(prototype, "textTracks", {
      configurable: true,
      enumerable: textTracksDescriptor.enumerable ?? true,
      get: wrappedTextTracks,
    });
  }

  const addTextTrackDescriptor = Object.getOwnPropertyDescriptor(prototype, "addTextTrack");
  const originalAddTextTrack = addTextTrackDescriptor?.value;
  if (typeof originalAddTextTrack !== "function") return;
  const wrappedAddTextTrack = function (
    this: HTMLMediaElement,
    kind: string,
    label?: string | null,
    language?: string | null,
  ): unknown {
    checkReceiver(prototype, this);
    const track: unknown = Reflect.apply(originalAddTextTrack, this, [kind, label, language]);
    registerListTracks(Reflect.get(this, "textTracks"));
    return track;
  };
  Object.defineProperty(wrappedAddTextTrack, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  setFunctionName(wrappedAddTextTrack, "addTextTrack");
  Object.defineProperty(prototype, "addTextTrack", {
    value: wrappedAddTextTrack,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

const compatVttCueByBase = new WeakMap<object, VTTCueConstructorLike>();
const compatVttCueProxies = new WeakSet<object>();

function defaultVTTCueConstructor(): VTTCueConstructorLike {
  const value: unknown = ksGlobalByKey.VTTCue;
  if (!isVTTCueConstructor(value)) {
    throw new TypeError("createCompatVTTCue: no VTTCue constructor is available.");
  }
  return value;
}

export function createCompatVTTCue(BaseVTTCue?: VTTCueConstructorLike): VTTCueConstructorLike {
  const base = BaseVTTCue ?? defaultVTTCueConstructor();
  if (compatVttCueProxies.has(base)) return base;
  const existing = compatVttCueByBase.get(base);
  if (existing !== undefined) return existing;
  const compat: VTTCueConstructorLike = new Proxy(base, {
    construct(target, args): VTTCueInstanceLike {
      if (args.length < 3) {
        throw new TypeError(
          `Failed to construct 'VTTCue': 3 arguments required, but only ${args.length} present.`,
        );
      }
      const startTime = toFiniteDouble(args[0], "startTime");
      const endTime = toUnrestrictedDouble(args[1], "endTime");
      return new target(startTime, endTime, String(args[2]));
    },
  });
  compatVttCueByBase.set(base, compat);
  compatVttCueProxies.add(compat);
  Object.defineProperty(base.prototype, "constructor", {
    value: compat,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  return compat;
}

function resolveTextTrackTarget(
  value: TextTrackConstructorLike | undefined,
): TextTrackConstructorLike | undefined {
  if (value !== undefined) return value;
  const global: unknown = ksGlobalByKey.TextTrack;
  return isConstructor(global) ? global : undefined;
}

function resolveTextTrackListTarget(
  value: TextTrackListConstructorLike | undefined,
): TextTrackListConstructorLike | undefined {
  if (value !== undefined) return value;
  const global: unknown = ksGlobalByKey.TextTrackList;
  return isConstructor(global) ? global : undefined;
}

function resolveVTTCueTarget(value: VTTCueConstructorLike | undefined): VTTCueConstructorLike {
  if (value !== undefined) return value;
  return defaultVTTCueConstructor();
}

export function installMediaPlaybackCompat(
  targets: MediaPlaybackCompatTargets = {},
): MediaPlaybackCompatResult {
  const mediaCtor = targets.HTMLMediaElement ?? HTMLMediaElement;
  installMediaPrototype(mediaCtor);
  patchTimeRangesCompat(targets.TimeRanges ?? TimeRanges);
  ensureMediaErrorConstants(targets.MediaError ?? MediaError);

  const textTrackCtor = resolveTextTrackTarget(targets.TextTrack);
  if (textTrackCtor !== undefined) {
    installTextTrackMode(textTrackCtor, resolveTextTrackListTarget(targets.TextTrackList));
  }
  installMediaTextTrackMembers(mediaCtor);

  const vttCue = createCompatVTTCue(resolveVTTCueTarget(targets.VTTCue));
  if (targets.globalTarget !== undefined) targets.globalTarget.VTTCue = vttCue;
  return { VTTCue: vttCue };
}
