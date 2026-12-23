// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements NodeRange, CaretPosition, the Reporting API, NotRestoredReasons,
// VisibilityStateEntry, Touch/TouchList and Worklet, and links each into the
// hierarchy its IDL declares.

import type * as Idl from "./idl/types.generated.js";
import { ELEMENT_NODE } from "./constants.js";
import { DOMRect } from "./element/rect.js";
import { AbstractRangeImpl, RangeImpl, StaticRangeImpl } from "./range.js";
import {
  finalizeInterface,
  idlInterfaceMeta,
  markBrandWrapped,
  type InterfaceMeta,
} from "./webidl.js";

type InterfaceObject = Function & { readonly prototype: object };
export type LoadWorkletModule = (url: string, options?: Idl.WorkletOptions) => Promise<void>;

function isInterfaceObject(value: unknown): value is InterfaceObject {
  if (typeof value !== "function") return false;
  const proto: unknown = Reflect.get(value, "prototype");
  return proto !== null && typeof proto === "object";
}

function isIterable(value: unknown): value is Iterable<unknown> {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) return false;
  return typeof Reflect.get(value, Symbol.iterator) === "function";
}

function isEventTarget(value: unknown): value is Idl.EventTarget {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) return false;
  return typeof Reflect.get(value, "addEventListener") === "function";
}

function defineFrozen<T>(values: readonly T[]): readonly T[] {
  return Object.freeze(values.slice());
}

// NodeRange sits between AbstractRange and Range/StaticRange. It extends the
// implementation class so a Range's `super()` still reaches AbstractRange.

const NODE_RANGE_ACCESSORS = ["startContainer", "endContainer"] as const;

class NodeRangeImpl extends AbstractRangeImpl {}

/**
 * Inserts NodeRange between AbstractRange and Range/StaticRange, moving the two
 * container accessors onto the new prototype so every subclass keeps reading them.
 */
function wireNodeRangeHierarchy(
  abstractRange: InterfaceObject,
  range: InterfaceObject,
  staticRange: InterfaceObject,
): void {
  const proto = NodeRangeImpl.prototype;
  if (Object.getPrototypeOf(proto) !== abstractRange.prototype) {
    Object.setPrototypeOf(proto, abstractRange.prototype);
  }
  if (Object.getPrototypeOf(NodeRangeImpl) !== abstractRange) {
    Object.setPrototypeOf(NodeRangeImpl, abstractRange);
  }
  for (const name of NODE_RANGE_ACCESSORS) {
    if (Object.prototype.hasOwnProperty.call(proto, name)) continue;
    const descriptor = Object.getOwnPropertyDescriptor(abstractRange.prototype, name);
    const getter = descriptor?.get;
    if (typeof getter === "function") {
      // WebIDL requires each interface attribute accessor to be a distinct function object.
      Object.defineProperty(proto, name, {
        enumerable: true,
        configurable: true,
        get(this: unknown) {
          return getter.call(this);
        },
      });
    }
  }
  finalizeInterface(
    NodeRangeImpl,
    idlInterfaceMeta("NodeRange", { parent: abstractRange, brandAttrs: true }),
  );
  for (const ctor of [range, staticRange]) {
    if (Object.getPrototypeOf(ctor.prototype) !== proto) {
      Object.setPrototypeOf(ctor.prototype, proto);
    }
    if (Object.getPrototypeOf(ctor) !== NodeRangeImpl) Object.setPrototypeOf(ctor, NodeRangeImpl);
  }
}

// CaretPosition

const CARET_POSITION_TOKEN = Symbol("kitesurfCaretPosition");

type RectSource = { getBoundingClientRect(): Idl.DOMRect };

function isRectSource(value: object): value is RectSource {
  return typeof Reflect.get(value, "getBoundingClientRect") === "function";
}

function zeroWidthRectOf(source: RectSource): Idl.DOMRect | null {
  try {
    const rect = source.getBoundingClientRect();
    return new DOMRect(rect.left, rect.top, 0, rect.height);
  } catch {
    return null;
  }
}

function caretRectOf(node: object): Idl.DOMRect | null {
  if (isRectSource(node)) return zeroWidthRectOf(node);
  const parent: unknown = Reflect.get(node, "parentNode");
  if (parent === null || typeof parent !== "object") return null;
  if (Reflect.get(parent, "nodeType") !== ELEMENT_NODE || !isRectSource(parent)) return null;
  return zeroWidthRectOf(parent);
}

class CaretPositionImpl implements Idl.CaretPosition {
  readonly #offsetNode: Idl.Node;
  readonly #offset: number;
  constructor(token?: symbol, offsetNode?: Idl.Node, offset?: number) {
    if (token !== CARET_POSITION_TOKEN || !offsetNode) throw new TypeError("Illegal constructor");
    this.#offsetNode = offsetNode;
    this.#offset = (offset ?? 0) >>> 0;
  }
  get offsetNode(): Idl.Node {
    return this.#offsetNode;
  }
  get offset(): number {
    return this.#offset;
  }
  getClientRect(): Idl.DOMRect | null {
    return caretRectOf(this.#offsetNode);
  }
}

function createCaretPosition(offsetNode: Idl.Node, offset: number): CaretPositionImpl {
  return new CaretPositionImpl(CARET_POSITION_TOKEN, offsetNode, offset);
}

// Reporting API

const REPORT_BODY_TOKEN = Symbol("kitesurfReportBody");
const REPORT_TOKEN = Symbol("kitesurfReport");

const MAX_BUFFERED_REPORTS = 100;
const MAX_OBSERVER_QUEUE = 100;

const REPORT_BODY_META: InterfaceMeta = {
  name: "ReportBody",
  length: 0,
  methodLengths: { toJSON: 0 },
  brandOps: true,
};

const REPORT_META: InterfaceMeta = {
  name: "Report",
  length: 0,
  methodLengths: { toJSON: 0 },
  brandOps: true,
  brandAttrs: true,
};

const REPORTING_OBSERVER_META: InterfaceMeta = {
  name: "ReportingObserver",
  length: 1,
  methodLengths: { observe: 0, disconnect: 0, takeRecords: 0 },
  brandOps: true,
};

class ReportBodyImpl {
  readonly #fields: Record<string, unknown>;
  constructor(token?: symbol, fields?: Record<string, unknown>) {
    if (token !== REPORT_BODY_TOKEN) throw new TypeError("Illegal constructor");
    this.#fields = { ...(fields ?? {}) };
  }
  toJSON(): Record<string, unknown> {
    return { ...this.#fields };
  }
}

class ReportImpl {
  readonly #type: string;
  readonly #url: string;
  readonly #body: ReportBodyImpl | null;
  constructor(token?: symbol, type?: string, url?: string, body?: ReportBodyImpl | null) {
    if (token !== REPORT_TOKEN) throw new TypeError("Illegal constructor");
    this.#type = String(type ?? "");
    this.#url = String(url ?? "");
    this.#body = body ?? null;
  }
  get type(): string {
    return this.#type;
  }
  get url(): string {
    return this.#url;
  }
  get body(): ReportBodyImpl | null {
    return this.#body;
  }
  toJSON(): { type: string; url: string; body: Record<string, unknown> | null } {
    const body = this.#body;
    return { type: this.#type, url: this.#url, body: body ? body.toJSON() : null };
  }
}

function createReportBody(fields: Record<string, unknown>): ReportBodyImpl {
  return new ReportBodyImpl(REPORT_BODY_TOKEN, fields);
}

function createReport(type: string, url: string, body: ReportBodyImpl | null): ReportImpl {
  return new ReportImpl(REPORT_TOKEN, type, url, body);
}

export interface ReportingObserverOptions {
  types?: readonly string[];
  buffered?: boolean;
}

export type ReportingObserverCallback = (
  reports: ReportImpl[],
  observer: ReportingObserverImpl,
) => void;

interface ParsedObserverOptions {
  types: readonly string[] | null;
  buffered: boolean;
}

function parseObserverTypes(value: unknown): readonly string[] | null {
  if (value === undefined) return null;
  if (!isIterable(value)) {
    throw new TypeError(
      "Failed to construct 'ReportingObserver': member types is not an iterable object.",
    );
  }
  const types: string[] = [];
  for (const entry of value) {
    if (typeof entry !== "string") {
      throw new TypeError(
        "Failed to construct 'ReportingObserver': member types must contain only strings.",
      );
    }
    types.push(entry);
  }
  return defineFrozen(types);
}

function parseObserverOptions(options: unknown): ParsedObserverOptions {
  if (options === undefined || options === null) return { types: null, buffered: false };
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(
      "Failed to construct 'ReportingObserver': parameter 2 is not of type 'ReportingObserverOptions'.",
    );
  }
  return {
    types: parseObserverTypes(Reflect.get(options, "types")),
    buffered: Boolean(Reflect.get(options, "buffered")),
  };
}

// The buffered buffer and the observer set are per-isolate; a page that emits
// reports faster than it reads them is capped at both levels. WeakRefs allow
// dropped observers to be collected without requiring disconnect().
type ObserverEntry = { deref(): ReportingObserverImpl | undefined };
const NativeObserverWeakRef: typeof WeakRef | undefined =
  typeof WeakRef === "function" ? WeakRef : undefined;
function wrapObserverRef(observer: ReportingObserverImpl): ObserverEntry {
  return NativeObserverWeakRef ? new NativeObserverWeakRef(observer) : { deref: () => observer };
}

let bufferedReports: ReportImpl[] = [];
const reportingObservers = new Set<ObserverEntry>();
const observerEntries = new WeakMap<ReportingObserverImpl, ObserverEntry>();

class ReportingObserverImpl {
  readonly #callback: ReportingObserverCallback;
  readonly #types: readonly string[] | null;
  readonly #buffered: boolean;
  #observing = false;
  #deliveredBuffered = false;
  #deliveryScheduled = false;
  #queue: ReportImpl[] = [];

  constructor(callback: ReportingObserverCallback, options?: ReportingObserverOptions) {
    if (arguments.length < 1 || typeof callback !== "function") {
      throw new TypeError(
        "Failed to construct 'ReportingObserver': parameter 1 is not of type 'Function'.",
      );
    }
    const parsed = parseObserverOptions(options);
    this.#callback = callback;
    this.#types = parsed.types;
    this.#buffered = parsed.buffered;
  }

  observe(): void {
    let entry = observerEntries.get(this);
    if (!entry) {
      entry = wrapObserverRef(this);
      observerEntries.set(this, entry);
    }
    reportingObservers.add(entry);
    this.#observing = true;
    if (!this.#buffered || this.#deliveredBuffered) return;
    this.#deliveredBuffered = true;
    for (const report of bufferedReports) this._receive(report);
  }

  disconnect(): void {
    const entry = observerEntries.get(this);
    if (entry) reportingObservers.delete(entry);
    this.#observing = false;
    this.#deliveryScheduled = false;
  }

  takeRecords(): ReportImpl[] {
    const records = this.#queue;
    this.#queue = [];
    return records;
  }

  _receive(report: ReportImpl): void {
    if (!this.#observing) return;
    if (this.#types !== null && !this.#types.includes(report.type)) return;
    this.#queue.push(report);
    if (this.#queue.length > MAX_OBSERVER_QUEUE) {
      this.#queue.splice(0, this.#queue.length - MAX_OBSERVER_QUEUE);
    }
    this.#scheduleDelivery();
  }

  _reset(): void {
    this.#observing = false;
    this.#deliveredBuffered = false;
    this.#deliveryScheduled = false;
    this.#queue = [];
  }

  #scheduleDelivery(): void {
    if (this.#deliveryScheduled) return;
    this.#deliveryScheduled = true;
    queueMicrotask(() => this.#deliver());
  }

  // Delivery is always a microtask: queueReport never invokes the callback.
  #deliver(): void {
    this.#deliveryScheduled = false;
    if (!this.#observing) return;
    const records = this.takeRecords();
    if (records.length === 0) return;
    this.#callback(records, this);
  }
}

function queueReport(report: ReportImpl): void {
  bufferedReports.push(report);
  if (bufferedReports.length > MAX_BUFFERED_REPORTS) {
    bufferedReports.splice(0, bufferedReports.length - MAX_BUFFERED_REPORTS);
  }
  for (const entry of Array.from(reportingObservers)) {
    const observer = entry.deref();
    if (!observer) {
      reportingObservers.delete(entry);
      continue;
    }
    observer._receive(report);
  }
}

function resetReportingStateForTest(): void {
  for (const entry of reportingObservers) entry.deref()?._reset();
  reportingObservers.clear();
  bufferedReports = [];
}

// NotRestoredReasons

const NOT_RESTORED_REASON_TOKEN = Symbol("kitesurfNotRestoredReasonDetails");
const NOT_RESTORED_REASONS_TOKEN = Symbol("kitesurfNotRestoredReasons");

class NotRestoredReasonDetailsImpl {
  readonly #reason: string;
  constructor(token?: symbol, reason?: string) {
    if (token !== NOT_RESTORED_REASON_TOKEN) throw new TypeError("Illegal constructor");
    this.#reason = String(reason ?? "");
  }
  get reason(): string {
    return this.#reason;
  }
  toJSON(): { reason: string } {
    return { reason: this.#reason };
  }
}

export interface NotRestoredReasonsJSON {
  src: string | null;
  id: string | null;
  name: string | null;
  url: string | null;
  reasons: { reason: string }[] | null;
  children: NotRestoredReasonsJSON[] | null;
}

export interface NotRestoredReasonsInit {
  src?: string | null;
  id?: string | null;
  name?: string | null;
  url?: string | null;
  reasons?: readonly NotRestoredReasonDetailsImpl[] | null;
  children?: readonly NotRestoredReasonsImpl[] | null;
}

class NotRestoredReasonsImpl {
  readonly #src: string | null;
  readonly #id: string | null;
  readonly #name: string | null;
  readonly #url: string | null;
  readonly #reasons: readonly NotRestoredReasonDetailsImpl[] | null;
  readonly #children: readonly NotRestoredReasonsImpl[] | null;
  constructor(token?: symbol, init?: NotRestoredReasonsInit) {
    if (token !== NOT_RESTORED_REASONS_TOKEN) throw new TypeError("Illegal constructor");
    const source = init ?? {};
    this.#src = source.src ?? null;
    this.#id = source.id ?? null;
    this.#name = source.name ?? null;
    this.#url = source.url ?? null;
    this.#reasons = source.reasons ? defineFrozen(source.reasons) : null;
    this.#children = source.children ? defineFrozen(source.children) : null;
  }
  get src(): string | null {
    return this.#src;
  }
  get id(): string | null {
    return this.#id;
  }
  get name(): string | null {
    return this.#name;
  }
  get url(): string | null {
    return this.#url;
  }
  get reasons(): readonly NotRestoredReasonDetailsImpl[] | null {
    return this.#reasons;
  }
  get children(): readonly NotRestoredReasonsImpl[] | null {
    return this.#children;
  }
  toJSON(): NotRestoredReasonsJSON {
    const reasons = this.#reasons;
    const children = this.#children;
    return {
      src: this.#src,
      id: this.#id,
      name: this.#name,
      url: this.#url,
      reasons: reasons ? reasons.map((reason) => reason.toJSON()) : null,
      children: children ? children.map((child) => child.toJSON()) : null,
    };
  }
}

function createNotRestoredReasonDetails(reason: string): NotRestoredReasonDetailsImpl {
  return new NotRestoredReasonDetailsImpl(NOT_RESTORED_REASON_TOKEN, reason);
}

function createNotRestoredReasons(init: NotRestoredReasonsInit): NotRestoredReasonsImpl {
  return new NotRestoredReasonsImpl(NOT_RESTORED_REASONS_TOKEN, init);
}

// VisibilityStateEntry

const VISIBILITY_STATE_ENTRY_TOKEN = Symbol("kitesurfVisibilityStateEntry");

export type VisibilityState = "visible" | "hidden";

class MinimalPerformanceEntry {}

class VisibilityStateEntryImpl {
  readonly #name: VisibilityState;
  readonly #startTime: number;
  constructor(token?: symbol, name?: VisibilityState, startTime?: number) {
    if (token !== VISIBILITY_STATE_ENTRY_TOKEN) throw new TypeError("Illegal constructor");
    this.#name = name === "hidden" ? "hidden" : "visible";
    this.#startTime = typeof startTime === "number" && Number.isFinite(startTime) ? startTime : 0;
  }
  // The four PerformanceEntry members are re-declared so the IDL gap report
  // finds them as own accessors on this prototype.
  get name(): VisibilityState {
    return this.#name;
  }
  get entryType(): string {
    return "visibility-state";
  }
  get startTime(): number {
    return this.#startTime;
  }
  get duration(): number {
    return 0;
  }
}

function performanceEntryFallback(): InterfaceObject {
  const candidate: unknown = Reflect.get(globalThis, "PerformanceEntry");
  return isInterfaceObject(candidate) ? candidate : MinimalPerformanceEntry;
}

function createVisibilityStateEntryClass(
  performanceEntry?: InterfaceObject,
): typeof VisibilityStateEntryImpl {
  finalizeInterface(
    VisibilityStateEntryImpl,
    idlInterfaceMeta("VisibilityStateEntry", {
      parent: performanceEntry ?? performanceEntryFallback(),
      brandAttrs: true,
    }),
  );
  return VisibilityStateEntryImpl;
}

function createVisibilityStateEntry(
  name: VisibilityState,
  startTime: number,
): VisibilityStateEntryImpl {
  return new VisibilityStateEntryImpl(VISIBILITY_STATE_ENTRY_TOKEN, name, startTime);
}

// Touch and TouchList

const TOUCH_LIST_TOKEN = Symbol("kitesurfTouchList");

interface TouchState {
  identifier: number;
  target: Idl.EventTarget;
  screenX: number;
  screenY: number;
  clientX: number;
  clientY: number;
  pageX: number;
  pageY: number;
  radiusX: number;
  radiusY: number;
  rotationAngle: number;
  force: number;
  altitudeAngle: number;
  azimuthAngle: number;
  touchType: Idl.TouchType;
}

const touchStates = new WeakMap<object, TouchState>();

function touchStateOf(touch: object): TouchState {
  const state = touchStates.get(touch);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

function readLong(dict: object, key: string): number | undefined {
  const value: unknown = Reflect.get(dict, key);
  if (value === undefined) return undefined;
  const num = Number(value);
  return Number.isFinite(num) ? Math.trunc(num) : 0;
}

function readFinite(dict: object, key: string): number | undefined {
  const value: unknown = Reflect.get(dict, key);
  if (value === undefined) return undefined;
  const num = Number(value);
  if (!Number.isFinite(num)) {
    throw new TypeError(`Failed to construct 'Touch': member ${key} is not a finite number.`);
  }
  return num;
}

function readTouchTarget(dict: object): Idl.EventTarget {
  const value: unknown = Reflect.get(dict, "target");
  if (!isEventTarget(value)) {
    throw new TypeError("Failed to construct 'Touch': member target is not of type 'EventTarget'.");
  }
  return value;
}

function readTouchType(dict: object): Idl.TouchType {
  const value: unknown = Reflect.get(dict, "touchType");
  if (value === undefined) return "direct";
  if (value !== "direct" && value !== "stylus") {
    throw new TypeError("Failed to construct 'Touch': member touchType is not a valid enum value.");
  }
  return value;
}

class TouchImpl implements Idl.Touch {
  constructor(touchInitDict: Idl.TouchInit) {
    if (arguments.length < 1) {
      throw new TypeError("Failed to construct 'Touch': 1 argument required, but only 0 present.");
    }
    const dict: unknown = touchInitDict;
    if (dict === null || typeof dict !== "object") {
      throw new TypeError("Failed to construct 'Touch': parameter 1 is not of type 'TouchInit'.");
    }
    const identifier = readLong(dict, "identifier");
    if (identifier === undefined) {
      throw new TypeError("Failed to construct 'Touch': required member identifier is undefined.");
    }
    touchStates.set(this, {
      identifier,
      target: readTouchTarget(dict),
      screenX: readFinite(dict, "screenX") ?? 0,
      screenY: readFinite(dict, "screenY") ?? 0,
      clientX: readFinite(dict, "clientX") ?? 0,
      clientY: readFinite(dict, "clientY") ?? 0,
      pageX: readFinite(dict, "pageX") ?? 0,
      pageY: readFinite(dict, "pageY") ?? 0,
      radiusX: readFinite(dict, "radiusX") ?? 0,
      radiusY: readFinite(dict, "radiusY") ?? 0,
      rotationAngle: readFinite(dict, "rotationAngle") ?? 0,
      force: readFinite(dict, "force") ?? 0,
      altitudeAngle: readFinite(dict, "altitudeAngle") ?? 0,
      azimuthAngle: readFinite(dict, "azimuthAngle") ?? 0,
      touchType: readTouchType(dict),
    });
  }
  get identifier(): number {
    return touchStateOf(this).identifier;
  }
  get target(): Idl.EventTarget {
    return touchStateOf(this).target;
  }
  get screenX(): number {
    return touchStateOf(this).screenX;
  }
  get screenY(): number {
    return touchStateOf(this).screenY;
  }
  get clientX(): number {
    return touchStateOf(this).clientX;
  }
  get clientY(): number {
    return touchStateOf(this).clientY;
  }
  get pageX(): number {
    return touchStateOf(this).pageX;
  }
  get pageY(): number {
    return touchStateOf(this).pageY;
  }
  get radiusX(): number {
    return touchStateOf(this).radiusX;
  }
  get radiusY(): number {
    return touchStateOf(this).radiusY;
  }
  get rotationAngle(): number {
    return touchStateOf(this).rotationAngle;
  }
  get force(): number {
    return touchStateOf(this).force;
  }
  get altitudeAngle(): number {
    return touchStateOf(this).altitudeAngle;
  }
  get azimuthAngle(): number {
    return touchStateOf(this).azimuthAngle;
  }
  get touchType(): Idl.TouchType {
    return touchStateOf(this).touchType;
  }
}

const touchListStates = new WeakMap<object, readonly TouchImpl[]>();

function touchListOf(list: object): readonly TouchImpl[] {
  const items = touchListStates.get(list);
  if (!items) throw new TypeError("Illegal invocation");
  return items;
}

class TouchListImpl implements Idl.TouchList {
  readonly [index: number]: Idl.Touch | null;
  constructor(token?: symbol, touches?: readonly TouchImpl[]) {
    if (token !== TOUCH_LIST_TOKEN) throw new TypeError("Illegal constructor");
    touchListStates.set(this, defineFrozen(touches ?? []));
  }
  get length(): number {
    return touchListOf(this).length;
  }
  item(index: number): TouchImpl | null {
    const items = touchListOf(this);
    const position = index >>> 0;
    return position < items.length ? items[position] : null;
  }
  *[Symbol.iterator](): IterableIterator<TouchImpl> {
    yield* touchListOf(this);
  }
}

function arrayIndex(key: string): number | null {
  if (key.length === 0 || key.length > 10) return null;
  const index = Number(key);
  return Number.isInteger(index) && index >= 0 && String(index) === key ? index : null;
}

function createTouchList(touches: readonly TouchImpl[]): TouchListImpl {
  const list = new TouchListImpl(TOUCH_LIST_TOKEN, touches);
  const items = touchListOf(list);
  // A Proxy adds the indexed properties the WebIDL declaration exposes, and it
  // forwards the prototype getters to the list itself so brand checks still work.
  const proxy = new Proxy(list, {
    get(target, key, receiver) {
      if (typeof key === "string") {
        const index = arrayIndex(key);
        if (index !== null) return index < items.length ? items[index] : undefined;
      }
      return Reflect.get(target, key, receiver);
    },
    has(target, key) {
      if (typeof key === "string") {
        const index = arrayIndex(key);
        if (index !== null) return index < items.length;
      }
      return Reflect.has(target, key);
    },
  });
  touchListStates.set(proxy, items);
  return proxy;
}

// Worklet

const WORKLET_TOKEN = Symbol("kitesurfWorklet");

const workletHooks = new WeakMap<object, LoadWorkletModule>();
let defaultWorkletLoader: LoadWorkletModule | null = null;

function workletBaseUrl(): string | undefined {
  const location: unknown = Reflect.get(globalThis, "location");
  if (location === null || typeof location !== "object") return undefined;
  const href: unknown = Reflect.get(location, "href");
  return typeof href === "string" ? href : undefined;
}

class WorkletImpl {
  constructor(token?: symbol) {
    if (token !== WORKLET_TOKEN) throw new TypeError("Illegal constructor");
  }

  // addModule is marked brand-wrapped below so this method owns the exact
  // promise rejections the spec requires instead of the generic wrapper.
  addModule(moduleURL: string, options?: Idl.WorkletOptions): Promise<void> {
    if (!WorkletImpl.prototype.isPrototypeOf(this)) {
      return Promise.reject(new TypeError("Illegal invocation"));
    }
    // eslint-disable-next-line prefer-rest-params
    if (arguments.length < 1) {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'addModule' on 'Worklet': 1 argument required, but only 0 present.",
        ),
      );
    }
    const credentials: unknown = options == null ? undefined : Reflect.get(options, "credentials");
    if (credentials !== undefined) {
      if (credentials !== "omit" && credentials !== "same-origin" && credentials !== "include") {
        return Promise.reject(
          new TypeError(
            "Failed to execute 'addModule' on 'Worklet': member credentials is not a valid enum value.",
          ),
        );
      }
    }
    let resolved: URL;
    try {
      resolved = new URL(String(moduleURL), workletBaseUrl());
    } catch {
      return Promise.reject(new DOMException("Invalid module URL", "SyntaxError"));
    }
    const loadModule = workletHooks.get(this);
    if (loadModule) {
      try {
        return Promise.resolve(loadModule(resolved.href, options));
      } catch (error) {
        return Promise.reject(error);
      }
    }
    return Promise.reject(
      new DOMException("Worklet modules are not supported in this environment", "AbortError"),
    );
  }
}

// The wrapper finalizeInterface would add rejects on arity before this method's
// own checks run, so mark it as already wrapped.
const ADD_MODULE_DESCRIPTOR = Object.getOwnPropertyDescriptor(WorkletImpl.prototype, "addModule");
if (ADD_MODULE_DESCRIPTOR?.value) markBrandWrapped(ADD_MODULE_DESCRIPTOR.value);

function createWorklet(loadModule?: LoadWorkletModule): WorkletImpl {
  const worklet = new WorkletImpl(WORKLET_TOKEN);
  const loader = loadModule ?? defaultWorkletLoader;
  if (loader) workletHooks.set(worklet, loader);
  return worklet;
}

/** Copies Worklet's addModule onto an existing Worklet stub so it stops being a stub. */
function patchWorkletPrototype(existingWorkletCtor: InterfaceObject): typeof WorkletImpl {
  const proto = existingWorkletCtor.prototype;
  if (Object.getPrototypeOf(proto) !== WorkletImpl.prototype) {
    Object.setPrototypeOf(proto, WorkletImpl.prototype);
  }
  if (ADD_MODULE_DESCRIPTOR) Object.defineProperty(proto, "addModule", ADD_MODULE_DESCRIPTOR);
  return WorkletImpl;
}

// Installation

export interface MiscWebApiInstallTargets {
  AbstractRange?: Function & { readonly prototype: object };
  Range?: Function & { readonly prototype: object };
  StaticRange?: Function & { readonly prototype: object };
  PerformanceEntry?: Function & { readonly prototype: object };
  Worklet?: Function & { readonly prototype: object };
  loadWorkletModule?: LoadWorkletModule;
}

export function installMiscWebApiIdlGaps(targets: MiscWebApiInstallTargets = {}): {
  NodeRange: typeof NodeRangeImpl;
  CaretPosition: typeof CaretPositionImpl;
  ReportBody: typeof ReportBodyImpl;
  Report: typeof ReportImpl;
  ReportingObserver: typeof ReportingObserverImpl;
  NotRestoredReasonDetails: typeof NotRestoredReasonDetailsImpl;
  NotRestoredReasons: typeof NotRestoredReasonsImpl;
  VisibilityStateEntry: typeof VisibilityStateEntryImpl;
  Touch: typeof TouchImpl;
  TouchList: typeof TouchListImpl;
  Worklet: typeof WorkletImpl;
} {
  wireNodeRangeHierarchy(
    targets.AbstractRange ?? AbstractRangeImpl,
    targets.Range ?? RangeImpl,
    targets.StaticRange ?? StaticRangeImpl,
  );
  finalizeInterface(
    CaretPositionImpl,
    idlInterfaceMeta("CaretPosition", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(ReportBodyImpl, REPORT_BODY_META);
  finalizeInterface(ReportImpl, REPORT_META);
  finalizeInterface(ReportingObserverImpl, REPORTING_OBSERVER_META);
  finalizeInterface(
    NotRestoredReasonDetailsImpl,
    idlInterfaceMeta("NotRestoredReasonDetails", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    NotRestoredReasonsImpl,
    idlInterfaceMeta("NotRestoredReasons", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(TouchImpl, idlInterfaceMeta("Touch", { brandAttrs: true }));
  finalizeInterface(
    TouchListImpl,
    idlInterfaceMeta("TouchList", { brandOps: true, brandAttrs: true }),
  );
  createVisibilityStateEntryClass(targets.PerformanceEntry);
  finalizeInterface(
    WorkletImpl,
    idlInterfaceMeta("Worklet", { brandOps: true, promiseOps: ["addModule"] }),
  );
  if (targets.loadWorkletModule) defaultWorkletLoader = targets.loadWorkletModule;
  if (targets.Worklet) patchWorkletPrototype(targets.Worklet);

  return {
    NodeRange: NodeRangeImpl,
    CaretPosition: CaretPositionImpl,
    ReportBody: ReportBodyImpl,
    Report: ReportImpl,
    ReportingObserver: ReportingObserverImpl,
    NotRestoredReasonDetails: NotRestoredReasonDetailsImpl,
    NotRestoredReasons: NotRestoredReasonsImpl,
    VisibilityStateEntry: VisibilityStateEntryImpl,
    Touch: TouchImpl,
    TouchList: TouchListImpl,
    Worklet: WorkletImpl,
  };
}

export {
  NodeRangeImpl,
  CaretPositionImpl,
  ReportBodyImpl,
  ReportImpl,
  ReportingObserverImpl,
  NotRestoredReasonDetailsImpl,
  NotRestoredReasonsImpl,
  VisibilityStateEntryImpl,
  TouchImpl,
  TouchListImpl,
  WorkletImpl,
  createCaretPosition,
  createReportBody,
  createReport,
  queueReport,
  resetReportingStateForTest,
  createNotRestoredReasonDetails,
  createNotRestoredReasons,
  createVisibilityStateEntryClass,
  createVisibilityStateEntry,
  createTouchList,
  createWorklet,
  patchWorkletPrototype,
};
