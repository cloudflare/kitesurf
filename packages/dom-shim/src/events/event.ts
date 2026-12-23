// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines Event classes and stores the private state used during dispatch.

import type * as Idl from "../idl/types.generated.js";
import { KsDataTransfer } from "../file-input.js";
import { __ks_trustedFlags, __ks_isTrustedGetter } from "../trust.js";
import { finalizeInterface, idlInterfaceMeta, type IdlInterfaceName } from "../webidl.js";
import { dom, shadowRootModes } from "../state.js";
import { MAX_SHADOW_ROOT_HOPS } from "../constants.js";
import { sphericalToTilt, tiltToSpherical } from "./pointer-angles.js";

export const EMPTY_ROOT_CHAIN: ReadonlySet<number> = new Set<number>();

// The shadow roots enclosing a node, from the innermost out, including a root node itself.
export function rootChainOf(nodeId: number): Set<number> {
  const chain = new Set<number>();
  if (nodeId == null || nodeId < 0) return chain;
  let cur = nodeId;
  let safety = 0;
  while (safety++ < MAX_SHADOW_ROOT_HOPS) {
    let rootId = -1;
    try {
      rootId = dom.shadowHostId(cur) >= 0 ? cur : dom.containingShadowRootId(cur);
    } catch {}
    if (rootId < 0) break;
    chain.add(rootId);
    let host = -1;
    try {
      host = dom.shadowHostId(rootId);
    } catch {}
    if (host < 0) break;
    cur = host;
  }
  return chain;
}

export interface EventState {
  type: string;
  bubbles: boolean;
  cancelable: boolean;
  composed: boolean;
  readonly timeStamp: number;
  target: Idl.EventTarget | null;
  currentTarget: Idl.EventTarget | null;
  relatedTarget: Idl.EventTarget | null;
  eventPhase: number;
  stopPropagation: boolean;
  stopImmediatePropagation: boolean;
  canceled: boolean;
  inPassiveListener: boolean;
  initialized: boolean;
  dispatched: boolean;
  // Snapshot of the dispatch path: invocation target plus the shadow roots enclosing it.
  path: Array<{ target: Idl.EventTarget; rootChain: ReadonlySet<number> }> | null;
  // Shadow roots visible to the listener currently running, for composedPath().
  currentRootChain: ReadonlySet<number> | null;
}

let stateOf!: (event: object) => EventState | undefined;

function maybeEventState(event: unknown): EventState | undefined {
  return typeof event === "object" && event !== null ? stateOf(event) : undefined;
}

export function eventState(event: unknown): EventState {
  const state = maybeEventState(event);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

export function isEventDefaultPrevented(event: object): boolean {
  return maybeEventState(event)?.canceled === true;
}

export function isEventInPassiveListener(event: object): boolean {
  return maybeEventState(event)?.inPassiveListener === true;
}

export function setEventInPassiveListener(event: object, passive: boolean): void {
  const state = maybeEventState(event);
  if (state) state.inPassiveListener = passive;
}

export function setEventTarget(event: object, value: Idl.EventTarget | null | undefined): void {
  if (event) eventState(event).target = value ?? null;
}
export function setEventCurrentTarget(
  event: object,
  value: Idl.EventTarget | null | undefined,
): void {
  if (event) eventState(event).currentTarget = value ?? null;
}

function domString(value: unknown, fallback: string): string {
  return value === undefined ? fallback : String(value);
}
function eventTypeString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}
function nullableDomString(value: unknown): string | null {
  return value === undefined || value === null ? null : String(value);
}
function unsignedLong(value: unknown): number {
  return value === undefined ? 0 : Number(value) >>> 0;
}

const EMPTY_INIT: object = Object.freeze({});

function requireArguments(iface: string, required: number, present: number): void {
  if (present >= required) return;
  const plural = required === 1 ? "argument" : "arguments";
  throw new TypeError(
    `Failed to construct '${iface}': ${required} ${plural} required, but only ${present} present.`,
  );
}

// WebIDL dictionary conversion: a primitive is not a dictionary and throws.
function initDictionary(init: unknown, iface: string): object {
  if (init === undefined || init === null) return EMPTY_INIT;
  if (typeof init !== "object") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
}

function initMember(init: object, member: string): unknown {
  return Reflect.get(init, member);
}

function domStringMember(init: object, member: string): string {
  const value = initMember(init, member);
  return value === undefined ? "" : String(value);
}

// The shim's Element instances carry nodeType 1, so a foreign object can be
// rejected without importing the Element class into this module.
function elementOrNull(value: unknown, iface: string, member: string): Idl.Element | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "object" || Reflect.get(value, "nodeType") !== 1) {
    throw new TypeError(`Failed to construct '${iface}': member ${member} is not of type Element.`);
  }
  return value as Idl.Element;
}

function objectOrNull(value: unknown, iface: string, member: string): object | null {
  if (value === undefined || value === null) return null;
  if (typeof value !== "object" && typeof value !== "function") {
    throw new TypeError(`Failed to construct '${iface}': member ${member} is not of type object.`);
  }
  return value;
}

// WebIDL `double` rejects the non-finite values and preserves every other one.
function doubleMember(init: object, member: string, iface: string): number {
  const value = initMember(init, member);
  if (value === undefined) return 0;
  const n = Number(value);
  if (!Number.isFinite(n)) {
    throw new TypeError(
      `Failed to construct '${iface}': Failed to read the '${member}' property from ` +
        `'${iface}Init': The provided double value is non-finite.`,
    );
  }
  return n === 0 ? 0 : n;
}

function toFiniteDouble(value: unknown, member: string, defaultValue: number): number {
  if (value === undefined) return defaultValue;
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError(`${member} is not a finite double.`);
  return n === 0 ? 0 : n;
}

const MAX_POINTER_SUB_EVENTS = 64;
const MAX_TARGET_RANGES = 64;

function pointerInit<T>(init: T, present: number): T {
  if (present < 1) {
    throw new TypeError(
      "Failed to construct 'PointerEvent': 1 argument required, but only 0 present.",
    );
  }
  if (
    init !== undefined &&
    init !== null &&
    typeof init !== "object" &&
    typeof init !== "function"
  ) {
    throw new TypeError(
      "Failed to construct 'PointerEvent': The provided value is not of type 'PointerEventInit'.",
    );
  }
  return init;
}

function inputInit<T>(init: T, present: number): T {
  if (present < 1) {
    throw new TypeError(
      "Failed to construct 'InputEvent': 1 argument required, but only 0 present.",
    );
  }
  if (
    init !== undefined &&
    init !== null &&
    typeof init !== "object" &&
    typeof init !== "function"
  ) {
    throw new TypeError(
      "Failed to construct 'InputEvent': The provided value is not of type 'InputEventInit'.",
    );
  }
  return init;
}

function toLong(value: unknown): number {
  return typeof value === "number" ? value | 0 : Number(value) | 0;
}

function pointerDouble(value: unknown, member: string, fallback: number): number {
  if (value === undefined) return fallback;
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n)) {
    throw new TypeError(
      `Failed to construct 'PointerEvent': member ${member} is a non-finite number.`,
    );
  }
  return n === 0 ? 0 : n;
}

function pointerSubEvents(value: unknown, member: string): Idl.PointerEvent[] {
  if (value === undefined) return [];
  if (value === null || typeof value !== "object" || !(Symbol.iterator in value)) {
    throw new TypeError(`Failed to construct 'PointerEvent': member ${member} is not iterable.`);
  }
  const events: Idl.PointerEvent[] = [];
  for (const item of value as Iterable<unknown>) {
    if (events.length >= MAX_POINTER_SUB_EVENTS) break;
    if (item === null || typeof item !== "object") {
      throw new TypeError(
        `Failed to construct 'PointerEvent': member ${member} contains a non-event value.`,
      );
    }
    events.push(item as Idl.PointerEvent);
  }
  return events;
}

interface StaticRangeLike {
  readonly startContainer: unknown;
  readonly startOffset: number;
  readonly endContainer: unknown;
  readonly endOffset: number;
  readonly collapsed: boolean;
}

function toStaticRangeLike(value: unknown): StaticRangeLike {
  const invalid = () =>
    new TypeError(
      "Failed to construct 'InputEvent': member targetRanges contains a non-StaticRange value.",
    );
  if (value === null || typeof value !== "object") throw invalid();
  const startContainer: unknown = Reflect.get(value, "startContainer");
  const endContainer: unknown = Reflect.get(value, "endContainer");
  const startOffset: unknown = Reflect.get(value, "startOffset");
  const endOffset: unknown = Reflect.get(value, "endOffset");
  if (startContainer === undefined || endContainer === undefined) throw invalid();
  if (
    typeof startOffset !== "number" ||
    !Number.isFinite(startOffset) ||
    typeof endOffset !== "number" ||
    !Number.isFinite(endOffset)
  ) {
    throw invalid();
  }
  return {
    startContainer,
    startOffset,
    endContainer,
    endOffset,
    collapsed: startContainer === endContainer && startOffset === endOffset,
  };
}

function toStaticRangeList(value: unknown): StaticRangeLike[] {
  if (value === null || typeof value !== "object" || !(Symbol.iterator in value)) {
    throw new TypeError("Failed to construct 'InputEvent': member targetRanges is not iterable.");
  }
  const ranges: StaticRangeLike[] = [];
  for (const item of value as Iterable<unknown>) {
    if (ranges.length >= MAX_TARGET_RANGES) break;
    ranges.push(toStaticRangeLike(item));
  }
  return ranges;
}

function inputDataTransfer(value: unknown): Idl.DataTransfer | null {
  if (value === undefined || value === null) return null;
  if (value instanceof KsDataTransfer) return value;
  throw new TypeError(
    "Failed to construct 'InputEvent': member dataTransfer is not of type 'DataTransfer'.",
  );
}

export class KsEvent implements Idl.Event {
  declare readonly isTrusted: boolean;
  #state: EventState;
  static {
    stateOf = (event) => (#state in event ? event.#state : undefined);
  }
  constructor(type: string, init?: Idl.EventInit | null) {
    if (arguments.length < 1) {
      throw new TypeError("Failed to construct 'Event': 1 argument required, but only 0 present.");
    }
    const i: Idl.EventInit = init || {};
    this.#state = {
      type: eventTypeString(type),
      bubbles: !!i.bubbles,
      cancelable: !!i.cancelable,
      composed: !!i.composed,
      timeStamp:
        typeof performance !== "undefined" && typeof performance.now === "function"
          ? performance.now()
          : Date.now(),
      target: null,
      currentTarget: null,
      relatedTarget: null,
      eventPhase: 0,
      stopPropagation: false,
      stopImmediatePropagation: false,
      canceled: false,
      inPassiveListener: false,
      initialized: true,
      dispatched: false,
      path: null,
      currentRootChain: null,
    };
    __ks_trustedFlags.set(this, false);
    Object.defineProperty(this, "isTrusted", {
      get: __ks_isTrustedGetter,
      set: undefined,
      enumerable: true,
      configurable: false,
    });
  }
  get type() {
    return this.#state.type;
  }
  get target() {
    return this.#state.target ?? null;
  }
  get srcElement() {
    return this.#state.target ?? null;
  }
  get currentTarget() {
    return this.#state.currentTarget ?? null;
  }
  get eventPhase() {
    return this.#state.eventPhase;
  }
  get bubbles() {
    return this.#state.bubbles;
  }
  get cancelable() {
    return this.#state.cancelable;
  }
  get composed() {
    return this.#state.composed;
  }
  get timeStamp() {
    return this.#state.timeStamp;
  }
  get defaultPrevented() {
    return this.#state.canceled;
  }
  get returnValue() {
    return !this.#state.canceled;
  }
  set returnValue(v: boolean) {
    if (v === false) this.preventDefault();
  }
  get cancelBubble() {
    return this.#state.stopPropagation;
  }
  set cancelBubble(v: boolean) {
    if (v) this.#state.stopPropagation = true;
  }
  initEvent(type: string, bubbles?: boolean, cancelable?: boolean) {
    if (arguments.length < 1) {
      throw new TypeError("Event.initEvent: type argument is required");
    }
    const s = this.#state;
    if (s.dispatched) return;
    s.type = eventTypeString(type);
    s.bubbles = !!bubbles;
    s.cancelable = !!cancelable;
    s.canceled = false;
    s.stopPropagation = false;
    s.stopImmediatePropagation = false;
    s.target = null;
    s.initialized = true;
  }
  composedPath() {
    // DOM §2.2: an event outside dispatch has no path, even mid-activation when the
    // snapshot is still held for the finally block that clears it.
    if (this.#state.currentTarget === null) return [];
    const full = this.#state.path ?? [];
    if (full.length === 0) return [];
    // The snapshot is fixed at dispatch start, so listeners that move nodes cannot change it.
    const visible = this.#state.currentRootChain ?? EMPTY_ROOT_CHAIN;
    return full
      .filter((entry) => {
        for (const rootId of entry.rootChain) {
          if (shadowRootModes.get(rootId) === "closed" && !visible.has(rootId)) return false;
        }
        return true;
      })
      .map((entry) => entry.target);
  }
  preventDefault() {
    const s = this.#state;
    if (s.inPassiveListener) return;
    if (s.cancelable) s.canceled = true;
  }
  stopPropagation() {
    this.#state.stopPropagation = true;
  }
  stopImmediatePropagation() {
    this.#state.stopPropagation = true;
    this.#state.stopImmediatePropagation = true;
  }
}

let submitResponseOf!: (event: object) => Promise<unknown> | undefined;
export class KsSubmitEvent extends KsEvent implements Idl.SubmitEvent {
  readonly #submitter: Idl.HTMLElement | null;
  readonly #agentInvoked: boolean;
  #response: Promise<unknown> | undefined;
  static {
    submitResponseOf = (event) => (#response in event ? event.#response : undefined);
  }
  constructor(type: string, init?: (Idl.SubmitEventInit & { agentInvoked?: boolean }) | null) {
    super(type, init);
    const i = init || {};
    this.#submitter = i.submitter === undefined ? null : i.submitter;
    this.#agentInvoked = i.agentInvoked === true;
  }
  get submitter() {
    return this.#submitter;
  }
  get agentInvoked(): boolean {
    return this.#agentInvoked;
  }
  respondWith(value: unknown): void {
    this.#response = Promise.resolve(value);
  }
}

export function submitEventResponse(event: unknown): Promise<unknown> | undefined {
  return typeof event === "object" && event !== null ? submitResponseOf(event) : undefined;
}

export class KsHashChangeEvent extends KsEvent implements Idl.HashChangeEvent {
  readonly #oldURL: string;
  readonly #newURL: string;
  constructor(type: string, init?: Idl.HashChangeEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#oldURL = typeof i.oldURL === "string" ? i.oldURL : "";
    this.#newURL = typeof i.newURL === "string" ? i.newURL : "";
  }
  get oldURL() {
    return this.#oldURL;
  }
  get newURL() {
    return this.#newURL;
  }
}

export class KsPopStateEvent extends KsEvent implements Idl.PopStateEvent {
  readonly #historyState: unknown;
  readonly #hasUAVisualTransition: boolean;
  constructor(type: string, init?: Idl.PopStateEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#historyState = i.state === undefined ? null : i.state;
    this.#hasUAVisualTransition =
      typeof i.hasUAVisualTransition === "boolean" ? i.hasUAVisualTransition : false;
  }
  get state() {
    return this.#historyState;
  }
  get hasUAVisualTransition() {
    return this.#hasUAVisualTransition;
  }
}

export class KsTransitionEvent extends KsEvent implements Idl.TransitionEvent {
  readonly #propertyName: string;
  readonly #elapsedTime: number;
  readonly #pseudoElement: string;
  constructor(type: string, init?: Idl.TransitionEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#propertyName = i.propertyName != null ? String(i.propertyName) : "";
    this.#elapsedTime = typeof i.elapsedTime === "number" ? i.elapsedTime : 0;
    this.#pseudoElement = i.pseudoElement != null ? String(i.pseudoElement) : "";
  }
  get propertyName() {
    return this.#propertyName;
  }
  get elapsedTime() {
    return this.#elapsedTime;
  }
  get pseudoElement() {
    return this.#pseudoElement;
  }
}

export class KsAnimationEvent extends KsEvent implements Idl.AnimationEvent {
  readonly #animationName: string;
  readonly #elapsedTime: number;
  readonly #pseudoElement: string;
  constructor(type: string, init?: Idl.AnimationEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#animationName = i.animationName != null ? String(i.animationName) : "";
    this.#elapsedTime = typeof i.elapsedTime === "number" ? i.elapsedTime : 0;
    this.#pseudoElement = i.pseudoElement != null ? String(i.pseudoElement) : "";
  }
  get animationName() {
    return this.#animationName;
  }
  get elapsedTime() {
    return this.#elapsedTime;
  }
  get pseudoElement() {
    return this.#pseudoElement;
  }
}

export class KsPageTransitionEvent extends KsEvent implements Idl.PageTransitionEvent {
  readonly #persisted: boolean;
  constructor(type: string, init?: Idl.PageTransitionEventInit | null) {
    super(type, init);
    requireArguments("PageTransitionEvent", 1, arguments.length);
    const dict = initDictionary(init, "PageTransitionEvent");
    this.#persisted = Boolean(Reflect.get(dict, "persisted"));
  }
  get persisted() {
    return this.#persisted;
  }
}

export class KsBeforeUnloadEvent extends KsEvent implements Idl.BeforeUnloadEvent {
  #returnValue = "";
  constructor(type: string, init?: (Idl.EventInit & { returnValue?: string }) | null) {
    super(type, init);
    const i = init || {};
    if (typeof i.returnValue === "string") this.#returnValue = i.returnValue;
  }
  // @ts-expect-error 2416
  get returnValue(): string {
    return this.#returnValue;
  }
  // @ts-expect-error 2416
  set returnValue(v: string) {
    this.#returnValue = String(v ?? "");
  }
}

const INTERNAL_CONSTRUCT = Symbol("kitesurfInternalConstruct");

function nullableDouble(value: unknown, member: string): number | null {
  if (value === undefined || value === null) return null;
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError(`${member} is not a finite double.`);
  return n === 0 ? 0 : n;
}

interface NestedDoubleMembers {
  readonly name: string;
  readonly members: readonly string[];
}

const ACCELERATION_MEMBERS: NestedDoubleMembers = {
  name: "acceleration",
  members: ["x", "y", "z"],
};
const ACCELERATION_INCLUDING_GRAVITY_MEMBERS: NestedDoubleMembers = {
  name: "accelerationIncludingGravity",
  members: ["x", "y", "z"],
};
const ROTATION_RATE_MEMBERS: NestedDoubleMembers = {
  name: "rotationRate",
  members: ["alpha", "beta", "gamma"],
};

function nestedDoubleDictionary(
  dict: object,
  spec: NestedDoubleMembers,
  iface: string,
): Record<string, number | null> | undefined {
  const raw: unknown = Reflect.get(dict, spec.name);
  if (raw === undefined) return undefined;
  if (raw !== null && typeof raw !== "object" && typeof raw !== "function") {
    throw new TypeError(
      `Failed to construct '${iface}': member ${spec.name} is not of type dictionary.`,
    );
  }
  // WebIDL turns a null dictionary value into an empty dictionary, so its members are null.
  const source: object = raw === null ? EMPTY_INIT : raw;
  const out: Record<string, number | null> = {};
  for (const member of spec.members) {
    out[member] = nullableDouble(Reflect.get(source, member), member);
  }
  return out;
}

export class KsDeviceMotionEventAcceleration implements Idl.DeviceMotionEventAcceleration {
  readonly #x: number | null;
  readonly #y: number | null;
  readonly #z: number | null;
  constructor(token: symbol, init: Record<string, number | null>) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#x = nullableDouble(init.x, "x");
    this.#y = nullableDouble(init.y, "y");
    this.#z = nullableDouble(init.z, "z");
  }
  get x() {
    return this.#x;
  }
  get y() {
    return this.#y;
  }
  get z() {
    return this.#z;
  }
}

export class KsDeviceMotionEventRotationRate implements Idl.DeviceMotionEventRotationRate {
  readonly #alpha: number | null;
  readonly #beta: number | null;
  readonly #gamma: number | null;
  constructor(token: symbol, init: Record<string, number | null>) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#alpha = nullableDouble(init.alpha, "alpha");
    this.#beta = nullableDouble(init.beta, "beta");
    this.#gamma = nullableDouble(init.gamma, "gamma");
  }
  get alpha() {
    return this.#alpha;
  }
  get beta() {
    return this.#beta;
  }
  get gamma() {
    return this.#gamma;
  }
}

export class KsDeviceMotionEvent extends KsEvent implements Idl.DeviceMotionEvent {
  // A named function expression: the IDL operation's name has to survive transpilation.
  static requestPermission = function requestPermission(): Promise<"granted"> {
    return Promise.resolve("granted");
  };
  readonly #acceleration: KsDeviceMotionEventAcceleration | null = null;
  readonly #accelerationIncludingGravity: KsDeviceMotionEventAcceleration | null = null;
  readonly #rotationRate: KsDeviceMotionEventRotationRate | null = null;
  readonly #interval: number = 0;
  constructor(type: string, init?: Idl.DeviceMotionEventInit | null) {
    super(type, init);
    requireArguments("DeviceMotionEvent", 1, arguments.length);
    const dict = initDictionary(init, "DeviceMotionEvent");
    const acceleration = nestedDoubleDictionary(dict, ACCELERATION_MEMBERS, "DeviceMotionEvent");
    if (acceleration !== undefined) {
      this.#acceleration = new KsDeviceMotionEventAcceleration(INTERNAL_CONSTRUCT, acceleration);
    }
    const includingGravity = nestedDoubleDictionary(
      dict,
      ACCELERATION_INCLUDING_GRAVITY_MEMBERS,
      "DeviceMotionEvent",
    );
    if (includingGravity !== undefined) {
      this.#accelerationIncludingGravity = new KsDeviceMotionEventAcceleration(
        INTERNAL_CONSTRUCT,
        includingGravity,
      );
    }
    const rotationRate = nestedDoubleDictionary(dict, ROTATION_RATE_MEMBERS, "DeviceMotionEvent");
    if (rotationRate !== undefined) {
      this.#rotationRate = new KsDeviceMotionEventRotationRate(INTERNAL_CONSTRUCT, rotationRate);
    }
    this.#interval = toFiniteDouble(Reflect.get(dict, "interval"), "interval", 0);
  }
  get acceleration() {
    return this.#acceleration;
  }
  get accelerationIncludingGravity() {
    return this.#accelerationIncludingGravity;
  }
  get rotationRate() {
    return this.#rotationRate;
  }
  get interval() {
    return this.#interval;
  }
}

export class KsDeviceOrientationEvent extends KsEvent implements Idl.DeviceOrientationEvent {
  static requestPermission = function requestPermission(): Promise<"granted"> {
    return Promise.resolve("granted");
  };
  readonly #alpha: number | null = null;
  readonly #beta: number | null = null;
  readonly #gamma: number | null = null;
  readonly #absolute: boolean;
  constructor(type: string, init?: Idl.DeviceOrientationEventInit | null) {
    super(type, init);
    requireArguments("DeviceOrientationEvent", 1, arguments.length);
    const dict = initDictionary(init, "DeviceOrientationEvent");
    this.#alpha = nullableDouble(Reflect.get(dict, "alpha"), "alpha");
    this.#beta = nullableDouble(Reflect.get(dict, "beta"), "beta");
    this.#gamma = nullableDouble(Reflect.get(dict, "gamma"), "gamma");
    this.#absolute = Boolean(Reflect.get(dict, "absolute"));
  }
  get alpha() {
    return this.#alpha;
  }
  get beta() {
    return this.#beta;
  }
  get gamma() {
    return this.#gamma;
  }
  get absolute() {
    return this.#absolute;
  }
}

let initPostMessage!: (event: KsMessageEvent, data: unknown) => void;
export class KsMessageEvent extends KsEvent implements Idl.MessageEvent {
  #data: unknown;
  #origin: string;
  #lastEventId: string;
  #source: Idl.MessageEventSource | null;
  #ports: readonly Idl.MessagePort[];
  static {
    initPostMessage = (event, data) => {
      event.#data = data;
      event.#ports = Object.freeze([...event.#ports]);
    };
  }
  constructor(type: string, init?: Idl.MessageEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#data = i.data === undefined ? null : i.data;
    this.#origin = i.origin ? String(i.origin) : "";
    this.#lastEventId = i.lastEventId ? String(i.lastEventId) : "";
    this.#source = i.source === undefined ? null : i.source;
    this.#ports = Array.isArray(i.ports) ? i.ports.slice() : [];
  }
  get data() {
    return this.#data;
  }
  get origin() {
    return this.#origin;
  }
  get lastEventId() {
    return this.#lastEventId;
  }
  get source() {
    return this.#source;
  }
  get ports() {
    return this.#ports;
  }
  // eslint-disable-next-line max-params -- WebIDL requires this legacy positional signature.
  initMessageEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    data?: unknown,
    origin?: string,
    lastEventId?: string,
    source?: Idl.MessageEventSource | null,
    ports?: Idl.MessagePort[],
  ) {
    if (eventState(this).dispatched) return;
    this.initEvent(type, bubbles, cancelable);
    this.#data = data === undefined ? null : data;
    this.#origin = domString(origin, "");
    this.#lastEventId = domString(lastEventId, "");
    this.#source = source ?? null;
    this.#ports = Array.isArray(ports) ? ports.slice() : [];
  }
}

export function postMessageEvent(
  data: unknown,
  origin: string,
  source: Idl.MessageEventSource | null,
  ports: Idl.MessagePort[],
): KsMessageEvent {
  const event = new KsMessageEvent("message", { data, origin, source, ports });
  initPostMessage(event, data);
  return event;
}

export class KsStorageEvent extends KsEvent implements Idl.StorageEvent {
  #key: string | null;
  #oldValue: string | null;
  #newValue: string | null;
  #url: string;
  #storageArea: Idl.Storage | null;
  constructor(type: string, init?: Idl.StorageEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#key = i.key === undefined ? null : i.key;
    this.#oldValue = i.oldValue === undefined ? null : i.oldValue;
    this.#newValue = i.newValue === undefined ? null : i.newValue;
    this.#url = i.url ? String(i.url) : "";
    this.#storageArea = i.storageArea === undefined ? null : i.storageArea;
  }
  get key() {
    return this.#key;
  }
  get oldValue() {
    return this.#oldValue;
  }
  get newValue() {
    return this.#newValue;
  }
  get url() {
    return this.#url;
  }
  get storageArea() {
    return this.#storageArea;
  }
  // eslint-disable-next-line max-params -- WebIDL requires this legacy positional signature.
  initStorageEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    key?: string | null,
    oldValue?: string | null,
    newValue?: string | null,
    url?: string,
    storageArea?: Idl.Storage | null,
  ) {
    if (eventState(this).dispatched) return;
    this.initEvent(type, bubbles, cancelable);
    this.#key = nullableDomString(key);
    this.#oldValue = nullableDomString(oldValue);
    this.#newValue = nullableDomString(newValue);
    this.#url = domString(url, "");
    this.#storageArea = storageArea ?? null;
  }
}

export class KsToolActivatedEvent extends KsEvent implements Idl.ToolActivatedEvent {
  readonly #toolName: string;
  constructor(type: string, init?: Idl.ToolActivatedEventInit | null) {
    super(type, init);
    this.#toolName = domString(init?.toolName, "");
  }
  get toolName() {
    return this.#toolName;
  }
}

export class KsToolCancelEvent extends KsEvent implements Idl.ToolCancelEvent {
  readonly #toolName: string;
  constructor(type: string, init?: Idl.ToolCancelEventInit | null) {
    super(type, init);
    this.#toolName = domString(init?.toolName, "");
  }
  get toolName() {
    return this.#toolName;
  }
}

export class KsErrorEvent extends KsEvent implements Idl.ErrorEvent {
  readonly #message: string;
  readonly #filename: string;
  readonly #lineno: number;
  readonly #colno: number;
  readonly #error: unknown;
  constructor(type: string, init?: Idl.ErrorEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#message = typeof i.message === "string" ? i.message : "";
    this.#filename = typeof i.filename === "string" ? i.filename : "";
    this.#lineno = (i.lineno as number) | 0 || 0;
    this.#colno = (i.colno as number) | 0 || 0;
    this.#error = i.error === undefined ? null : i.error;
  }
  get message() {
    return this.#message;
  }
  get filename() {
    return this.#filename;
  }
  get lineno() {
    return this.#lineno;
  }
  get colno() {
    return this.#colno;
  }
  get error() {
    return this.#error;
  }
}

export class KsPromiseRejectionEvent extends KsEvent implements Idl.PromiseRejectionEvent {
  readonly #promise: object;
  readonly #reason: unknown;
  constructor(type: string, init: Idl.PromiseRejectionEventInit) {
    const promise: unknown = init == null ? undefined : (init as { promise?: unknown }).promise;
    if (promise === null || (typeof promise !== "object" && typeof promise !== "function")) {
      throw new TypeError(
        "Failed to construct 'PromiseRejectionEvent': the init dictionary needs a promise object.",
      );
    }
    super(type, init);
    this.#promise = promise;
    this.#reason = init.reason;
  }
  get promise() {
    return this.#promise;
  }
  get reason() {
    return this.#reason;
  }
}

export class KsCustomEvent extends KsEvent implements Idl.CustomEvent {
  #detail: unknown;
  constructor(type: string, init?: Idl.CustomEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#detail = i.detail === undefined ? null : i.detail;
  }
  get detail() {
    return this.#detail;
  }
  initCustomEvent(type: string, bubbles?: boolean, cancelable?: boolean, detail?: unknown) {
    if (arguments.length < 1) {
      throw new TypeError("CustomEvent.initCustomEvent: type argument is required");
    }
    if (eventState(this).dispatched) return;
    this.initEvent(type, bubbles, cancelable);
    this.#detail = detail === undefined ? null : detail;
  }
}

let setUIEventWhich!: (event: KsUIEvent, which: number) => void;
export class KsUIEvent extends KsEvent implements Idl.UIEvent {
  readonly #sourceCapabilities: unknown;
  #view: Idl.Window | null;
  #detail: number;
  #which: number;
  static {
    setUIEventWhich = (event, which) => {
      event.#which = which;
    };
  }
  constructor(type: string, init?: (Idl.UIEventInit & { sourceCapabilities?: unknown }) | null) {
    super(type, init);
    const i = init || {};
    if (i.view != null && typeof i.view !== "object") {
      throw new TypeError("UIEvent: view must be a Window or null");
    }
    this.#view = i.view ?? null;
    this.#detail = typeof i.detail === "number" ? i.detail : 0;
    this.#sourceCapabilities = i.sourceCapabilities ?? null;
    this.#which = typeof i.which === "number" ? i.which : 0;
  }
  get sourceCapabilities(): unknown {
    return this.#sourceCapabilities;
  }
  get view() {
    return this.#view;
  }
  get detail() {
    return this.#detail;
  }
  get which() {
    return this.#which;
  }
  initUIEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    view?: Idl.Window | null,
    detail?: number,
  ) {
    if (eventState(this).dispatched) return;
    this.initEvent(type, bubbles, cancelable);
    this.#view = view ?? null;
    this.#detail = typeof detail === "number" ? detail : 0;
  }
}

interface Modifiers {
  Alt: boolean;
  Control: boolean;
  Shift: boolean;
  Meta: boolean;
  AltGraph: boolean;
  CapsLock: boolean;
}

function readModifierInit(init: Idl.EventModifierInit): Modifiers {
  return {
    Alt: !!init.altKey,
    Control: !!init.ctrlKey,
    Shift: !!init.shiftKey,
    Meta: !!init.metaKey,
    AltGraph: !!init.modifierAltGraph,
    CapsLock: !!init.modifierCapsLock,
  };
}

function modifierState(modifiers: Modifiers, name: unknown): boolean {
  switch (name) {
    case "Alt":
      return modifiers.Alt;
    case "Control":
      return modifiers.Control;
    case "Shift":
      return modifiers.Shift;
    case "Meta":
      return modifiers.Meta;
    case "AltGraph":
      return modifiers.AltGraph;
    case "CapsLock":
      return modifiers.CapsLock;
    default:
      return false;
  }
}

// The target's border box origin, or null when the target cannot report one.
function rectOrigin(target: unknown): { left: number; top: number } | null {
  if (target === null || typeof target !== "object") return null;
  if (Reflect.get(target, "nodeType") !== 1) return null;
  const getRect: unknown = Reflect.get(target, "getBoundingClientRect");
  if (typeof getRect !== "function") return null;
  const rect: unknown = Reflect.apply(getRect, target, []);
  if (rect === null || typeof rect !== "object") return null;
  const left: unknown = Reflect.get(rect, "left");
  const top: unknown = Reflect.get(rect, "top");
  if (typeof left !== "number" || typeof top !== "number") return null;
  return { left, top };
}

// CSSOM View §11.1 gives MouseEvent an offsetX/offsetY pair relative to the target's
// border box; an event that has not been dispatched reports its page coordinate.
function offsetCoordinate(event: KsMouseEvent, axis: "x" | "y"): number {
  const client = axis === "x" ? event.clientX : event.clientY;
  const page = axis === "x" ? event.pageX : event.pageY;
  if (event.target == null && event.eventPhase === 0) return page;
  const origin = rectOrigin(event.target);
  if (origin === null) return client;
  const offset = client - (axis === "x" ? origin.left : origin.top);
  return Number.isFinite(offset) ? offset : client;
}

// pageX, pageY, movementX and movementY are not MouseEventInit members
// in the pinned IDL, but PageScript's synthesized events pass them.
// movementX/movementY are Pointer Lock members.
type MouseEventShimInit = Idl.MouseEventInit & {
  pageX?: number;
  pageY?: number;
  movementX?: number;
  movementY?: number;
  pseudoTarget?: unknown;
};
export class KsMouseEvent extends KsUIEvent implements Idl.MouseEvent {
  // pseudoTarget is not in the pinned IDL. PageScript sets it after
  // hit-testing the constructed event, so it keeps a setter.
  #pseudoTarget: unknown;
  readonly #modifiers: Modifiers;
  #button: number;
  readonly #buttons: number;
  #screenX: number;
  #screenY: number;
  #clientX: number;
  #clientY: number;
  readonly #pageX: number;
  readonly #pageY: number;
  readonly #movementX: number;
  readonly #movementY: number;
  constructor(type: string, init?: MouseEventShimInit | null) {
    super(type, init);
    const i: MouseEventShimInit = init || {};
    this.#button = typeof i.button === "number" ? i.button : 0;
    this.#buttons = typeof i.buttons === "number" ? i.buttons : 0;
    this.#screenX = typeof i.screenX === "number" ? i.screenX : 0;
    this.#screenY = typeof i.screenY === "number" ? i.screenY : 0;
    this.#clientX = typeof i.clientX === "number" ? i.clientX : 0;
    this.#clientY = typeof i.clientY === "number" ? i.clientY : 0;
    this.#pageX = typeof i.pageX === "number" ? i.pageX : this.#clientX;
    this.#pageY = typeof i.pageY === "number" ? i.pageY : this.#clientY;
    this.#movementX = typeof i.movementX === "number" ? i.movementX : 0;
    this.#movementY = typeof i.movementY === "number" ? i.movementY : 0;
    this.#modifiers = readModifierInit(i);
    eventState(this).relatedTarget = i.relatedTarget == null ? null : i.relatedTarget;
    this.#pseudoTarget = i.pseudoTarget == null ? null : i.pseudoTarget;
  }
  get pseudoTarget(): unknown {
    return this.#pseudoTarget;
  }
  set pseudoTarget(value: unknown) {
    this.#pseudoTarget = value;
  }
  get screenX() {
    return this.#screenX;
  }
  get screenY() {
    return this.#screenY;
  }
  get clientX() {
    return this.#clientX;
  }
  get clientY() {
    return this.#clientY;
  }
  get x() {
    return this.#clientX;
  }
  get y() {
    return this.#clientY;
  }
  get pageX() {
    return this.#pageX;
  }
  get pageY() {
    return this.#pageY;
  }
  get offsetX(): number {
    return offsetCoordinate(this, "x");
  }
  get offsetY(): number {
    return offsetCoordinate(this, "y");
  }
  get layerX(): number {
    return this.pageX;
  }
  get layerY(): number {
    return this.pageY;
  }
  get movementX(): number {
    return this.#movementX;
  }
  get movementY(): number {
    return this.#movementY;
  }
  get button() {
    return this.#button;
  }
  get buttons() {
    return this.#buttons;
  }
  get altKey() {
    return this.#modifiers.Alt;
  }
  get ctrlKey() {
    return this.#modifiers.Control;
  }
  get shiftKey() {
    return this.#modifiers.Shift;
  }
  get metaKey() {
    return this.#modifiers.Meta;
  }
  get relatedTarget() {
    return eventState(this).relatedTarget;
  }
  getModifierState(name: string) {
    return modifierState(this.#modifiers, name);
  }
  // eslint-disable-next-line max-params -- WebIDL requires this legacy positional signature.
  initMouseEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    view?: Idl.Window | null,
    detail?: number,
    screenX?: number,
    screenY?: number,
    clientX?: number,
    clientY?: number,
    ctrlKey?: boolean,
    altKey?: boolean,
    shiftKey?: boolean,
    metaKey?: boolean,
    button?: number,
    relatedTarget?: Idl.EventTarget | null,
  ) {
    const state = eventState(this);
    if (state.dispatched) return;
    this.initUIEvent(type, bubbles, cancelable, view, detail);
    this.#screenX = typeof screenX === "number" ? screenX : 0;
    this.#screenY = typeof screenY === "number" ? screenY : 0;
    this.#clientX = typeof clientX === "number" ? clientX : 0;
    this.#clientY = typeof clientY === "number" ? clientY : 0;
    this.#modifiers.Control = !!ctrlKey;
    this.#modifiers.Alt = !!altKey;
    this.#modifiers.Shift = !!shiftKey;
    this.#modifiers.Meta = !!metaKey;
    this.#button = typeof button === "number" ? button : 0;
    state.relatedTarget = relatedTarget ?? null;
  }
}

export class KsFocusEvent extends KsUIEvent implements Idl.FocusEvent {
  constructor(type: string, init?: Idl.FocusEventInit | null) {
    super(type, init);
    const i = init || {};
    eventState(this).relatedTarget = i.relatedTarget == null ? null : i.relatedTarget;
  }
  get relatedTarget() {
    return eventState(this).relatedTarget;
  }
}

const isProtoOf = Object.prototype.isPrototypeOf;
export function exposesRelatedTarget(event: object): boolean {
  return (
    isProtoOf.call(KsMouseEvent.prototype, event) || isProtoOf.call(KsFocusEvent.prototype, event)
  );
}

export class KsDragEvent extends KsMouseEvent implements Idl.DragEvent {
  readonly #dataTransfer: Idl.DataTransfer | null = null;
  constructor(type: string, init?: (Idl.DragEventInit & MouseEventShimInit) | null) {
    super(type, init);
    const i = init || {};
    if (i.dataTransfer != null) this.#dataTransfer = i.dataTransfer;
  }
  get dataTransfer() {
    return this.#dataTransfer;
  }
}

export class KsTextEvent extends KsUIEvent implements Idl.TextEvent {
  #data: string;
  constructor(type: string, init?: (Idl.UIEventInit & { data?: string }) | null) {
    super(type, init);
    const i = init || {};
    this.#data = i.data ? String(i.data) : "";
  }
  get data() {
    return this.#data;
  }
  initTextEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    view?: Idl.Window | null,
    data?: string,
  ) {
    if (eventState(this).dispatched) return;
    this.initUIEvent(type, bubbles, cancelable, view, 0);
    this.#data = domString(data, "undefined");
  }
}

export class KsTouchEvent
  extends KsUIEvent
  implements Omit<Idl.TouchEvent, "touches" | "targetTouches" | "changedTouches">
{
  readonly #touches: Idl.Touch[];
  readonly #targetTouches: Idl.Touch[];
  readonly #changedTouches: Idl.Touch[];
  readonly #modifiers: Modifiers;
  constructor(type: string, init?: Idl.TouchEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#touches = Array.isArray(i.touches) ? i.touches.slice() : [];
    this.#targetTouches = Array.isArray(i.targetTouches) ? i.targetTouches.slice() : [];
    this.#changedTouches = Array.isArray(i.changedTouches) ? i.changedTouches.slice() : [];
    this.#modifiers = readModifierInit(i);
  }
  get touches(): Idl.Touch[] {
    return this.#touches;
  }
  get targetTouches(): Idl.Touch[] {
    return this.#targetTouches;
  }
  get changedTouches(): Idl.Touch[] {
    return this.#changedTouches;
  }
  get altKey() {
    return this.#modifiers.Alt;
  }
  get ctrlKey() {
    return this.#modifiers.Control;
  }
  get shiftKey() {
    return this.#modifiers.Shift;
  }
  get metaKey() {
    return this.#modifiers.Meta;
  }
  getModifierState(name: string) {
    return modifierState(this.#modifiers, name);
  }
}

// Click-family events are PointerEvents by spec; PageScript emits the mouse compatibility stream.
const pointerButtonsOmitted = new WeakSet<object>();

/** True when a PointerEvent init omitted `buttons`, which CDP mouse input does. */
export function pointerEventOmittedButtons(event: object): boolean {
  return pointerButtonsOmitted.has(event);
}

let pointerSubEventsOf!: (
  event: object,
) => { coalesced: readonly Idl.PointerEvent[]; predicted: readonly Idl.PointerEvent[] } | undefined;
export class KsPointerEvent extends KsMouseEvent implements Idl.PointerEvent {
  readonly #pointerId: number;
  readonly #width: number;
  readonly #height: number;
  readonly #pressure: number;
  readonly #tangentialPressure: number;
  readonly #tiltX: number;
  readonly #tiltY: number;
  readonly #twist: number;
  readonly #altitudeAngle: number;
  readonly #azimuthAngle: number;
  readonly #pointerType: string;
  readonly #isPrimary: boolean;
  readonly #persistentDeviceId: number;
  readonly #coalesced: Idl.PointerEvent[];
  readonly #predicted: Idl.PointerEvent[];
  static {
    // A private-field brand, so the retargeting hook is O(1) for every other event type.
    pointerSubEventsOf = (event) =>
      #coalesced in event
        ? { coalesced: event.#coalesced, predicted: event.#predicted }
        : undefined;
  }
  constructor(type: string, init?: (Idl.PointerEventInit & MouseEventShimInit) | null) {
    super(type, pointerInit(init, arguments.length));
    const i = init || {};
    if (i.buttons === undefined) pointerButtonsOmitted.add(this);
    this.#pointerId = toLong(i.pointerId);
    this.#width = pointerDouble(i.width, "width", 1);
    this.#height = pointerDouble(i.height, "height", 1);
    this.#pressure = pointerDouble(i.pressure, "pressure", 0);
    this.#tangentialPressure = pointerDouble(i.tangentialPressure, "tangentialPressure", 0);
    const hasTilt = i.tiltX !== undefined || i.tiltY !== undefined;
    const hasSpherical = i.altitudeAngle !== undefined || i.azimuthAngle !== undefined;
    let tiltX = 0;
    let tiltY = 0;
    let altitudeAngle = Math.PI / 2;
    let azimuthAngle = 0;
    if (hasTilt || hasSpherical) {
      tiltX = i.tiltX === undefined ? 0 : toLong(i.tiltX);
      tiltY = i.tiltY === undefined ? 0 : toLong(i.tiltY);
      altitudeAngle =
        i.altitudeAngle === undefined
          ? Math.PI / 2
          : pointerDouble(i.altitudeAngle, "altitudeAngle", Math.PI / 2);
      azimuthAngle =
        i.azimuthAngle === undefined ? 0 : pointerDouble(i.azimuthAngle, "azimuthAngle", 0);
      if (hasTilt && !hasSpherical) {
        const spherical = tiltToSpherical(tiltX, tiltY);
        altitudeAngle = spherical.altitudeAngle;
        azimuthAngle = spherical.azimuthAngle;
      } else if (hasSpherical && !hasTilt) {
        const tilt = sphericalToTilt(altitudeAngle, azimuthAngle);
        tiltX = tilt.tiltX;
        tiltY = tilt.tiltY;
      }
    }
    this.#tiltX = tiltX;
    this.#tiltY = tiltY;
    this.#altitudeAngle = altitudeAngle;
    this.#azimuthAngle = azimuthAngle;
    this.#twist = toLong(i.twist);
    const pointerType = i.pointerType;
    this.#pointerType =
      typeof pointerType === "string"
        ? pointerType
        : pointerType === undefined
          ? ""
          : String(pointerType);
    this.#isPrimary = typeof i.isPrimary === "boolean" ? i.isPrimary : Boolean(i.isPrimary);
    this.#persistentDeviceId = toLong(i.persistentDeviceId);
    this.#coalesced = pointerSubEvents(i.coalescedEvents, "coalescedEvents");
    this.#predicted = pointerSubEvents(i.predictedEvents, "predictedEvents");
  }
  get pointerId() {
    return this.#pointerId;
  }
  get width() {
    return this.#width;
  }
  get height() {
    return this.#height;
  }
  get pressure() {
    return this.#pressure;
  }
  get tangentialPressure() {
    return this.#tangentialPressure;
  }
  get tiltX() {
    return this.#tiltX;
  }
  get tiltY() {
    return this.#tiltY;
  }
  get twist() {
    return this.#twist;
  }
  get altitudeAngle() {
    return this.#altitudeAngle;
  }
  get azimuthAngle() {
    return this.#azimuthAngle;
  }
  get pointerType() {
    return this.#pointerType;
  }
  get isPrimary() {
    return this.#isPrimary;
  }
  get persistentDeviceId() {
    return this.#persistentDeviceId;
  }
  getCoalescedEvents() {
    return [...this.#coalesced];
  }
  getPredictedEvents() {
    return [...this.#predicted];
  }
}

function setSubEventTarget(subEvent: object, target: Idl.EventTarget | null): void {
  const state = maybeEventState(subEvent);
  if (state) state.target = target;
}

// DOM §2.9 retargets a PointerEvent's coalesced and predicted sub-events with their parent,
// so a listener outside a closed shadow root cannot read the inner nodes through them.
export function syncPointerSubEventTargets(event: object, target: Idl.EventTarget | null): void {
  const subEvents = pointerSubEventsOf(event);
  if (!subEvents) return;
  for (const subEvent of subEvents.coalesced) setSubEventTarget(subEvent, target);
  for (const subEvent of subEvents.predicted) setSubEventTarget(subEvent, target);
}

// finalizeInterface installs the DOM_DELTA_* constants from the IDL.
export class KsWheelEvent extends KsMouseEvent implements Idl.WheelEvent {
  readonly #deltaX: number;
  readonly #deltaY: number;
  readonly #deltaZ: number;
  readonly #deltaMode: number;
  readonly #momentum: boolean;
  constructor(type: string, init?: (Idl.WheelEventInit & MouseEventShimInit) | null) {
    super(type, init);
    const i = init || {};
    this.#deltaX = typeof i.deltaX === "number" ? i.deltaX : 0;
    this.#deltaY = typeof i.deltaY === "number" ? i.deltaY : 0;
    this.#deltaZ = typeof i.deltaZ === "number" ? i.deltaZ : 0;
    this.#deltaMode = typeof i.deltaMode === "number" ? i.deltaMode : 0;
    this.#momentum = !!i.momentum;
  }
  get deltaX() {
    return this.#deltaX;
  }
  get deltaY() {
    return this.#deltaY;
  }
  get deltaZ() {
    return this.#deltaZ;
  }
  get deltaMode() {
    return this.#deltaMode;
  }
  get momentum() {
    return this.#momentum;
  }
}

export class KsCompositionEvent extends KsUIEvent implements Idl.CompositionEvent {
  #data: string;
  constructor(type: string, init?: Idl.CompositionEventInit | null) {
    super(type, init);
    const i = init || {};
    this.#data = typeof i.data === "string" ? i.data : "";
  }
  get data() {
    return this.#data;
  }
  initCompositionEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    view?: Idl.Window | null,
    data?: string,
  ) {
    if (eventState(this).dispatched) return;
    this.initUIEvent(type, bubbles, cancelable, view, 0);
    this.#data = domString(data, "");
  }
}

export class KsInputEvent extends KsUIEvent implements Idl.InputEvent {
  readonly #data: string | null;
  readonly #isComposing: boolean;
  readonly #inputType: string;
  readonly #targetRanges: unknown[];
  readonly #dataTransfer: Idl.DataTransfer | null;
  constructor(
    type: string,
    init?:
      | (Idl.InputEventInit & {
          targetRanges?: unknown[];
          dataTransfer?: Idl.DataTransfer | null;
        })
      | null,
  ) {
    super(type, inputInit(init, arguments.length));
    const i = init || {};
    this.#data = i.data === undefined ? null : i.data === null ? null : String(i.data);
    this.#isComposing = !!i.isComposing;
    this.#inputType = typeof i.inputType === "string" ? i.inputType : "";
    this.#targetRanges = i.targetRanges === undefined ? [] : toStaticRangeList(i.targetRanges);
    this.#dataTransfer = inputDataTransfer(i.dataTransfer);
  }
  get data() {
    return this.#data;
  }
  get isComposing() {
    return this.#isComposing;
  }
  get inputType() {
    return this.#inputType;
  }
  get dataTransfer(): Idl.DataTransfer | null {
    return this.#dataTransfer;
  }
  getTargetRanges(): unknown[] {
    return [...this.#targetRanges];
  }
}

export class KsKeyboardEvent extends KsUIEvent implements Idl.KeyboardEvent {
  #key: string;
  readonly #code: string;
  #location: number;
  #repeat: boolean;
  readonly #isComposing: boolean;
  readonly #modifiers: Modifiers;
  readonly #keyCode: number;
  readonly #charCode: number;
  constructor(type: string, init?: (Idl.KeyboardEventInit & { which?: number }) | null) {
    super(type, init);
    const i = init || {};
    this.#key = typeof i.key === "string" ? i.key : "";
    this.#code = typeof i.code === "string" ? i.code : "";
    this.#location = typeof i.location === "number" ? i.location : 0;
    this.#repeat = !!i.repeat;
    this.#isComposing = !!i.isComposing;
    this.#modifiers = readModifierInit(i);
    if (typeof i.keyCode === "number") {
      this.#keyCode = i.keyCode;
    } else if (this.#key && this.#key.length === 1) {
      this.#keyCode = this.#key.toUpperCase().charCodeAt(0);
    } else {
      this.#keyCode = 0;
    }
    setUIEventWhich(this, typeof i.which === "number" ? i.which : this.#keyCode);
    if (typeof i.charCode === "number") {
      this.#charCode = i.charCode;
    } else if (type === "keypress" && this.#key && this.#key.length === 1) {
      this.#charCode = this.#key.charCodeAt(0);
    } else {
      this.#charCode = 0;
    }
  }
  get key() {
    return this.#key;
  }
  get code() {
    return this.#code;
  }
  get location() {
    return this.#location;
  }
  get repeat() {
    return this.#repeat;
  }
  get isComposing() {
    return this.#isComposing;
  }
  get altKey() {
    return this.#modifiers.Alt;
  }
  get ctrlKey() {
    return this.#modifiers.Control;
  }
  get shiftKey() {
    return this.#modifiers.Shift;
  }
  get metaKey() {
    return this.#modifiers.Meta;
  }
  get keyCode() {
    return this.#keyCode;
  }
  get charCode() {
    return this.#charCode;
  }
  getModifierState(name: string) {
    return modifierState(this.#modifiers, name);
  }
  // eslint-disable-next-line max-params -- WebIDL requires this legacy positional signature.
  initKeyboardEvent(
    type: string,
    bubbles?: boolean,
    cancelable?: boolean,
    view?: Idl.Window | null,
    key?: string,
    location?: number,
    ctrlKey?: boolean,
    altKey?: boolean,
    shiftKey?: boolean,
    metaKey?: boolean,
  ) {
    if (eventState(this).dispatched) return;
    this.initUIEvent(type, bubbles, cancelable, view, 0);
    this.#key = domString(key, "");
    this.#location = unsignedLong(location);
    this.#modifiers.Control = !!ctrlKey;
    this.#modifiers.Alt = !!altKey;
    this.#modifiers.Shift = !!shiftKey;
    this.#modifiers.Meta = !!metaKey;
  }
}

export class KsToggleEvent extends KsEvent implements Idl.ToggleEvent {
  readonly #oldState: string;
  readonly #newState: string;
  readonly #source: Idl.Element | null;

  // Arguments are checked after super() because a class with private fields
  // cannot run statements before its super() call.
  constructor(type: string, init?: Idl.ToggleEventInit | null) {
    super(type, init);
    requireArguments("ToggleEvent", 1, arguments.length);
    const dict = initDictionary(init, "ToggleEvent");
    this.#oldState = domStringMember(dict, "oldState");
    this.#newState = domStringMember(dict, "newState");
    this.#source = elementOrNull(initMember(dict, "source"), "ToggleEvent", "source");
  }

  get oldState(): string {
    return this.#oldState;
  }

  get newState(): string {
    return this.#newState;
  }

  get source(): Idl.Element | null {
    return this.#source;
  }
}

export class KsCommandEvent extends KsEvent implements Idl.CommandEvent {
  readonly #source: Idl.Element | null;
  readonly #command: string;

  constructor(type: string, init?: Idl.CommandEventInit | null) {
    super(type, init);
    requireArguments("CommandEvent", 1, arguments.length);
    const dict = initDictionary(init, "CommandEvent");
    this.#source = elementOrNull(initMember(dict, "source"), "CommandEvent", "source");
    this.#command = domStringMember(dict, "command");
  }

  get source(): Idl.Element | null {
    return this.#source;
  }

  get command(): string {
    return this.#command;
  }
}

export class KsPageSwapEvent extends KsEvent implements Idl.PageSwapEvent {
  readonly #activation: Idl.NavigationActivation | null;
  readonly #viewTransition: unknown;

  constructor(type: string, init?: Idl.PageSwapEventInit | null) {
    super(type, init);
    requireArguments("PageSwapEvent", 1, arguments.length);
    const dict = initDictionary(init, "PageSwapEvent");
    this.#activation = objectOrNull(initMember(dict, "activation"), "PageSwapEvent", "activation");
    this.#viewTransition = objectOrNull(
      initMember(dict, "viewTransition"),
      "PageSwapEvent",
      "viewTransition",
    );
  }

  get activation(): Idl.NavigationActivation | null {
    return this.#activation;
  }

  get viewTransition(): unknown {
    return this.#viewTransition;
  }
}

export class KsPageRevealEvent extends KsEvent implements Idl.PageRevealEvent {
  readonly #viewTransition: unknown;

  constructor(type: string, init?: Idl.PageRevealEventInit | null) {
    super(type, init);
    requireArguments("PageRevealEvent", 1, arguments.length);
    const dict = initDictionary(init, "PageRevealEvent");
    this.#viewTransition = objectOrNull(
      initMember(dict, "viewTransition"),
      "PageRevealEvent",
      "viewTransition",
    );
  }

  get viewTransition(): unknown {
    return this.#viewTransition;
  }
}

export class KsProgressEvent extends KsEvent implements Idl.ProgressEvent {
  readonly #lengthComputable: boolean;
  readonly #loaded: number;
  readonly #total: number;

  constructor(type: string, init?: Idl.ProgressEventInit | null) {
    super(type, init);
    requireArguments("ProgressEvent", 1, arguments.length);
    const dict = initDictionary(init, "ProgressEvent");
    this.#lengthComputable = Boolean(initMember(dict, "lengthComputable"));
    this.#loaded = doubleMember(dict, "loaded", "ProgressEvent");
    this.#total = doubleMember(dict, "total", "ProgressEvent");
  }

  get lengthComputable(): boolean {
    return this.#lengthComputable;
  }

  get loaded(): number {
    return this.#loaded;
  }

  get total(): number {
    return this.#total;
  }
}

const EVENT_IFACES: Array<[Function, IdlInterfaceName]> = [
  [KsEvent, "Event"],
  [KsCustomEvent, "CustomEvent"],
  [KsSubmitEvent, "SubmitEvent"],
  [KsHashChangeEvent, "HashChangeEvent"],
  [KsPopStateEvent, "PopStateEvent"],
  [KsPageTransitionEvent, "PageTransitionEvent"],
  [KsTransitionEvent, "TransitionEvent"],
  [KsAnimationEvent, "AnimationEvent"],
  [KsBeforeUnloadEvent, "BeforeUnloadEvent"],
  [KsDeviceMotionEvent, "DeviceMotionEvent"],
  [KsDeviceMotionEventAcceleration, "DeviceMotionEventAcceleration"],
  [KsDeviceMotionEventRotationRate, "DeviceMotionEventRotationRate"],
  [KsDeviceOrientationEvent, "DeviceOrientationEvent"],
  [KsDragEvent, "DragEvent"],
  [KsMessageEvent, "MessageEvent"],
  [KsStorageEvent, "StorageEvent"],
  [KsToolActivatedEvent, "ToolActivatedEvent"],
  [KsToolCancelEvent, "ToolCancelEvent"],
  [KsTextEvent, "TextEvent"],
  [KsTouchEvent, "TouchEvent"],
  [KsErrorEvent, "ErrorEvent"],
  [KsPromiseRejectionEvent, "PromiseRejectionEvent"],
  [KsUIEvent, "UIEvent"],
  [KsMouseEvent, "MouseEvent"],
  [KsFocusEvent, "FocusEvent"],
  [KsPointerEvent, "PointerEvent"],
  [KsWheelEvent, "WheelEvent"],
  [KsCompositionEvent, "CompositionEvent"],
  [KsInputEvent, "InputEvent"],
  [KsKeyboardEvent, "KeyboardEvent"],
  [KsToggleEvent, "ToggleEvent"],
  [KsCommandEvent, "CommandEvent"],
  [KsPageSwapEvent, "PageSwapEvent"],
  [KsPageRevealEvent, "PageRevealEvent"],
  [KsProgressEvent, "ProgressEvent"],
];
for (const [cls, name] of EVENT_IFACES) {
  finalizeInterface(cls, idlInterfaceMeta(name, { brandOps: true, brandAttrs: true }));
}

let savedCoalescedDescriptor: PropertyDescriptor | undefined;

// getCoalescedEvents is [SecureContext]; one realm can host pages with different security, so
// an insecure install deletes the method and a later secure install restores the saved one.
export function setPointerEventSecureContext(isSecureContext: boolean): void {
  const proto = KsPointerEvent.prototype;
  if (!isSecureContext) {
    if (savedCoalescedDescriptor === undefined) {
      savedCoalescedDescriptor = Object.getOwnPropertyDescriptor(proto, "getCoalescedEvents");
    }
    Reflect.deleteProperty(proto, "getCoalescedEvents");
    return;
  }
  if (savedCoalescedDescriptor !== undefined) {
    Object.defineProperty(proto, "getCoalescedEvents", savedCoalescedDescriptor);
    savedCoalescedDescriptor = undefined;
  }
}

export const DEVICE_EVENT_HANDLERS = [
  "ondevicemotion",
  "ondeviceorientation",
  "ondeviceorientationabsolute",
] as const;

export type CompatEventListener = (event: object) => void;

export interface EventTargetLike {
  addEventListener(type: string, listener: CompatEventListener, options?: unknown): void;
  removeEventListener(type: string, listener: CompatEventListener, options?: unknown): void;
}

const installedDeviceHandlerTargets = new WeakSet<object>();

/**
 * Installs ondevicemotion, ondeviceorientation and ondeviceorientationabsolute on a window.
 * They are secure-context only and behave like the other Window event handler properties.
 */
export function installDeviceEventHandlers(
  target: EventTargetLike,
  options?: { isSecureContext?: boolean },
): void {
  if (options?.isSecureContext === false) return;
  const owner: object = target;
  if (installedDeviceHandlerTargets.has(owner)) return;
  installedDeviceHandlerTargets.add(owner);
  const slots = new Map<string, { fn: Function; wrapper: CompatEventListener }>();
  for (const name of DEVICE_EVENT_HANDLERS) {
    const eventType = name.slice(2);
    Object.defineProperty(owner, name, {
      configurable: true,
      enumerable: true,
      get(this: unknown): Function | null {
        return slots.get(name)?.fn ?? null;
      },
      set(this: unknown, value: unknown): void {
        const previous = slots.get(name);
        if (previous !== undefined) {
          target.removeEventListener(eventType, previous.wrapper, false);
          slots.delete(name);
        }
        if (typeof value !== "function") return;
        const wrapper: CompatEventListener = (event: object): void => {
          const current = slots.get(name)?.fn;
          if (current !== undefined) Reflect.apply(current, owner, [event]);
        };
        slots.set(name, { fn: value, wrapper });
        target.addEventListener(eventType, wrapper, false);
      },
    });
  }
}

// BeforeUnloadEvent has no constructor from a page: the interface object throws on
// construction and has length 0.
export const KsBeforeUnloadEventInterface: typeof KsBeforeUnloadEvent = new Proxy(
  KsBeforeUnloadEvent,
  {
    construct(): object {
      throw new TypeError("Illegal constructor");
    },
    get(target, property, receiver) {
      if (property === "length") return 0;
      return Reflect.get(target, property, receiver);
    },
  },
);
