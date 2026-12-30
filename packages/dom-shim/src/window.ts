// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Window object construction. `installWindow(document)` is a factory
// called from buildDocument body (it needs per-navigate locals) and
// returns { window (Proxy), windowObj (target), Window (proto anchor) }.
// Named-globals helpers live at module scope.

import { makeStyleDeclaration, type StyleDeclarationBackend } from "./style-declaration.js";
import { markPageProxy } from "./page-proxy-hooks.js";
import {
  ksGlobal,
  ksGlobalByKey,
  dom,
  documentImpl,
  elementFor,
  documentOpaqueOrigin,
  getCurrentUrl,
  getDocumentUrl,
  setCurrentUrl,
  getComputedStyleForAuthId,
  getComputedStyleValueForAuthId,
  getInlinePropertyValue,
  WINDOW_KEY,
  setWindowObj,
  setWindowProxy,
  windowProxy,
  windowObj as stateWindowObj,
  opts,
  pageUrl,
  readyState,
  cookieString,
  setCookieString,
} from "./state.js";
import { boundFromGlobal } from "./registries.js";
import { getDocId, HAS_NAMES } from "./mutations/attached.js";
import {
  DEFAULT_VIEWPORT_HEIGHT_CSS_PX,
  DEFAULT_VIEWPORT_WIDTH_CSS_PX,
  GET_COMPUTED_STYLE_INTERNAL,
  MAX_HISTORY_STATE_UNITS,
  MAX_SESSION_HISTORY_ENTRIES,
  MS_PER_SECOND,
  notSupported,
} from "./constants.js";
import { ksSpan } from "./otel.js";
import { decodeHistoryState, encodeHistoryState } from "./util/history-state.js";
import { cssPropCamelToKebab } from "./util/strings.js";
import { normalizeScrollArgs } from "./util/scroll-args.js";
import {
  addListener,
  removeListener,
  dispatchOnKey,
  dispatchTrustedOnKey,
  callbackRealmOf,
  tagCallbackRealm,
} from "./events/dispatch.js";
import { scrollOffset, setScrollOffset } from "./layout/scroll.js";
import { getSelection as selectionSingleton } from "./range.js";
import type { NodeBase } from "./node-base.js";
import { getInternalState } from "./internal-state.js";
import { ksInternals } from "./internals.js";
import {
  KsErrorEvent,
  KsHashChangeEvent,
  KsPopStateEvent,
  postMessageEvent,
} from "./events/event.js";
import type { HistoryEntryRecord } from "@kitesurf/jsrpc-types/shared";
import type * as Idl from "./idl/types.generated.js";
import type { DocumentImpl } from "./document.js";
import { sendUpstreamEvent } from "./internal-state.js";
import {
  GLOBAL_EVENT_HANDLERS,
  WINDOW_EVENT_HANDLERS,
  EXTRA_EVENT_HANDLERS,
} from "./event-handler-names.js";
import { nativeDate, nativeDateNow } from "./internals.js";
import { brandWrapAccessor, brandWrapOp, makeBrandCheck } from "./webidl.js";

const runtimeToString = Function.prototype.toString;

// Window URL parsing must not read URL intrinsics after page code can replace them.
const HistoryURL = URL;
const historyString = String;
const historyApply = Reflect.apply;
type HistoryUrlPart =
  | "href"
  | "origin"
  | "protocol"
  | "host"
  | "hostname"
  | "port"
  | "pathname"
  | "search"
  | "hash";
function historyUrlGetter(name: HistoryUrlPart): (this: URL) => string {
  const getter = Object.getOwnPropertyDescriptor(HistoryURL.prototype, name)?.get;
  if (typeof getter !== "function") throw new Error(`URL ${name} getter unavailable`);
  return getter;
}
function historyUrlSetter(
  name: "hash" | "pathname" | "search",
): (this: URL, value: string) => void {
  const setter = Object.getOwnPropertyDescriptor(HistoryURL.prototype, name)?.set;
  if (typeof setter !== "function") throw new Error(`URL ${name} setter unavailable`);
  return setter;
}
const historyUrlParts: Record<HistoryUrlPart, (this: URL) => string> = {
  href: historyUrlGetter("href"),
  origin: historyUrlGetter("origin"),
  protocol: historyUrlGetter("protocol"),
  host: historyUrlGetter("host"),
  hostname: historyUrlGetter("hostname"),
  port: historyUrlGetter("port"),
  pathname: historyUrlGetter("pathname"),
  search: historyUrlGetter("search"),
  hash: historyUrlGetter("hash"),
};
const historyHref = historyUrlParts.href;
const historyOrigin = historyUrlParts.origin;
const historyProtocol = historyUrlParts.protocol;
const historyHashSetter = historyUrlSetter("hash");
const historyPathnameSetter = historyUrlSetter("pathname");
const historySearchSetter = historyUrlSetter("search");
const historyToString = HistoryURL.prototype.toString;

function historyUrlText(url: URL): string {
  return historyApply(historyToString, url, []);
}

function historyUrlPart(url: URL | null, part: HistoryUrlPart): string {
  if (!url) return "";
  return historyApply(historyUrlParts[part], url, []);
}

function parseHistoryUrl(input: string, base?: string): URL | null {
  try {
    return base === undefined ? new HistoryURL(input) : new HistoryURL(input, base);
  } catch {
    return null;
  }
}

export function locUrl(): URL | null {
  return parseHistoryUrl(getCurrentUrl());
}

export function locationMutate(
  component: "hash" | "pathname" | "search" | "href",
  value: string,
  replace = false,
): void {
  if (!setCurrentUrl) return;
  const cur = locUrl();
  if (!cur) return;
  let next: URL;
  let kind: "hash" | "navigate";
  const curText = historyUrlText(cur);
  try {
    if (component === "href") {
      next = new HistoryURL(value, curText);
      const nextText = historyUrlText(next);
      const samePage = nextText.split("#")[0] === curText.split("#")[0];
      // The current URL loads again only when it has no fragment to navigate to.
      const reloads = nextText === curText && !nextText.includes("#");
      kind = samePage && !reloads ? "hash" : "navigate";
    } else {
      next = new HistoryURL(curText);
      if (component === "hash") {
        const stripped = value.startsWith("#") ? value.slice(1) : value;
        historyApply(historyHashSetter, next, [stripped]);
        // Setting the fragment that is already there does not navigate, so `:target` stays even
        // when pushState brought that fragment.
        if (historyUrlText(next) === curText) return;
        kind = "hash";
      } else if (component === "pathname") {
        historyApply(historyPathnameSetter, next, [value]);
        kind = "navigate";
      } else if (component === "search") {
        historyApply(historySearchSetter, next, [value]);
        kind = "navigate";
      } else {
        return;
      }
    }
  } catch {
    return;
  }
  const url = historyUrlText(next);
  // A document that is still loading takes no new entry unless the user acts, so a page that
  // redirects does not trap the back button. https://html.spec.whatwg.org/#location-object-navigate
  const redirects = readyState !== "complete" && !getInternalState().dispatchingUserEvent;
  const replaces = replace || redirects || url === curText;
  if (kind === "navigate") {
    if (replaces) setCurrentUrl(url, kind, "replace");
    else setCurrentUrl(url, kind);
    return;
  }
  ksInternals.enterFragment?.(url, replaces);
  setCurrentUrl(url, replaces ? "hashReplace" : "hash");
}

function fragmentOf(url: string): string | null {
  const hashAt = url.indexOf("#");
  return hashAt < 0 ? null : url.slice(hashAt + 1);
}

type LocationSurface = Pick<
  Idl.Location,
  | "href"
  | "origin"
  | "protocol"
  | "host"
  | "hostname"
  | "port"
  | "pathname"
  | "search"
  | "hash"
  | "assign"
  | "replace"
  | "reload"
  | "toString"
>;

const locationBrand = Object.create(Object.prototype);
export const location: LocationSurface = Object.create(locationBrand);
const isLocation = makeBrandCheck(locationBrand, false);

// Shared callbacks preserve getter identity across DocumentImpl instances.
export function __ks_documentImpl_location_get(): LocationSurface {
  return location;
}
export function __ks_documentImpl_location_set(v: unknown): void {
  location.href = String(v);
}

function requireUrl(method: "assign" | "replace", present: number): void {
  if (present > 0) return;
  throw new TypeError(
    `Failed to execute '${method}' on 'Location': 1 argument required, but only 0 present.`,
  );
}

const locationMethods = {
  assign(url: unknown): void {
    // eslint-disable-next-line prefer-rest-params
    requireUrl("assign", arguments.length);
    locationMutate("href", String(url));
  },
  replace(url: unknown): void {
    // eslint-disable-next-line prefer-rest-params
    requireUrl("replace", arguments.length);
    locationMutate("href", String(url), true);
  },
};

const locationDescriptors: PropertyDescriptorMap = {
  href: {
    get: () => getCurrentUrl(),
    set: (v: unknown) => locationMutate("href", String(v)),
    enumerable: true,
    configurable: false,
  },
  origin: {
    get: () => (documentOpaqueOrigin ? "null" : historyUrlPart(locUrl(), "origin")),
    enumerable: true,
    configurable: false,
  },
  protocol: {
    get: () => historyUrlPart(locUrl(), "protocol"),
    enumerable: true,
    configurable: false,
  },
  host: { get: () => historyUrlPart(locUrl(), "host"), enumerable: true, configurable: false },
  hostname: {
    get: () => historyUrlPart(locUrl(), "hostname"),
    enumerable: true,
    configurable: false,
  },
  port: { get: () => historyUrlPart(locUrl(), "port"), enumerable: true, configurable: false },
  pathname: {
    get: () => historyUrlPart(locUrl(), "pathname"),
    set: (v: unknown) => locationMutate("pathname", String(v)),
    enumerable: true,
    configurable: false,
  },
  search: {
    get: () => historyUrlPart(locUrl(), "search"),
    set: (v: unknown) => locationMutate("search", String(v)),
    enumerable: true,
    configurable: false,
  },
  hash: {
    get: () => historyUrlPart(locUrl(), "hash"),
    set: (v: unknown) => locationMutate("hash", String(v)),
    enumerable: true,
    configurable: false,
  },
  toString: {
    value: () => getCurrentUrl(),
    writable: false,
    enumerable: true,
    configurable: false,
  },
  valueOf: {
    value: Object.prototype.valueOf,
    writable: false,
    enumerable: false,
    configurable: false,
  },
  assign: {
    value: locationMethods.assign,
    writable: false,
    enumerable: true,
    configurable: false,
  },
  replace: {
    value: locationMethods.replace,
    writable: false,
    enumerable: true,
    configurable: false,
  },
  reload: {
    value: () => {
      const cur = locUrl();
      if (cur && setCurrentUrl) setCurrentUrl(cur.toString(), "navigate", "reload");
    },
    writable: false,
    enumerable: true,
    configurable: false,
  },
};
for (const [key, desc] of Object.entries(locationDescriptors)) {
  if (desc.get) desc.get = brandWrapAccessor(desc.get, "get", key, isLocation);
  if (desc.set) desc.set = brandWrapAccessor(desc.set, "set", key, isLocation);
  // valueOf is Object.prototype.valueOf, which does not brand-check its receiver.
  if (key !== "valueOf" && typeof desc.value === "function") {
    desc.value = brandWrapOp(desc.value, key, undefined, isLocation);
  }
}
Object.defineProperties(location, locationDescriptors);

Object.defineProperty(location, Symbol.toPrimitive, {
  value: undefined,
  writable: false,
  enumerable: false,
  configurable: false,
});

function isValidCookieName(s: string): boolean {
  if (!s) return false;
  for (let i = 0; i < s.length; i++) {
    const ch = s.charCodeAt(i);
    if (ch < 0x21 || ch > 0x7e) return false;
    if (ch === 0x28 || ch === 0x29 || ch === 0x2c || ch === 0x2f) return false;
    if (ch >= 0x3a && ch <= 0x40) return false;
    if (ch === 0x5b || ch === 0x5c || ch === 0x5d) return false;
    if (ch === 0x7b || ch === 0x7d) return false;
    if (ch === 0x22) return false;
  }
  return true;
}
function isValidCookieValue(s: string): boolean {
  let v = s;
  if (v.length >= 2 && v.charCodeAt(0) === 0x22 && v.charCodeAt(v.length - 1) === 0x22) {
    v = v.slice(1, -1);
  }
  for (let i = 0; i < v.length; i++) {
    const ch = v.charCodeAt(i);
    if (ch < 0x21 || ch > 0x7e) return false;
    if (ch === 0x22 || ch === 0x2c || ch === 0x3b || ch === 0x5c) return false;
  }
  return true;
}

export function applyLocalCookieWrite(raw: unknown): void {
  if (typeof raw !== "string") return;
  const trimmed = raw.trim();
  if (!trimmed) return;
  const segs = trimmed
    .split(";")
    .map((s) => s.trim())
    .filter(Boolean);
  if (segs.length === 0) return;
  const first = segs[0];
  const eq = first.indexOf("=");
  if (eq < 0) return;
  const name = first.slice(0, eq).trim();
  const value = first.slice(eq + 1).trim();
  if (!name) return;
  if (!isValidCookieName(name)) return;
  if (!isValidCookieValue(value)) return;

  let expiresAt: number | null = null;
  for (let i = 1; i < segs.length; i++) {
    const seg = segs[i];
    const seqEq = seg.indexOf("=");
    if (seqEq < 0) continue;
    const attrName = seg.slice(0, seqEq).trim().toLowerCase();
    const attrVal = seg.slice(seqEq + 1).trim();
    if (attrName === "max-age") {
      const ma = Number(attrVal);
      if (Number.isFinite(ma)) expiresAt = nativeDateNow() + ma * MS_PER_SECOND;
    } else if (attrName === "expires" && expiresAt == null) {
      const t = nativeDate.parse(attrVal);
      if (Number.isFinite(t)) expiresAt = t;
    }
  }
  const isDelete = expiresAt != null && expiresAt <= nativeDateNow();

  const parts = cookieString ? cookieString.split("; ").filter(Boolean) : [];
  let replaced = false;
  for (let i = 0; i < parts.length; i++) {
    const peq = parts[i].indexOf("=");
    const pname = peq < 0 ? parts[i] : parts[i].slice(0, peq);
    if (pname === name) {
      if (isDelete) {
        parts.splice(i, 1);
      } else {
        parts[i] = name + "=" + value;
      }
      replaced = true;
      break;
    }
  }
  if (!replaced && !isDelete) parts.push(name + "=" + value);
  setCookieString(parts.join("; "));
}

const RAF_FALLBACK_DELAY_MS = 16;
let rafFallbackFn: ((cb: (ts: number) => void) => unknown) | null = null;
let cafFallbackFn: ((id: unknown) => void) | null = null;

function ksState() {
  return getInternalState();
}

function viewportDims(): { w: number; h: number } {
  try {
    const s = getInternalState();
    const w = Number(s.viewportW);
    const h = Number(s.viewportH);
    if (w > 0 && h > 0) return { w, h };
  } catch {}
  return {
    w: DEFAULT_VIEWPORT_WIDTH_CSS_PX,
    h: DEFAULT_VIEWPORT_HEIGHT_CSS_PX,
  };
}

// Keys page code adds, and the keys the window Proxy forwards by name.
type Expandos = { [key: string]: unknown; [key: symbol]: unknown };
// The [LegacyUnforgeable] accessors (and [Replaceable] parent) that
// installWindow defines after the window literal.
interface WindowAccessors<W> {
  readonly window: W;
  readonly document: DocumentImpl;
  location: LocationSurface;
  readonly top: W | ParentWindowStub;
  readonly parent: W | ParentWindowStub;
}
// window.parent and window.top in an OOPIF child isolate.
interface ParentWindowStub {
  closed: boolean;
  location: { href: string; toString(): string };
  frames: never[];
  postMessage(...args: unknown[]): void;
  focus(): void;
  blur(): void;
  addEventListener(): void;
  removeEventListener(): void;
  dispatchEvent(): boolean;
  self?: ParentWindowStub;
  window?: ParentWindowStub;
  parent?: ParentWindowStub;
  top?: ParentWindowStub;
}
// The window object (windowObj) and its Proxy (window) share this type.
export type ShimWindow = ReturnType<typeof installWindow>["windowObj"];

// The return type is the window literal's own, inferred inside buildWindow.
export function installWindow(document: DocumentImpl): ReturnType<typeof buildWindow> {
  return buildWindow(document);
}

function buildWindow(document: DocumentImpl) {
  // `kept` is the state as the engine gave it back, until something reads it: a page can have
  // many large states and mostly needs the current one.
  type HistoryEntry = Omit<HistoryEntryRecord, "state" | "continues" | "frames"> & {
    state: unknown;
    kept?: string | null;
  };
  // Navigating a frame makes a step of its own, which keeps the page's entry. `frames` has the
  // document of each frame that was ever navigated; any other frame is still at its first.
  type HistoryStep = { entry: HistoryEntry; frames: Map<object, string> };

  const given = opts?.history;
  const historySteps: HistoryStep[] = [];
  for (const record of given?.entries ?? []) {
    const { state, continues, frames: _frames, ...rest } = record;
    const shared = continues ? historySteps.at(-1)?.entry : undefined;
    const entry = shared ?? { ...rest, state: null, kept: state };
    historySteps.push({ entry, frames: new Map() });
    // `given` lives as long as the document, and the states of a tab can be megabytes of text.
    // `kept` is dropped when the page reads the state, and this would keep it.
    record.state = null;
  }
  if (historySteps.length === 0) {
    const entry: HistoryEntry = {
      url: getCurrentUrl() || "",
      state: null,
      scrollX: 0,
      scrollY: 0,
      scrollRestoration: "auto",
    };
    historySteps.push({ entry, frames: new Map() });
  }
  let historyIndex = given?.index ?? 0;
  const currentEntry = (): HistoryEntry => historySteps[historyIndex].entry;
  // The tab's entries on either side of this document's own. They count in history.length, and
  // going to one is left to the engine.
  let entriesBefore = given?.before ?? 0;
  let entriesAfter = given?.after ?? 0;

  ksInternals.setHistoryLength = (length) => {
    entriesBefore = Math.min(length - 1, MAX_SESSION_HISTORY_ENTRIES - historySteps.length);
    entriesAfter = 0;
  };

  const stateOf = (entry: HistoryEntry): unknown => {
    if (entry.kept !== undefined) {
      entry.state = decodeHistoryState(entry.kept);
      entry.kept = undefined;
    }
    return entry.state;
  };

  // https://html.spec.whatwg.org/multipage/structured-data.html#structuredserializeforstorage
  // The clone also turns an object of the boa realm into one the engine's text form can read.
  const cloneState = (state: unknown): unknown =>
    state === null || state === undefined ? null : ksGlobal.structuredClone(state);

  const resolveHistoryUrl = (
    rawUrl: string | null | undefined,
    method: "pushState" | "replaceState",
  ): string => {
    // Validate against the committed document URL: `location.href =` advances
    // the page URL before the new document commits, so it must not authorize a
    // history entry in the current document.
    let cur: URL | null = null;
    try {
      cur = new HistoryURL(getDocumentUrl());
    } catch {}
    // A call with no URL argument copies the current entry, so it never needs to
    // parse the document URL: an empty or invalid one must not throw here.
    if (rawUrl === undefined || rawUrl === null) {
      return currentEntry().url;
    }
    if (!cur) {
      throw new ksGlobal.DOMException(
        `Failed to execute '${method}' on 'History': The current document URL is invalid.`,
        "SecurityError",
      );
    }
    const curStr = historyApply(historyHref, cur, []);
    let target: URL;
    try {
      target = new HistoryURL(historyString(rawUrl), curStr);
    } catch {
      throw new ksGlobal.DOMException(
        `Failed to execute '${method}' on 'History': '${rawUrl}' could not be parsed as a URL.`,
        "SecurityError",
      );
    }
    const targetHref = historyApply(historyHref, target, []);
    const targetOrigin = historyApply(historyOrigin, target, []);
    const curOrigin = historyApply(historyOrigin, cur, []);
    const sameOrigin = targetOrigin !== "null" && targetOrigin === curOrigin;
    const bothOpaqueAndSameScheme =
      targetOrigin === "null" &&
      curOrigin === "null" &&
      historyApply(historyProtocol, target, []) === historyApply(historyProtocol, cur, []);
    if (!sameOrigin && !bothOpaqueAndSameScheme) {
      throw new ksGlobal.DOMException(
        `Failed to execute '${method}' on 'History': A history state object with URL '${targetHref}' cannot be created in a document with origin '${curOrigin}' and URL '${curStr}'.`,
        "SecurityError",
      );
    }
    return targetHref;
  };

  const rememberScroll = (): void => {
    const entry = currentEntry();
    entry.scrollX = windowObj.scrollX;
    entry.scrollY = windowObj.scrollY;
  };

  const pushStep = (entry: HistoryEntry): HistoryStep => {
    // A frame that left the page is not kept: an old one would stay in memory for 50 steps.
    // Going back over its step then changes nothing.
    const { frames } = historySteps[historyIndex];
    const present = [...frames].filter(([frame]) => Reflect.get(frame, "isConnected") === true);
    const step = { entry, frames: new Map(present) };
    historySteps.length = historyIndex + 1;
    historySteps.push(step);
    entriesAfter = 0;
    if (entriesBefore + historySteps.length > MAX_SESSION_HISTORY_ENTRIES) {
      if (entriesBefore > 0) entriesBefore--;
      else historySteps.shift();
    }
    historyIndex = historySteps.length - 1;
    return step;
  };

  const pushEntry = (url: string, state: unknown): void => {
    rememberScroll();
    const { scrollRestoration } = currentEntry();
    pushStep({ url, state, scrollX: 0, scrollY: 0, scrollRestoration });
  };

  // Called when the frame's new document has loaded. Steps made before its first navigation learn
  // here which document it had.
  ksInternals.enterFrameStep = (frame, from, to) => {
    for (const { frames } of historySteps) if (!frames.has(frame)) frames.set(frame, from);
    historySteps[historyIndex].frames.set(frame, from);
    const { entry, frames } = pushStep(currentEntry());
    frames.set(frame, to);
    if (setCurrentUrl) setCurrentUrl(entry.url, "frameStep");
  };

  // The frames in the document's markup, by which the next document of an entry can tell whose
  // URL is whose. A frame that a script inserts has no such number.
  let markupFrames: readonly object[] = [];
  ksInternals.adoptFrames = (frames) => {
    markupFrames = frames;
    given?.entries.forEach((record, step) => {
      for (const [index, url] of record.frames ?? []) {
        if (frames[index]) historySteps[step].frames.set(frames[index], url);
      }
    });
  };
  ksInternals.currentFrames = () => historySteps[historyIndex].frames;

  ksInternals.historyEntries = () => {
    rememberScroll();
    const records: HistoryEntryRecord[] = [];
    let room = MAX_HISTORY_STATE_UNITS;
    for (let i = historySteps.length - 1; i >= 0; i--) {
      const { entry, frames } = historySteps[i];
      const { kept, state: live, ...rest } = entry;
      const continues = i > 0 && historySteps[i - 1].entry === entry;
      const text = kept === undefined ? encodeHistoryState(live) : kept;
      const state = continues ? null : text;
      room -= state?.length ?? 0;
      const record: HistoryEntryRecord = { ...rest, state: room < 0 ? null : state };
      if (continues) record.continues = true;
      const urls = markupFrames.flatMap((frame, index): Array<[number, string]> => {
        const url = frames.get(frame);
        return url === undefined ? [] : [[index, url]];
      });
      for (const [, url] of urls) room -= url.length;
      if (urls.length > 0 && room >= 0) record.frames = urls;
      records.unshift(record);
    }
    return records;
  };

  const restoreScroll = (entry: HistoryEntry): void => {
    if (currentEntry() !== entry || entry.scrollRestoration === "manual") return;
    windowObj.scrollTo(entry.scrollX, entry.scrollY);
  };

  const queueTask = (task: () => void): void => {
    try {
      ksGlobal.setTimeout(task, 0);
    } catch {
      task();
    }
  };

  const fireAtWindow = (event: KsHashChangeEvent | KsPopStateEvent): void => {
    try {
      dispatchTrustedOnKey(WINDOW_KEY, event);
    } catch {}
  };

  const queueHashChange = (oldURL: string, newURL: string): void => {
    if (fragmentOf(oldURL) === fragmentOf(newURL)) return;
    queueTask(() => fireAtWindow(new KsHashChangeEvent("hashchange", { oldURL, newURL })));
  };

  // A fragment entry has no state, not even one that replaces an entry which had it.
  // https://html.spec.whatwg.org/multipage/browsing-the-web.html#navigate-fragid
  ksInternals.enterFragment = (url, replace) => {
    const oldURL = getDocumentUrl();
    if (replace) {
      const replaced = currentEntry();
      const { scrollRestoration } = replaced;
      const entry = { url, state: null, scrollX: 0, scrollY: 0, scrollRestoration };
      for (const step of historySteps) if (step.entry === replaced) step.entry = entry;
    } else pushEntry(url, null);
    queueTask(() => fireAtWindow(new KsPopStateEvent("popstate", { state: null })));
    queueHashChange(oldURL, url);
  };

  // Returns what follows the move: popstate, then the scroll position, whose route a listener can
  // render, then hashchange. https://html.spec.whatwg.org/#restore-persisted-state
  const moveTo = ({ entry, frames }: HistoryStep, delta: number): (() => void) => {
    rememberScroll();
    const left = historySteps[historyIndex];
    const oldURL = getDocumentUrl();
    const newURL = entry.url;
    const samePage = left.entry === entry;
    historyIndex += delta;
    if (setCurrentUrl) setCurrentUrl(newURL, samePage ? "frameStep" : "traverse", delta);
    for (const [frame, url] of frames) {
      if (left.frames.get(frame) !== url) opts?.navigateFrame?.(frame, url);
    }
    return () => {
      if (samePage) return;
      fireAtWindow(new KsPopStateEvent("popstate", { state: stateOf(entry) }));
      restoreScroll(entry);
      queueHashChange(oldURL, newURL);
    };
  };

  const moveBy = (delta: number): void => {
    const index = historyIndex + delta;
    const last = historySteps.length - 1;
    const step = historySteps[index];
    if (step) moveTo(step, delta)();
    else if (getInternalState().frameContext) {
      // What is left past a frame's own entries are steps of the tab. A frame is not told how
      // many the tab has, so the engine checks the range.
      opts?.traverseHistory?.(index < 0 ? index : index - last);
    } else if (index >= -entriesBefore && index <= last + entriesAfter) {
      opts?.traverseHistory?.(delta);
    }
  };

  // The page may have pushed since the engine worked out the distance, so the URL must match. The
  // listeners get a task of their own: the engine must hear of the move even if they take long.
  ksInternals.traverseHistory = (delta, url) => {
    const step = historySteps[historyIndex + delta];
    if (delta === 0 || step?.entry.url !== url) return false;
    queueTask(moveTo(step, delta));
    return true;
  };

  const history = {
    get state() {
      return stateOf(currentEntry());
    },
    get length() {
      return entriesBefore + historySteps.length + entriesAfter;
    },
    get scrollRestoration(): "auto" | "manual" {
      return currentEntry().scrollRestoration;
    },
    set scrollRestoration(value: unknown) {
      // Enum setter: ignore values outside "auto" | "manual".
      // https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-history-scrollrestoration
      if (value !== "auto" && value !== "manual") return;
      currentEntry().scrollRestoration = value;
    },
    pushState(state: unknown, _title: string, url?: string | null) {
      const cloned = cloneState(state);
      const target = resolveHistoryUrl(url, "pushState");
      pushEntry(target, cloned);
      if (setCurrentUrl) setCurrentUrl(target, "pushState");
    },
    replaceState(state: unknown, _title: string, url?: string | null) {
      const cloned = cloneState(state);
      const target = resolveHistoryUrl(url, "replaceState");
      Object.assign(currentEntry(), { url: target, state: cloned, kept: undefined });
      if (setCurrentUrl) setCurrentUrl(target, "replaceState");
    },
    go(n?: number) {
      const delta = n == null ? 0 : Number(n) | 0;
      if (delta === 0) {
        location.reload();
        return;
      }
      queueTask(() => moveBy(delta));
    },
    back() {
      history.go(-1);
    },
    forward() {
      history.go(1);
    },
  };

  const navigatorValues: Record<string, unknown> = {
    userAgent: (opts && typeof opts.userAgent === "string" && opts.userAgent) || "Kitesurf/0.0.1",
    appName: "Kitesurf",
    appVersion: "0.0.1",
    platform: "Cloudflare Workers",
    language: "en-US",
    languages: ["en-US", "en"],
    onLine: true,
    cookieEnabled: false,
    appCodeName: "Mozilla",
    product: "Gecko",
    productSub: "20030107",
    vendor: "Google Inc.",
    vendorSub: "",
  };
  class Navigator {
    declare userAgent: string;
  }
  for (const [name, value] of Object.entries(navigatorValues)) {
    Object.defineProperty(Navigator.prototype, name, {
      configurable: true,
      enumerable: true,
      get: () => value,
    });
  }
  Object.defineProperty(Navigator.prototype, "sendBeacon", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function sendBeacon(url: string, _data?: string | object | null) {
      new HistoryURL(url, getCurrentUrl());
      return true;
    },
  });
  Object.defineProperty(Navigator.prototype, Symbol.toStringTag, {
    value: "Navigator",
    configurable: true,
  });
  const navigator = new Navigator();

  const windowLiteral = {
    get navigator() {
      return navigator;
    },
    get history() {
      return history;
    },
    get self(): WindowObj {
      return window;
    },
    get parent(): WindowObj {
      return window;
    },
    get frames(): WindowObj {
      return window;
    },
    get length() {
      try {
        return documentImpl?.querySelectorAll("iframe").length ?? 0;
      } catch {
        return 0;
      }
    },
    get opener() {
      return null;
    },
    get frameElement() {
      return null;
    },
    get innerWidth() {
      return viewportDims().w;
    },
    get innerHeight() {
      return viewportDims().h;
    },
    get outerWidth() {
      return viewportDims().w;
    },
    get outerHeight() {
      return viewportDims().h;
    },
    get scrollX() {
      return scrollOffset().x;
    },
    get scrollY() {
      return scrollOffset().y;
    },
    get pageXOffset() {
      return scrollOffset().x;
    },
    get pageYOffset() {
      return scrollOffset().y;
    },
    scrollTo(_xOrOptions?: Idl.ScrollToOptions | number, _y?: number) {
      const args = arguments;
      return (async () => {
        const norm = normalizeScrollArgs(args, "scrollTo");
        if (norm === null) return;
        const cur = scrollOffset();
        const left = norm.left == null ? cur.x : norm.left;
        const top = norm.top == null ? cur.y : norm.top;
        setScrollOffset(left, top);
      })();
    },
    // A rest parameter keeps scroll.length at 0, as the IDL has it.
    scroll(
      this: {
        scrollTo(...args: [xOrOptions?: Idl.ScrollToOptions | number, y?: number]): Promise<void>;
      },
      ...args: [xOrOptions?: Idl.ScrollToOptions | number, y?: number]
    ) {
      return this.scrollTo(...args);
    },
    scrollBy(_xOrOptions?: Idl.ScrollToOptions | number, _y?: number) {
      const args = arguments;
      return (async () => {
        const norm = normalizeScrollArgs(args, "scrollBy");
        if (norm === null) return;
        const cur = scrollOffset();
        setScrollOffset(
          cur.x + (norm.left == null ? 0 : norm.left),
          cur.y + (norm.top == null ? 0 : norm.top),
        );
      })();
    },
    get devicePixelRatio() {
      return 1;
    },
    get screen() {
      const { w, h } = viewportDims();
      return Object.freeze({
        width: w,
        height: h,
        availWidth: w,
        availHeight: h,
        colorDepth: 24,
        pixelDepth: 24,
      });
    },
    get fetch() {
      return ksGlobal.fetch;
    },
    getComputedStyle(element: Idl.Element, pseudoArg?: string | null) {
      return windowObj[GET_COMPUTED_STYLE_INTERNAL](element, pseudoArg, false);
    },
    [GET_COMPUTED_STYLE_INTERNAL](
      element: unknown,
      pseudoArg?: unknown,
      computedValuesOnly = false,
    ) {
      const nodeId =
        typeof element === "object" &&
        element !== null &&
        "_id" in element &&
        typeof element._id === "number"
          ? element._id
          : -1;
      const pseudoNorm = (() => {
        if (pseudoArg == null || pseudoArg === "") return "";
        const p = String(pseudoArg).trim().replace(/^:+/, "").toLowerCase();
        const known = ["before", "after", "marker", "selection", "first-letter", "first-line"];
        return known.includes(p) ? "::" + p : "";
      })();
      const hasNodeId = nodeId >= 0 && !!getComputedStyleForAuthId;
      let cachedSeq = -1;
      let cachedMap: Map<string, string> | null = null;
      let cachedUnresolved: Map<string, string> | null = null;
      let cachedCssText: string | null = null;
      const valueForAuthId = getComputedStyleValueForAuthId;
      const singleOk = hasNodeId && !pseudoNorm && !computedValuesOnly && !!valueForAuthId;
      let singleSeq = -1;
      let singleValues: Map<string, string> | null = null;
      function single(dash: string): string | null {
        const curSeq = ksState().mutationSeq | 0;
        if (cachedMap !== null && cachedSeq === curSeq) return null;
        if (singleSeq !== curSeq) {
          singleSeq = curSeq;
          singleValues = null;
        }
        const hit = singleValues?.get(dash);
        if (hit !== undefined) return hit;
        if (!valueForAuthId) return null;
        const value = valueForAuthId(nodeId, dash);
        if (typeof value !== "string") return null;
        (singleValues ??= new Map()).set(dash, value);
        return value;
      }
      function resolve(): Map<string, string> | null {
        if (!hasNodeId) return null;
        const curSeq = ksState().mutationSeq | 0;
        if (cachedMap !== null && cachedSeq === curSeq) return cachedMap;
        const props = ksSpan("dom.getComputedStyle", null, () =>
          getComputedStyleForAuthId?.(nodeId, pseudoNorm || undefined),
        );
        if (!Array.isArray(props)) {
          cachedMap = null;
          cachedUnresolved = null;
          cachedCssText = null;
          cachedSeq = curSeq;
          return null;
        }
        const map = new Map<string, string>();
        const unresolved = new Map<string, string>();
        for (const p of props) {
          if (p && typeof p.name === "string") {
            const value =
              computedValuesOnly && typeof p.computed === "string" ? p.computed : p.value;
            map.set(p.name, String(value ?? ""));
            if (!computedValuesOnly && typeof p.unresolved === "string") {
              unresolved.set(p.name, p.unresolved);
            }
          }
        }
        cachedMap = map;
        cachedUnresolved = unresolved;
        cachedCssText = null;
        cachedSeq = curSeq;
        return map;
      }
      function getCssText(map: Map<string, string>): string {
        if (cachedCssText !== null) return cachedCssText;
        const parts: string[] = [];
        for (const [k, v] of map) {
          parts.push(k + ": " + (cachedUnresolved?.get(k) ?? v));
        }
        cachedCssText = parts.join("; ");
        return cachedCssText;
      }
      function lookupViaStylo(map: Map<string, string>, dashName: string): string {
        if (!getInlinePropertyValue) return "";
        const css = getCssText(map);
        if (!css) return "";
        try {
          return getInlinePropertyValue(css, dashName) || "";
        } catch {
          return "";
        }
      }
      function lookup(prop: string): string {
        const dash = prop.indexOf("-") >= 0 ? prop : cssPropCamelToKebab(prop);
        if (singleOk) {
          const value = single(dash);
          if (value !== null) return value;
        }
        const map = resolve();
        if (!map) return "";
        const direct = map.get(dash);
        if (direct !== undefined) return direct;
        return lookupViaStylo(map, dash);
      }
      function readOnlyThrow(name: string): never {
        throw new (ksGlobal.DOMException || Error)(
          "Cannot modify a computed style declaration (" + name + ")",
          "NoModificationAllowedError",
        );
      }
      const backend: StyleDeclarationBackend = {
        // getPropertyValue takes the property name verbatim (kebab-case in
        // CSSOM); a camelCase name reads "" (WPT). A direct map hit wins,
        // then Stylo assembles shorthands (font, margin, background, ...).
        getPropertyValue(name) {
          const k = String(name);
          // Custom properties live only on the single-value path: the bulk longhand list has none.
          if (k.startsWith("--")) {
            if (!hasNodeId || pseudoNorm || !valueForAuthId) return "";
            const value = valueForAuthId(nodeId, k);
            return typeof value === "string" ? value : "";
          }
          if (singleOk) {
            const value = single(k);
            if (value !== null) return value;
          }
          const map = resolve();
          if (!map) return "";
          const direct = map.get(k);
          if (direct !== undefined) return direct;
          return lookupViaStylo(map, k);
        },
        getPropertyPriority: () => "",
        setProperty(name) {
          readOnlyThrow("setProperty(" + name + ")");
        },
        removeProperty(name) {
          readOnlyThrow("removeProperty(" + name + ")");
        },
        // Chrome and CSSOM return "" for a computed declaration's cssText.
        cssText() {
          return "";
        },
        setCssText() {
          readOnlyThrow("cssText");
        },
        length() {
          const map = resolve();
          return map ? map.size : 0;
        },
        item(idx) {
          const map = resolve();
          if (!map) return "";
          let i = 0;
          for (const k of map.keys()) {
            if (i === idx) return k;
            i++;
          }
          return "";
        },
        parentRule: () => null,
        // Iteration yields each property name in declaration order (WPT
        // getComputedStyle-logical-enumeration).
        names() {
          const map = resolve();
          return map ? map.keys() : [][Symbol.iterator]();
        },
      };
      // The CSS properties, camelCase or kebab-case, and the indexes.
      return makeStyleDeclaration(backend, {
        get(_t, prop) {
          if (typeof prop === "string" && /^\d+$/.test(prop)) return backend.item(+prop);
          return lookup(String(prop));
        },
        // A computed declaration is read-only: writes throw
        // NoModificationAllowedError.
        set(_t, prop) {
          if (typeof prop !== "string") return false;
          readOnlyThrow(prop);
        },
        has(_t, prop) {
          if (typeof prop !== "string") return false;
          const map = resolve();
          if (!map) return false;
          const dash = prop.indexOf("-") >= 0 ? prop : cssPropCamelToKebab(prop);
          if (map.has(dash)) return true;
          // Every supported property, longhand or shorthand, is `in` the
          // declaration (computed-testcommon.js checks support this way),
          // so ask Stylo whether it can assemble a value.
          return !!lookupViaStylo(map, dash);
        },
        ownKeys() {
          const map = resolve();
          return map ? [...map.keys()] : [];
        },
        getOwnPropertyDescriptor(_t, prop) {
          if (typeof prop !== "string") return undefined;
          const value = lookup(prop);
          // Wind asks for the descriptor of each property it reads; `resolve` computes them all.
          if (value === "" && !resolve()?.has(prop)) return undefined;
          return {
            value,
            writable: false,
            enumerable: true,
            configurable: true,
          };
        },
      });
    },
    getSelection: markNoBind(function (this: unknown) {
      assertWindowReceiver(this);
      return selectionSingleton();
    }, "getSelection"),
    find(
      text: string,
      caseSensitive?: boolean,
      _backwards?: boolean,
      _wrap?: boolean,
      _wholeWord?: boolean,
      _searchInFrames?: boolean,
      _showDialog?: boolean,
    ): boolean {
      const doc = documentImpl;
      if (!doc) return false;
      const root = doc.documentElement;
      if (!root || typeof text !== "string" || text.length === 0) return false;
      const needle = caseSensitive ? text : text.toLowerCase();
      const pending: unknown[] = [root];
      while (pending.length > 0) {
        const node = pending.pop();
        if (!node || typeof node !== "object") continue;
        const nodeType = Reflect.get(node, "nodeType");
        if (nodeType === 1) {
          const name = String(Reflect.get(node, "localName") ?? "").toLowerCase();
          if (name === "script" || name === "style" || name === "head" || name === "template") {
            continue;
          }
          const children = Reflect.get(node, "childNodes");
          if (children && typeof children === "object") {
            const list = Array.from(children as Iterable<unknown>);
            for (let index = list.length - 1; index >= 0; index--) pending.push(list[index]);
          }
          continue;
        }
        if (nodeType !== 3) continue;
        const data = Reflect.get(node, "nodeValue");
        if (typeof data !== "string") continue;
        const haystack = caseSensitive ? data : data.toLowerCase();
        const index = haystack.indexOf(needle);
        if (index < 0) continue;
        const range = doc.createRange();
        range.setStart(node as NodeBase, index);
        range.setEnd(node as NodeBase, index + text.length);
        const selection = selectionSingleton();
        selection.removeAllRanges();
        selection.addRange(range);
        const parent = Reflect.get(node, "parentElement") ?? Reflect.get(node, "parentNode");
        if (parent && typeof parent === "object") {
          const scroll = Reflect.get(parent, "scrollIntoView");
          if (typeof scroll === "function") {
            (scroll as (arg?: unknown) => void).call(parent);
          }
        }
        return true;
      }
      return false;
    },
    addEventListener(
      type: string,
      listener: Idl.EventListener | null,
      options?: boolean | Idl.AddEventListenerOptions,
    ) {
      if (arguments.length < 2) {
        throw new TypeError(
          "Failed to execute 'addEventListener' on 'EventTarget': 2 arguments required, but only " +
            arguments.length +
            " present.",
        );
      }
      addListener(WINDOW_KEY, type, listener, options);
    },
    removeEventListener(
      type: string,
      listener: Idl.EventListener | null,
      options?: boolean | Idl.EventListenerOptions,
    ) {
      if (arguments.length < 2) {
        throw new TypeError(
          "Failed to execute 'removeEventListener' on 'EventTarget': 2 arguments required, but only " +
            arguments.length +
            " present.",
        );
      }
      removeListener(WINDOW_KEY, type, listener, options);
    },
    dispatchEvent(event: Idl.Event) {
      return dispatchOnKey(WINDOW_KEY, event);
    },
    event: undefined as unknown,
    // Return the runtime callback directly; a forwarding wrapper can re-enter its wasm FnMut.
    get requestAnimationFrame(): unknown {
      const g = ksGlobal.requestAnimationFrame;
      if (typeof g === "function") return g;
      return (rafFallbackFn ??= (cb) =>
        setTimeout(() => cb(nativeDateNow()), RAF_FALLBACK_DELAY_MS));
    },
    set requestAnimationFrame(v: unknown) {
      ksGlobalByKey.requestAnimationFrame = v;
    },
    get cancelAnimationFrame(): unknown {
      const g = ksGlobal.cancelAnimationFrame;
      if (typeof g === "function") return g;
      // The page's id goes to clearTimeout unchanged; it converts it itself.
      return (cafFallbackFn ??= (id) => clearTimeout(id as number));
    },
    set cancelAnimationFrame(v: unknown) {
      ksGlobalByKey.cancelAnimationFrame = v;
    },
    // TODO: surface alert() as a dialog instead of dropping it.
    // https://html.spec.whatwg.org/multipage/timers-and-user-prompts.html#dom-alert
    alert: () => {},
    confirm: () => {
      throw notSupported("confirm");
    },
    prompt: () => {
      throw notSupported("prompt");
    },
    open: (url?: unknown, _target?: unknown, _features?: unknown) => {
      const raw = url == null || url === "" ? "about:blank" : String(url);
      const base =
        typeof windowObj.document !== "undefined" &&
        windowObj.document &&
        typeof windowObj.document.baseURI === "string"
          ? windowObj.document.baseURI
          : undefined;
      try {
        new HistoryURL(raw, base);
      } catch {
        throw new ksGlobal.DOMException(
          "Failed to execute 'open' on 'Window': '" + raw + "' is not a valid URL.",
          "SyntaxError",
        );
      }
      const stub = {
        closed: false,
        document: null,
        location: {
          href: raw,
          toString() {
            return raw;
          },
        },
        focus() {},
        blur() {},
        print() {},
        postMessage() {},
        close() {
          stub.closed = true;
        },
      };
      return stub;
    },
  };

  class Window {}
  Object.setPrototypeOf(windowLiteral, Window.prototype);
  // defineProperties below adds the [LegacyUnforgeable] accessors the
  // literal leaves out, and page code or the Proxy traps may write any key.
  type WindowObj = typeof windowLiteral & WindowAccessors<WindowObj> & Expandos;
  const windowObj = windowLiteral as WindowObj;

  const boundFromWindow = new WeakMap<object, Function>();
  const pageAssigned = new WeakSet<object>();
  const nativeness = new WeakMap<object, boolean>();
  const isRuntimeNative = (fn: object): boolean => {
    const known = nativeness.get(fn);
    if (known !== undefined) return known;
    let native = true;
    try {
      native = runtimeToString.call(fn).includes("[native code]");
    } catch {}
    nativeness.set(fn, native);
    return native;
  };

  const bindKeepingIdlShape = (fn: Function, thisArg: unknown): Function => {
    const bound = fn.bind(thisArg);
    try {
      Object.defineProperty(bound, "name", {
        value: fn.name,
        writable: false,
        enumerable: false,
        configurable: true,
      });
      Object.defineProperty(bound, "length", {
        value: fn.length,
        writable: false,
        enumerable: false,
        configurable: true,
      });
    } catch {}
    return bound;
  };
  type WinHandlerEntry = { fn: Function; wrapper: (event: unknown) => unknown };
  const winHandlerSlots = new Map<string, WinHandlerEntry>();
  const nameWinAccessor = <F>(fn: F, name: string): F => {
    Object.defineProperty(fn, "name", {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    return fn;
  };
  const windowHandlerNames = new Set<string>([
    ...GLOBAL_EVENT_HANDLERS,
    ...WINDOW_EVENT_HANDLERS,
    ...EXTRA_EVENT_HANDLERS,
  ]);
  for (const propName of windowHandlerNames) {
    const eventType = propName.slice(2);
    const assertWindowThis = assertWindowReceiver;
    const getter = nameWinAccessor(function (this: unknown) {
      assertWindowThis(this);
      return winHandlerSlots.get(eventType)?.fn ?? null;
    }, "get " + propName);
    const setter = nameWinAccessor(function (this: unknown, value: unknown) {
      assertWindowThis(this);
      const prev = winHandlerSlots.get(eventType);
      if (prev) {
        windowObj.removeEventListener(eventType, prev.wrapper, false);
        winHandlerSlots.delete(eventType);
      }
      if (typeof value !== "function") return;
      const wrapper = function (this: unknown, event: unknown) {
        const fn = winHandlerSlots.get(eventType)?.fn;
        if (typeof fn !== "function") return undefined;
        // HTML's special error event handling: onerror on a global takes the ErrorEvent's fields,
        // and returning true cancels the event.
        if (eventType === "error" && event instanceof KsErrorEvent) {
          const { message, filename, lineno, colno, error } = event;
          const result: unknown = fn.call(this, message, filename, lineno, colno, error);
          if (result === true) event.preventDefault();
          return result;
        }
        const result = fn.call(this, event);
        // HTML's event handler processing algorithm coerces an
        // OnBeforeUnloadEventHandler's return value to a string while
        // `window.event` still names the event, so a `toString()` sees it.
        if (eventType === "beforeunload" && result !== null && result !== undefined) {
          return String(result);
        }
        return result;
      };
      winHandlerSlots.set(eventType, { fn: value, wrapper });
      // The wrapper runs in this realm, but the handler body's realm decides which
      // window.event its code sees and where a throw is reported.
      const realm = callbackRealmOf(value);
      if (realm) tagCallbackRealm(wrapper, realm);
      windowObj.addEventListener(eventType, wrapper, false);
    }, "set " + propName);
    Object.defineProperty(windowObj, propName, {
      configurable: true,
      enumerable: true,
      get: getter,
      set: setter,
    });
  }

  for (const m of ["blur", "close", "focus", "print", "stop", "captureEvents", "releaseEvents"]) {
    if (typeof Reflect.get(windowObj, m) === "function") continue;
    Reflect.set(windowObj, m, { [m]: function () {} }[m]);
  }

  // The document's own origin: "null" when its sandbox made it opaque. A tuple targetOrigin never
  // matches an opaque origin, and MessageEvent.origin serializes it as "null".
  const ownOrigin = (() => {
    if (documentOpaqueOrigin) return "null";
    return historyUrlPart(parseHistoryUrl(getCurrentUrl() || pageUrl || ""), "origin");
  })();
  type PmDomExceptionCtor = new (message?: string, name?: string) => Error;
  type PmStructuredClone = (value: unknown, options?: { transfer: ArrayBuffer[] }) => unknown;
  interface PmTransferablePort {
    _closed?: boolean;
    _detached?: boolean;
    __ksTransfer?: () => object;
  }
  const pmDomException = (msg: string, name: string): Error => {
    const DE = (ksGlobal as { DOMException?: PmDomExceptionCtor }).DOMException;
    return typeof DE === "function" ? new DE(msg, name) : Object.assign(new Error(msg), { name });
  };
  const pmDataCloneError = (msg: string): Error => pmDomException(msg, "DataCloneError");
  const pmSerialize = (message: unknown): string => {
    try {
      return JSON.stringify(message === undefined ? null : message) ?? "null";
    } catch {
      throw pmDataCloneError("The object could not be cloned.");
    }
  };
  const pmCheckTargetOrigin = (t: unknown): string => {
    const s = t === undefined ? "/" : String(t);
    if (s === "*" || s === "/") return s;
    const parsed = parseHistoryUrl(s);
    if (!parsed) {
      throw pmDomException(
        `Failed to execute 'postMessage' on 'Window': Invalid target origin '${s}'.`,
        "SyntaxError",
      );
    }
    return historyApply(historyOrigin, parsed, []);
  };
  const pmConvertTransfer = (raw: unknown): object[] => {
    if (raw === undefined) return [];
    if (
      raw === null ||
      typeof raw !== "object" ||
      typeof (raw as Partial<Iterable<unknown>>)[Symbol.iterator] !== "function"
    ) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
      );
    }
    const out: object[] = [];
    for (const v of raw as Iterable<unknown>) {
      if (v === null || (typeof v !== "object" && typeof v !== "function")) {
        throw new TypeError(
          "Failed to execute 'postMessage' on 'Window': Transferable entry is not an object.",
        );
      }
      out.push(v as object);
    }
    return out;
  };
  const pmParseArgs = (args: readonly unknown[]): { target: string; transfer: object[] } => {
    if (args.length === 0) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.",
      );
    }
    let targetOrigin: unknown = args[1];
    let rawTransfer: unknown = args.length >= 3 ? args[2] : undefined;
    if (
      args.length < 3 &&
      targetOrigin !== undefined &&
      (targetOrigin === null || typeof targetOrigin === "object")
    ) {
      const opts = (targetOrigin ?? {}) as {
        targetOrigin?: unknown;
        transfer?: unknown;
      };
      rawTransfer = opts.transfer;
      targetOrigin = opts.targetOrigin;
    }
    return {
      target: pmCheckTargetOrigin(targetOrigin),
      transfer: pmConvertTransfer(rawTransfer),
    };
  };
  const pmSerializeWithTransfer = (
    message: unknown,
    transfer: readonly object[],
  ): { cloned: unknown; ports: Idl.MessagePort[] } => {
    const MP = (ksGlobal as { MessagePort?: unknown }).MessagePort;
    const seen = new Set<object>();
    const buffers: ArrayBuffer[] = [];
    const ports: PmTransferablePort[] = [];
    for (const t of transfer) {
      if (seen.has(t)) {
        throw pmDataCloneError("Duplicate transferable in transfer list.");
      }
      seen.add(t);
      if (typeof MP === "function" && t instanceof MP) {
        const port = t as PmTransferablePort;
        if (port._closed || port._detached) {
          throw pmDataCloneError("MessagePort is already detached.");
        }
        ports.push(port);
      } else if (t instanceof ArrayBuffer) {
        buffers.push(t);
      } else {
        throw pmDataCloneError("Value is not transferable.");
      }
    }
    const SC = (ksGlobal as { structuredClone?: PmStructuredClone }).structuredClone;
    let cloned: unknown;
    if (typeof SC === "function") {
      cloned = buffers.length ? SC(message, { transfer: buffers }) : SC(message);
    } else {
      cloned = JSON.parse(pmSerialize(message)) as unknown;
    }
    const outPorts = ports.map(
      (p) => (typeof p.__ksTransfer === "function" ? p.__ksTransfer() : p) as Idl.MessagePort,
    );
    return { cloned, ports: outPorts };
  };
  const frameContext = getInternalState().frameContext;
  const parentWindowStub: ParentWindowStub | null = frameContext
    ? {
        closed: false,
        location: { href: "", toString: () => "" },
        frames: [],
        postMessage(...args: unknown[]) {
          const { target, transfer } = pmParseArgs(args);
          const dataJson = pmSerialize(args[0]);
          pmSerializeWithTransfer(undefined, transfer);
          sendUpstreamEvent({
            event: "kitesurf.postMessage",
            params: {
              toParent: true,
              dataJson,
              targetOrigin: target,
            },
          });
        },
        focus() {},
        blur() {},
        addEventListener() {},
        removeEventListener() {},
        dispatchEvent() {
          return true;
        },
      }
    : null;
  if (parentWindowStub) {
    parentWindowStub.self = parentWindowStub;
    parentWindowStub.window = parentWindowStub;
    parentWindowStub.parent = parentWindowStub;
    parentWindowStub.top = parentWindowStub;
  }
  windowObj.postMessage = function (...args: unknown[]) {
    const { target, transfer } = pmParseArgs(args);
    const { cloned, ports } = pmSerializeWithTransfer(args[0], transfer);
    if (target !== "*" && target !== "/" && target !== ownOrigin) return;
    setTimeout(() => {
      try {
        dispatchOnKey(WINDOW_KEY, postMessageEvent(cloned, ownOrigin, window, ports));
      } catch {}
    }, 0);
  };

  Object.defineProperties(windowObj, {
    window: {
      get: () => window,
      set: undefined,
      enumerable: true,
      configurable: false,
    },
    document: {
      get: () => document,
      set: undefined,
      enumerable: true,
      configurable: false,
    },
    location: {
      get: () => location,
      set: (v: unknown) => {
        location.href = String(v);
      },
      enumerable: true,
      configurable: false,
    },
    top: {
      get: () => parentWindowStub ?? window,
      set: undefined,
      enumerable: true,
      configurable: false,
    },
    parent: {
      get: () => parentWindowStub ?? window,
      set: undefined,
      enumerable: true,
      configurable: true,
    },
  });

  const pageDefinedGetters = new Set<string | symbol>();
  // These setters stand in for writable data members and assign the page global itself, so an
  // heir's write must not reach them: it lands on the heir, as a data member's would.
  const globalSetters = new WeakSet<object>();
  // The getters of those members and of fetch. Their descriptors read as the data members they are
  // in a browser, because an heir's write in evaluated code follows the descriptor.
  const dataMemberGetters = new WeakSet<object>();
  for (const name of ["fetch", "requestAnimationFrame", "cancelAnimationFrame"]) {
    const member = Reflect.getOwnPropertyDescriptor(windowObj, name);
    if (member?.set) globalSetters.add(member.set);
    if (member?.get) dataMemberGetters.add(member.get);
  }
  // A transparent Proxy over the window is no heir: its writes still land on the window itself.
  // The walk is bounded because a prototype chain through a Proxy can be cyclic.
  const inheritsFromWindow = (receiver: unknown): receiver is object => {
    if (receiver === null || (typeof receiver !== "object" && typeof receiver !== "function")) {
      return false;
    }
    try {
      let proto = Reflect.getPrototypeOf(receiver);
      for (let depth = 0; proto !== null && depth < 64; depth++) {
        if (proto === window) return true;
        proto = Reflect.getPrototypeOf(proto);
      }
    } catch {}
    return false;
  };
  // OrdinarySet for an object that inherits from the window: the write lands on that object, as
  // it does for a real global's heirs, so a library's private scope cannot replace page globals.
  const setOnHeir = (
    guard: PropertyDescriptor | undefined,
    prop: string | symbol,
    value: unknown,
    heir: object,
  ): boolean => {
    if (guard?.set && !globalSetters.has(guard.set)) {
      Reflect.apply(guard.set, heir, [value]);
      return true;
    }
    if (guard?.get) {
      // A configurable engine getter stands in for a writable member such as fetch, while an
      // unforgeable or page-defined getter has no setter, so the write fails as on a real global.
      if (guard.configurable === false || pageDefinedGetters.has(prop)) return false;
    } else {
      const data = guard ?? Reflect.getOwnPropertyDescriptor(ksGlobal, prop);
      // An accessor with neither half has no writable field: as for a read-only member, the
      // Proxy invariant forbids reporting a write to it as done.
      if (data && !data.get && !data.set && data.writable !== true) return false;
    }
    const existing = Reflect.getOwnPropertyDescriptor(heir, prop);
    if (existing) {
      if (existing.get || existing.set || !existing.writable) return false;
      return Reflect.defineProperty(heir, prop, { value });
    }
    return Reflect.defineProperty(heir, prop, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  // Block engine-internal symbols and non-allowlisted `__ks_*`/`__memprof*` keys on Window.
  const isBlockedInternalKey = (prop: PropertyKey): boolean => {
    if (typeof prop === "symbol") {
      if (prop === KS_INTERNALS_SYM || prop === KS_PAGE_PROXIES_SYM) return true;
      const key = origSymbolKeyFor(prop);
      return typeof key === "string" && key.startsWith("kitesurf.");
    }
    if (typeof prop !== "string") return false;
    return isBlockedHostKey(prop);
  };
  // Preserve target descriptors before global fallback to satisfy Window's Proxy invariants.
  // Assigning "__proto__" must define a normal member instead of replacing the prototype.
  const assignMember = (target: object, prop: PropertyKey, value: unknown): void => {
    if (prop === "__proto__") {
      Object.defineProperty(target, prop, {
        value,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    } else {
      Reflect.set(target, prop, value);
    }
  };

  const window: WindowObj = new Proxy(windowObj, {
    has(_t, prop) {
      if (isBlockedInternalKey(prop)) return false;
      if (prop in windowObj || prop in ksGlobal) return true;
      return namedAccess(prop) !== undefined;
    },
    ownKeys(t) {
      const keys = Reflect.ownKeys(t).filter((key) => !isBlockedInternalKey(key));
      if (windowGlobalBaseline === null || !Reflect.isExtensible(t)) return keys;
      const seen = new Set(keys);
      for (const key of Reflect.ownKeys(ksGlobal)) {
        if (isBlockedInternalKey(key) || windowGlobalBaseline.has(key) || seen.has(key)) continue;
        keys.push(key);
      }
      return keys;
    },
    get(_t, prop) {
      if (isBlockedInternalKey(prop)) return undefined;
      if (prop in windowObj) {
        const v = windowObj[prop];
        if (typeof v !== "function") return v;
        if (isReadOnlyImportKey(prop) || Reflect.get(v, KS_NO_BIND) || pageAssigned.has(v)) {
          return v;
        }
        // Pages call a bare `hasOwnProperty.call(other, key)`, so these keep the caller's receiver.
        if (v === Reflect.get(Object.prototype, prop)) return v;
        if (typeof prop === "string" && windowHandlerNames.has(prop)) return v;
        try {
          if (v.prototype && v.prototype.constructor === v) return v;
        } catch {}
        const cachedOwn = boundFromWindow.get(v);
        if (cachedOwn) return cachedOwn;
        const own = bindKeepingIdlShape(v, windowObj);
        getInternalState().markNative?.(own, typeof prop === "string" ? prop : "");
        boundFromWindow.set(v, own);
        return own;
      }
      const v = ksGlobalByKey[prop];
      if (v === undefined && !(prop in ksGlobal)) {
        const named = namedAccess(prop);
        if (named !== undefined) return named;
        return undefined;
      }
      if (typeof v !== "function") return v;
      if (pageAssigned.has(v)) return v;
      try {
        if (origHasOwnProperty.call(v, "prototype") && v.prototype != null) {
          return v;
        }
      } catch {}
      const cached = boundFromGlobal.get(v);
      if (cached) return cached;
      if (!isRuntimeNative(v)) return v;
      // Keep the realm global as receiver for runtime-native functions exposed by this fallback.
      const bound = bindKeepingIdlShape(v, ksGlobal);
      getInternalState().markNative?.(bound, typeof prop === "string" ? prop : "");
      boundFromGlobal.set(v, bound);
      return bound;
    },
    getOwnPropertyDescriptor(t, prop) {
      if (isBlockedInternalKey(prop)) return undefined;
      const own = Object.getOwnPropertyDescriptor(t, prop);
      if (own?.get && dataMemberGetters.has(own.get)) {
        const { enumerable, configurable } = own;
        return { value: Reflect.get(window, prop), writable: true, enumerable, configurable };
      }
      if (own) return own;
      // Names of elements are inherited, not own, so a page variable can take the same name.
      return pageGlobalDescriptor(prop, Reflect.isExtensible(t));
    },
    set(_t, prop, value, receiver) {
      if (isBlockedInternalKey(prop) || isReadOnlyImportKey(prop)) return false;
      const guard = Reflect.getOwnPropertyDescriptor(windowObj, prop);
      if (receiver !== window && inheritsFromWindow(receiver)) {
        return setOnHeir(guard, prop, value, receiver);
      }
      if (guard) {
        const isAccessor = guard.get !== undefined || guard.set !== undefined;
        if (
          isAccessor &&
          guard.set === undefined &&
          (guard.configurable === false || pageDefinedGetters.has(prop))
        ) {
          return false;
        }
        if (
          guard.configurable === false &&
          !isAccessor &&
          !guard.writable &&
          !Object.is(guard.value, value)
        ) {
          return false;
        }
      }
      if (prop === "globalThis") {
        try {
          Object.defineProperty(windowObj, prop, {
            value,
            writable: true,
            enumerable: false,
            configurable: true,
          });
        } catch {}
        return true;
      }
      const onWindow = prop in windowObj;
      const onGlobal = prop in ksGlobal;
      if (typeof value === "function") pageAssigned.add(value);
      // Only a setter can throw here. An assignment would also throw for a read-only property, and
      // V8 parses a whole script again to give such an error its position.
      if (onWindow) {
        try {
          assignMember(windowObj, prop, value);
        } catch {}
      }
      if (onGlobal || !onWindow) {
        try {
          assignMember(ksGlobal, prop, value);
        } catch {}
      }
      return true;
    },
    deleteProperty(t, prop) {
      if (isBlockedInternalKey(prop) || isReadOnlyImportKey(prop)) return false;
      return Reflect.deleteProperty(t, prop);
    },
    defineProperty(_t, prop, desc) {
      if (isBlockedInternalKey(prop) || isReadOnlyImportKey(prop)) return false;
      const mirror =
        typeof prop === "string" &&
        desc &&
        ("value" in desc || desc.get !== undefined || desc.set !== undefined) &&
        !origHasOwnProperty.call(windowObj, prop) &&
        !(prop in ksGlobal);
      if (desc && typeof desc.value === "function") pageAssigned.add(desc.value);
      const ok = Reflect.defineProperty(windowObj, prop, desc);
      if (ok) {
        const isGetterOnly = desc !== undefined && desc.get !== undefined && desc.set === undefined;
        if (isGetterOnly) pageDefinedGetters.add(prop);
        else pageDefinedGetters.delete(prop);
      }
      if (ok && mirror) {
        try {
          if ("value" in desc) {
            assignMember(ksGlobal, prop, desc.value);
          } else {
            Reflect.defineProperty(ksGlobal, prop, {
              get: desc.get ? () => windowObj[prop] : undefined,
              set: desc.set
                ? (v: unknown) => {
                    assignMember(windowObj, prop, v);
                  }
                : undefined,
              enumerable: desc.enumerable ?? false,
              configurable: true,
            });
          }
        } catch {}
      }
      // The bridge compares V8's descriptor to tell a page replacement from Wind's own, so the
      // page's flags must reach V8's realm for a language name.
      if (ok && typeof prop === "string" && prop in ksGlobal && languageGlobalNames.has(prop)) {
        try {
          Reflect.defineProperty(ksGlobal, prop, desc);
        } catch {}
      }
      return ok;
    },
  });

  markPageProxy(window);
  setWindowObj(windowObj);
  setWindowProxy(window);

  return { window, windowObj, Window, Navigator };
}

// The HTML named properties object sits between the global and its prototype, the slot Blink's
// WindowProperties fills. It must stay an ORDINARY object: with a Proxy in the global's prototype
// chain, V8 resolves an unresolvable reference without calling the proxy's `has` trap, so strict
// code created a global instead of throwing ReferenceError (AGENTS.md, platform quirks).

// A name gets an accessor only while a connected element carries that id: one is installed when
// the element joins the document and dropped when the last owner leaves, so a detached id stays
// invisible without paying one accessor per id at parse time.
interface NamedProperties {
  readonly object: object;
  // The object's prototype. A member the prototype chain already has wins, so a named property
  // never shadows one: `Reflect.has(props.parent, name)` skips ids like `toString`.
  readonly parent: object;
  // Count of installed named properties; lets detached mutations skip scans when zero.
  count: number;
}

const origHasOwnProperty = Object.prototype.hasOwnProperty;
// Captured at module load before installNativeToString patches Function.prototype.toString.
const origFnToString = Function.prototype.toString;
const origSymbolKeyFor = Symbol.keyFor;
const KS_INTERNALS_SYM = Symbol.for("kitesurf.internals");
const KS_PAGE_PROXIES_SYM = Symbol.for("kitesurf.bridge.pageProxies");
let namedGetterSource: string | null = null;
let namedSetterSource: string | null = null;

// Reused across Object.defineProperty calls so large documents avoid one descriptor object per id.
// A null prototype keeps page getters and setters on Object.prototype out of descriptor conversion.
const NAMED_PROP_DESC: PropertyDescriptor = Object.create(null);
NAMED_PROP_DESC.configurable = true;
// Chrome keeps named properties off the global's own keys, and every enumeration here already
// skips them; enumerating this object would only add ids to a for-in over the global.
NAMED_PROP_DESC.enumerable = false;
NAMED_PROP_DESC.get = undefined;
NAMED_PROP_DESC.set = undefined;

let namedProperties: NamedProperties | null = null;

// Globals the host had before page scripts ran; later globalThis own properties are page globals.
let windowGlobalBaseline: Set<PropertyKey> | null = null;

// Mirrors is_language_global in packages/wind/src/vm/global_declarations.rs. A define on one of
// these names through the window must reach V8's realm too, so the bridge can compare descriptors.
const languageGlobalNames = new Set(
  (
    "Object Function Array String Number Boolean Symbol BigInt Math JSON Reflect Proxy Promise " +
    "Date RegExp Map Set WeakMap WeakSet WeakRef FinalizationRegistry Iterator ArrayBuffer " +
    "SharedArrayBuffer DataView Atomics Intl Int8Array Uint8Array Uint8ClampedArray Int16Array " +
    "Uint16Array Int32Array Uint32Array Float16Array Float32Array Float64Array BigInt64Array " +
    "BigUint64Array Error TypeError RangeError ReferenceError SyntaxError EvalError URIError " +
    "AggregateError SuppressedError DisposableStack AsyncDisposableStack parseInt parseFloat " +
    "isNaN isFinite encodeURI encodeURIComponent decodeURI decodeURIComponent escape unescape " +
    "eval globalThis undefined NaN Infinity"
  ).split(" "),
);
/** Returns whether a string key is an engine-rewritten page import helper allowed on globalThis. */
export function isAllowedImportKey(key: string): boolean {
  if (key === "__ks_import" || key === "__ks_resolve_import_map") return true;
  if (!key.startsWith("__ks_import_") || key.length <= 12) return false;
  for (let i = 12; i < key.length; i++) {
    const code = key.charCodeAt(i);
    const hex =
      (code >= 0x30 && code <= 0x39) ||
      (code >= 0x41 && code <= 0x46) ||
      (code >= 0x61 && code <= 0x66);
    if (!hex) return false;
  }
  return true;
}

/** Returns whether a global host key must stay non-writable and non-configurable for page code. */
export function isReadOnlyImportKey(prop: PropertyKey): boolean {
  return prop === "__ks_import" || prop === "__ks_resolve_import_map";
}

/** Returns whether a string key on Window is a blocked engine-internal name. */
export function isBlockedHostKey(key: string): boolean {
  if (isAllowedImportKey(key)) return false;
  return (
    key.startsWith("__ks_") ||
    key.startsWith("__KS_") ||
    key.startsWith("__Ks_") ||
    key.startsWith("__memprof")
  );
}

/** Snapshots the host globals so page-added globalThis properties show as window own properties. */
export function captureWindowGlobalBaseline(): void {
  windowGlobalBaseline = new Set(Reflect.ownKeys(ksGlobal));
}

function pageGlobalDescriptor(
  prop: PropertyKey,
  extensible: boolean,
): PropertyDescriptor | undefined {
  if (!extensible) return undefined;
  const desc = Reflect.getOwnPropertyDescriptor(ksGlobal, prop);
  if (desc === undefined) return undefined;
  if (desc.get !== undefined || desc.set !== undefined) {
    return {
      get: desc.get,
      set: desc.set,
      enumerable: desc.enumerable ?? false,
      configurable: true,
    };
  }
  return {
    value: desc.value,
    writable: desc.writable ?? false,
    enumerable: desc.enumerable ?? false,
    configurable: true,
  };
}

function isOwnedNamedAccessor(desc: PropertyDescriptor | undefined): boolean {
  if (
    desc === undefined ||
    typeof desc.get !== "function" ||
    typeof desc.set !== "function" ||
    namedGetterSource === null ||
    namedSetterSource === null
  ) {
    return false;
  }
  try {
    return (
      origFnToString.call(desc.get) === namedGetterSource &&
      origFnToString.call(desc.set) === namedSetterSource
    );
  } catch {
    return false;
  }
}

/** The named properties object on the global's prototype chain, once installed. */
export function namedPropertiesObject(): object | null {
  return namedProperties?.object ?? null;
}

export function installNamedPropertiesObject(): void {
  const installed = namedProperties;
  if (installed !== null && Object.getPrototypeOf(ksGlobal) === installed.object) {
    // A second document in one isolate keeps the object but none of the old document's names. A
    // name the page made undeletable stays on the object, so a later forget retries it.
    let remaining = 0;
    for (const name of Object.getOwnPropertyNames(installed.object)) {
      const desc = Object.getOwnPropertyDescriptor(installed.object, name);
      if (!isOwnedNamedAccessor(desc)) continue;
      if (!Reflect.deleteProperty(installed.object, name)) remaining += 1;
    }
    installed.count = remaining;
    return;
  }
  const parent = Object.getPrototypeOf(ksGlobal);
  const object = Object.create(parent);
  namedProperties = { object, parent, count: 0 };
  Object.setPrototypeOf(ksGlobal, object);
}

// The wasm id map answers the connected light-tree element that carries an id: shadow-tree ids
// and template contents stay out of it, and no page-replaceable method is involved.
function hasDocumentOwner(name: string): boolean {
  try {
    return dom.getElementById(name) >= 0;
  } catch {
    return false;
  }
}

// The getter resolves through the live id map at read time, so a duplicate id answers the
// connected owner the map reports. An assignment makes a real global that shadows the named
// property, as Chrome's writable named property does, and the accessor stays so deleting that
// global exposes it again; a getter-only accessor would throw TypeError in strict code.
type NamedAccessors = [get: () => unknown, set: (value: unknown) => void];

// Array elements get no inferred name, so the bundle's keepNames helper leaves them alone: an
// own `name` property would put each function in dictionary mode, about 130 bytes apiece.
function namedAccessors(name: string): NamedAccessors {
  return [
    () => namedGlobalValue(name),
    function (this: unknown, value: unknown): void {
      const receiver = typeof this === "object" && this !== null ? this : ksGlobal;
      try {
        Reflect.defineProperty(receiver, name, {
          value,
          writable: true,
          enumerable: true,
          configurable: true,
        });
      } catch {}
    },
  ];
}

// A document can carry tens of thousands of ids, so the accessors print as native through
// their shared source instead of one native-name record per function.
let namedAccessorSourcesMarked = false;

function markNamedAccessorSources([getter, setter]: NamedAccessors): void {
  if (namedAccessorSourcesMarked) return;
  const mark = getInternalState().markNativeSource;
  if (!mark) return;
  mark(getter);
  mark(setter);
  namedAccessorSourcesMarked = true;
}

function installNamedGlobal(name: string, parentKeys?: ReadonlySet<string>): void {
  const props = namedProperties;
  if (props === null || name.length === 0 || origHasOwnProperty.call(props.object, name)) {
    return;
  }
  if (parentKeys ? parentKeys.has(name) : Reflect.has(props.parent, name)) return;
  const accessors = namedAccessors(name);
  markNamedAccessorSources(accessors);
  const [getter, setter] = accessors;
  if (namedGetterSource === null) {
    try {
      namedGetterSource = origFnToString.call(getter);
      namedSetterSource = origFnToString.call(setter);
    } catch {}
  }
  NAMED_PROP_DESC.get = getter;
  NAMED_PROP_DESC.set = setter;
  try {
    Object.defineProperty(props.object, name, NAMED_PROP_DESC);
  } catch {
    // A page can freeze the named properties object or keep a non-configurable same-name
    // property on it. The mutation that asked for the name still applies without it.
    return;
  } finally {
    NAMED_PROP_DESC.get = undefined;
    NAMED_PROP_DESC.set = undefined;
  }
  props.count += 1;
}

// An id installs a name only while the id map holds it, so a shadow-tree or template id never
// gets an accessor and any connected owner keeps a duplicate id visible.
function installOwnedNamedGlobal(name: string): void {
  if (hasDocumentOwner(name)) installNamedGlobal(name);
}

// A name keeps its accessor while any connected element carries that id.
function forgetNamedGlobal(name: string): void {
  const props = namedProperties;
  if (props === null || props.count === 0) return;
  const desc = Object.getOwnPropertyDescriptor(props.object, name);
  if (desc === undefined) return;
  if (hasDocumentOwner(name)) return;
  // A page that replaced the accessor through the prototype keeps its property.
  if (!isOwnedNamedAccessor(desc)) return;
  // A name the page made undeletable stays on the object so a later forget retries it.
  if (Reflect.deleteProperty(props.object, name)) {
    props.count = Math.max(0, props.count - 1);
  }
}

function idAttributeOf(nodeId: number): string | null {
  try {
    return dom.idAttribute(nodeId) ?? null;
  } catch {
    return null;
  }
}

function isConnectedNode(nodeId: number): boolean {
  const docId = getDocId();
  if (docId < 0) return false;
  try {
    return dom.isInclusiveAncestor(docId, nodeId);
  } catch {
    return false;
  }
}

// Few of the subtrees that frameworks remove have an id, and a selector query for each of them to
// find that out costs more than the removal.
function holdsNames(rootId: number): boolean {
  try {
    return (dom.subtreeContent(rootId, false) & HAS_NAMES) !== 0;
  } catch {
    return false;
  }
}

// Descendant ids only: the selector engine scopes to the root and skips it. Read from wasm so a
// page-replaced querySelectorAll is never called.
function subtreeIdNodes(rootId: number): Iterable<number> {
  try {
    return dom.querySelectorAllInSubtree(rootId, "[id]");
  } catch {
    return [];
  }
}

function installNodeNamedGlobal(nodeId: number): void {
  const name = idAttributeOf(nodeId);
  if (name !== null) installOwnedNamedGlobal(name);
}

function forgetNodeNamedGlobal(nodeId: number): void {
  const name = idAttributeOf(nodeId);
  if (name !== null) forgetNamedGlobal(name);
}

function installSubtreeNamedGlobals(rootId: number): void {
  installNodeNamedGlobal(rootId);
  for (const nodeId of subtreeIdNodes(rootId)) installNodeNamedGlobal(nodeId);
}

// The removed subtree still exists in wasm, so its ids are still readable here.
function forgetSubtreeNamedGlobals(rootId: number): void {
  forgetNodeNamedGlobal(rootId);
  for (const nodeId of subtreeIdNodes(rootId)) forgetNodeNamedGlobal(nodeId);
}

function collectParentKeys(parent: object): Set<string> {
  const keys = new Set<string>();
  for (let p: object | null = parent; p !== null; p = Object.getPrototypeOf(p)) {
    for (const key of Reflect.ownKeys(p)) {
      if (typeof key === "string") keys.add(key);
    }
  }
  return keys;
}

// The parsed document's ids, stamped once at build from `dom.startupScan()`.
export function installInitialNamedGlobals(preScannedIds: string): void {
  const props = namedProperties;
  if (props === null || preScannedIds.length === 0) return;
  const parentKeys = collectParentKeys(props.parent);
  const names = preScannedIds.split("\0");
  for (let i = 0; i < names.length; i++) {
    const name = names[i];
    if (name) installNamedGlobal(name, parentKeys);
  }
}

// Insertion is when a detached id's name becomes visible.
export function installConnectedNamedGlobals(rootId: number): void {
  if (namedProperties === null || !isConnectedNode(rootId)) return;
  installSubtreeNamedGlobals(rootId);
}

// One entry for a mutation that can move a name across the document boundary: a connected root
// installs its subtree's ids, a detached one forgets them. With no name installed a detached
// root has nothing to forget, so it skips the subtree query.
export function syncNamedGlobals(rootId: number): void {
  const props = namedProperties;
  if (props === null || !holdsNames(rootId)) return;
  if (isConnectedNode(rootId)) {
    installSubtreeNamedGlobals(rootId);
    return;
  }
  if (props.count === 0) return;
  forgetSubtreeNamedGlobals(rootId);
}

// A dropped subtree's nodes are freed by the drop, so its names are read first and forgotten
// afterwards.
export function captureNamedGlobals(rootId: number, ids: Iterable<number>): string[] {
  const props = namedProperties;
  if (props === null || props.count === 0 || !holdsNames(rootId)) return [];
  const names: string[] = [];
  for (const nodeId of ids) {
    const name = idAttributeOf(nodeId);
    if (name !== null && origHasOwnProperty.call(props.object, name)) names.push(name);
  }
  return names;
}

export function forgetCapturedNamedGlobals(names: readonly string[]): void {
  for (const name of names) forgetNamedGlobal(name);
}

// An id write: the old name may have lost its last owner, and the new one becomes visible.
// `idAttributeOf` reports no id for an empty value, so "" and null both mean "no id".
export function updateNamedGlobal(previousId: string | null, nextId: string | null): void {
  if (previousId !== null) forgetNamedGlobal(previousId);
  if (nextId === null || nextId.length === 0) return;
  installOwnedNamedGlobal(nextId);
}

// The id a node carries now, for a caller that is about to change it.
export function namedGlobalIdOf(nodeId: number): string | null {
  return idAttributeOf(nodeId);
}

// An attribute value read straight from wasm, so a page-replaced getAttribute cannot answer it.
function attributeValueOf(nodeId: number, name: string): string | null {
  try {
    const flat = dom.attributeList(nodeId)?.attributes;
    if (!flat) return null;
    for (let i = 0; i < flat.length; i += 2) {
      if (flat[i] === name) return flat[i + 1];
    }
  } catch {}
  return null;
}

// The value behind a named global, resolved through the wasm id map and the wrapper builder
// document.getElementById uses, so a page-replaced getElementById or getAttribute cannot answer
// for it. Frame names without a matching ID go through the window proxy instead, which scans
// every iframe and would make each bare read O(document).
function namedGlobalValue(name: string): unknown {
  try {
    const nodeId = dom.getElementById(name);
    if (nodeId < 0) return undefined;
    const el = elementFor(nodeId);
    if (!el) return undefined;
    if (el.localName === "iframe" && attributeValueOf(nodeId, "name") === name) {
      const frame: NamedIframe = el;
      return frame.contentWindow ?? undefined;
    }
    return el;
  } catch {
    return undefined;
  }
}

interface NamedIframe {
  getAttribute?(name: string): string | null;
  readonly contentWindow?: unknown;
}
interface IframeRoot {
  querySelectorAll(selector: "iframe"): Iterable<NamedIframe>;
}
let iframesDoc: IframeRoot | null = null;
let iframesSeq = -1;
let iframesList: NamedIframe[] = [];
function documentIframes(doc: IframeRoot): NamedIframe[] {
  const seq = ksState().childSeq | 0;
  if (doc !== iframesDoc || seq !== iframesSeq) {
    iframesList = Array.from(doc.querySelectorAll("iframe"));
    iframesDoc = doc;
    iframesSeq = seq;
  }
  return iframesList;
}

type NamedIframeAccess = { matched: false } | { matched: true; value: unknown };

function namedIframeAccess(doc: IframeRoot, prop: string): NamedIframeAccess {
  for (const iframe of documentIframes(doc)) {
    try {
      if (iframe.getAttribute?.("name") === prop) {
        return { matched: true, value: iframe.contentWindow ?? undefined };
      }
    } catch {}
  }
  return { matched: false };
}

function namedAccess(prop: PropertyKey) {
  if (typeof prop !== "string" || prop.length === 0) return undefined;
  if (/^\d+$/.test(prop)) {
    try {
      const doc = documentImpl;
      const iframes = doc?.querySelectorAll ? documentIframes(doc) : undefined;
      const el = iframes ? iframes[Number(prop)] : undefined;
      return el ? (el.contentWindow ?? undefined) : undefined;
    } catch {
      return undefined;
    }
  }
  if (/^[_$]/.test(prop)) return undefined;
  try {
    const doc = documentImpl;
    if (doc?.querySelectorAll) {
      // A frame name resolves to its window before element lookup; an iframe ID alone still
      // resolves to the element, as in Chrome.
      const iframe = namedIframeAccess(doc, prop);
      if (iframe.matched) return iframe.value;
    }
    if (doc && typeof doc.getElementById === "function") {
      const el = doc.getElementById(prop);
      if (el) return el;
    }
  } catch {}
  return undefined;
}

const KS_NO_BIND = Symbol("ks-no-bind");
function markNoBind<F extends object>(fn: F, idlName?: string): F {
  try {
    Reflect.set(fn, KS_NO_BIND, true);
  } catch {}
  if (idlName) {
    try {
      Object.defineProperty(fn, "name", {
        value: idlName,
        writable: false,
        enumerable: false,
        configurable: true,
      });
    } catch {}
  }
  return fn;
}

function assertWindowReceiver(self: unknown) {
  if (self === null || self === undefined) return;
  if (self === stateWindowObj || self === windowProxy || self === ksGlobal) return;
  throw new TypeError("Illegal invocation");
}
