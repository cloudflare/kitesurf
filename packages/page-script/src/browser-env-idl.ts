// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL interfaces for the browser-environment objects a page realm exposes: history,
// navigator, screen, visual viewport and the legacy plugin model. A realm builds its own
// classes because VisualViewport binds to that realm's EventTarget, and every member keeps the
// receiver and argument-count checks the IDL conformance harness grades.

const INTERNAL_CONSTRUCT = Symbol("kitesurfBrowserEnvInternalConstruct");
const ILLEGAL_INVOCATION = "Illegal invocation";
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";
const isPrototypeOf = Object.prototype.isPrototypeOf;

export const TRANSIENT_ACTIVATION_DURATION_MS = 5000;

export interface UserActivationTracker {
  notifyActivation(): void;
  consumeTransientActivation(): boolean;
  reset(): void;
  readonly hasBeenActive: boolean;
  readonly isActive: boolean;
}

export function createUserActivationTracker(now?: () => number): UserActivationTracker {
  const clock = now ?? Date.now;
  let everActivated = false;
  let lastActivatedAt: number | null = null;

  const transientlyActive = (): boolean => {
    if (lastActivatedAt === null) return false;
    const elapsed = clock() - lastActivatedAt;
    return elapsed >= 0 && elapsed < TRANSIENT_ACTIVATION_DURATION_MS;
  };

  return {
    notifyActivation(): void {
      everActivated = true;
      lastActivatedAt = clock();
    },
    consumeTransientActivation(): boolean {
      if (!transientlyActive()) return false;
      lastActivatedAt = null;
      return true;
    },
    reset(): void {
      everActivated = false;
      lastActivatedAt = null;
    },
    get hasBeenActive(): boolean {
      return everActivated;
    },
    get isActive(): boolean {
      return transientlyActive();
    },
  };
}

export interface HistoryBackend {
  readonly length: number;
  scrollRestoration: "auto" | "manual";
  readonly state: unknown;
  go(delta?: number): void;
  back(): void;
  forward(): void;
  pushState(data: unknown, unused: string, url?: string | null): void;
  replaceState(data: unknown, unused: string, url?: string | null): void;
}

export interface NavigatorHost {
  getUserAgent(): string;
  getPlatform?(): string;
  getLanguage?(): string;
  getLanguages?(): readonly string[];
  getOnLine?(): boolean;
  getCookieEnabled?(): boolean;
  getMaxTouchPoints?(): number;
  getHardwareConcurrency?(): number;
  getPdfViewerEnabled?(): boolean;
  getVendor?(): string;
  getCurrentUrl?(): string;
  sendBeacon?(url: string, data?: unknown): boolean;
}

export interface ScreenHost {
  getWidth(): number;
  getHeight(): number;
  getAvailWidth?(): number;
  getAvailHeight?(): number;
  getColorDepth?(): number;
  getPixelDepth?(): number;
}

export interface VisualViewportHost {
  getWidth(): number;
  getHeight(): number;
  getPageLeft(): number;
  getPageTop(): number;
  getOffsetLeft?(): number;
  getOffsetTop?(): number;
  getScale?(): number;
}

export interface BrowserEnvEventTarget {
  addEventListener(type: any, listener: any, options?: any): void;
  removeEventListener(type: any, listener: any, options?: any): void;
  dispatchEvent(event: any): boolean;
}

export interface BrowserEnvDeps {
  EventTarget: { new (): BrowserEnvEventTarget; readonly prototype: BrowserEnvEventTarget };
  activationTracker?: UserActivationTracker;
  isSecureContext?: boolean;
}

export interface BrowserEnvIdl {
  readonly interfaces: {
    readonly History: Function;
    readonly Navigator: Function;
    readonly Plugin: Function;
    readonly PluginArray: Function;
    readonly MimeType: Function;
    readonly MimeTypeArray: Function;
    readonly BarProp: Function;
    readonly External: Function;
    readonly Screen: Function;
    readonly VisualViewport: Function;
    readonly UserActivation: Function;
  };
  readonly activationTracker: UserActivationTracker;
  createHistory(backend: HistoryBackend): object;
  createNavigator(host: NavigatorHost): object;
  createScreen(host: ScreenHost): object;
  createVisualViewport(host: VisualViewportHost): BrowserEnvEventTarget;
  createBarProp(visible?: boolean): object;
  createExternal(): object;
}

type EnvConstructor = Function & { readonly prototype: object };
type EnvParent = { readonly prototype: object };
type EnvMethod = (this: unknown, ...args: unknown[]) => unknown;

interface EnvInterfaceMeta {
  readonly name: string;
  readonly parent?: EnvParent;
  readonly methodLengths?: Readonly<Record<string, number>>;
}

function protoOf(ctor: EnvConstructor): object {
  return ctor.prototype;
}

// Every interface object is callable only with the module-private token, so `new C()` throws.
function makeInterface(
  name: string,
  initialize?: (newTarget: Function) => unknown,
): EnvConstructor {
  const ctor = function (this: unknown, token?: unknown): unknown {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError(ILLEGAL_CONSTRUCTOR);
    return initialize?.(new.target ?? ctor);
  };
  Object.defineProperty(ctor, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  return ctor;
}

function constructInterface(ctor: EnvConstructor): object {
  return Reflect.construct(ctor, [INTERNAL_CONSTRUCT]);
}

function defineGetter(proto: object, name: string, get: EnvMethod): void {
  Object.defineProperty(proto, name, { get, configurable: true, enumerable: true });
}

function defineAccessor(proto: object, name: string, get: EnvMethod, set: EnvMethod): void {
  Object.defineProperty(proto, name, { get, set, configurable: true, enumerable: true });
}

function defineMethod(proto: object, name: string, method: EnvMethod): void {
  Object.defineProperty(proto, name, {
    value: method,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}

function defineIterator(proto: object, itemsOf: (receiver: unknown) => readonly object[]): void {
  Object.defineProperty(proto, Symbol.iterator, {
    value: function (this: unknown): Iterator<object> {
      return itemsOf(this)[Symbol.iterator]();
    },
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function hasBrand(proto: object, receiver: unknown): boolean {
  return isPrototypeOf.call(proto, receiver as object);
}

function brandGetter(proto: object, name: string, get: EnvMethod): EnvMethod {
  const branded = function (this: unknown): unknown {
    if (!hasBrand(proto, this)) throw new TypeError(ILLEGAL_INVOCATION);
    return get.call(this);
  };
  Object.defineProperty(branded, "name", { value: `get ${name}`, configurable: true });
  return branded;
}

function brandSetter(proto: object, name: string, set: EnvMethod): EnvMethod {
  const branded = function (this: unknown, value?: unknown): void {
    if (!hasBrand(proto, this)) throw new TypeError(ILLEGAL_INVOCATION);
    set.call(this, value);
  };
  Object.defineProperty(branded, "name", { value: `set ${name}`, configurable: true });
  return branded;
}

function brandMethod(proto: object, name: string, method: EnvMethod, required: number): EnvMethod {
  const branded = function (this: unknown, ...args: unknown[]): unknown {
    if (!hasBrand(proto, this)) throw new TypeError(ILLEGAL_INVOCATION);
    if (args.length < required) {
      throw new TypeError(
        `Failed to execute '${name}': ${required} argument(s) required, but only ${args.length} present.`,
      );
    }
    return method.apply(this, args);
  };
  Object.defineProperty(branded, "name", { value: name, configurable: true });
  Object.defineProperty(branded, "length", { value: required, configurable: true });
  return branded;
}

function brandedDescriptor(
  proto: object,
  key: string,
  descriptor: PropertyDescriptor,
  methodLengths: Readonly<Record<string, number>>,
): PropertyDescriptor {
  const get = descriptor.get;
  const set = descriptor.set;
  if (get !== undefined || set !== undefined) {
    return {
      configurable: true,
      enumerable: true,
      ...(get === undefined ? {} : { get: brandGetter(proto, key, get) }),
      ...(set === undefined ? {} : { set: brandSetter(proto, key, set) }),
    };
  }
  const value = descriptor.value;
  if (typeof value === "function") {
    return {
      value: brandMethod(proto, key, value, methodLengths[key] ?? 0),
      writable: true,
      configurable: true,
      enumerable: true,
    };
  }
  return { ...descriptor, enumerable: true, configurable: true };
}

// Shapes one interface object the way the IDL harness grades it: name, length, class string,
// parent chain, and enumerable members behind receiver brand checks.
function finalizeEnvInterface(ctor: EnvConstructor, meta: EnvInterfaceMeta): void {
  const proto = protoOf(ctor);
  Object.defineProperty(ctor, "name", {
    value: meta.name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(ctor, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: meta.name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const parent = meta.parent;
  if (parent !== undefined) {
    Object.setPrototypeOf(ctor, parent);
    Object.setPrototypeOf(proto, parent.prototype);
  }
  const methodLengths = meta.methodLengths ?? {};
  for (const key of Object.getOwnPropertyNames(proto)) {
    if (key === "constructor" || key.startsWith("_")) continue;
    const descriptor = Object.getOwnPropertyDescriptor(proto, key);
    if (descriptor === undefined) continue;
    Object.defineProperty(proto, key, brandedDescriptor(proto, key, descriptor, methodLengths));
  }
}

function stateOf<T>(states: WeakMap<object, T>, receiver: unknown): T {
  if (receiver === null || (typeof receiver !== "object" && typeof receiver !== "function")) {
    throw new TypeError(ILLEGAL_INVOCATION);
  }
  const state = states.get(receiver);
  if (state === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return state;
}

function indexFromKey(key: string): number | null {
  if (key === "") return null;
  const index = Number(key);
  return Number.isInteger(index) && index >= 0 && String(index) === key ? index : null;
}

interface CollectionState {
  readonly items: readonly object[];
  readonly names: readonly string[];
}

// Indexed and named properties are Proxy-only, so the instance stays free of own state.
function indexedCollection<T extends object>(instance: T, content: CollectionState): T {
  const { items, names } = content;
  return new Proxy(instance, {
    get(target, key, receiver) {
      if (typeof key === "string") {
        const index = indexFromKey(key);
        if (index !== null) return items[index];
        if (key !== "length" && !(key in target)) {
          const named = names.indexOf(key);
          if (named >= 0) return items[named];
        }
      }
      return Reflect.get(target, key, receiver);
    },
    has(target, key) {
      if (typeof key === "string") {
        const index = indexFromKey(key);
        if (index !== null) return index < items.length;
        if (key === "length") return true;
        if (names.includes(key)) return true;
      }
      return Reflect.has(target, key);
    },
    set(target, key, value, receiver) {
      if (typeof key === "string") {
        if (indexFromKey(key) !== null || key === "length" || names.includes(key)) return false;
      }
      return Reflect.set(target, key, value, receiver);
    },
    ownKeys(target) {
      const keys: (string | symbol)[] = [];
      for (let index = 0; index < items.length; index++) keys.push(String(index));
      for (const name of names) if (!keys.includes(name)) keys.push(name);
      for (const key of Reflect.ownKeys(target)) if (!keys.includes(key)) keys.push(key);
      return keys;
    },
    getOwnPropertyDescriptor(target, key) {
      if (typeof key === "string") {
        const index = indexFromKey(key);
        const item = index === null ? undefined : items[index];
        if (item !== undefined) {
          return { value: item, writable: false, enumerable: true, configurable: true };
        }
        const named = names.indexOf(key);
        if (named >= 0) {
          return { value: items[named], writable: false, enumerable: false, configurable: true };
        }
      }
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
  });
}

// Plugin, PluginArray and MimeTypeArray all expose length/item/namedItem plus iteration.
function defineCollectionMembers(proto: object, states: WeakMap<object, CollectionState>): void {
  defineGetter(proto, "length", function (this: unknown): number {
    return stateOf(states, this).items.length;
  });
  defineMethod(proto, "item", function (this: unknown, index?: unknown): object | null {
    return stateOf(states, this).items[Number(index) >>> 0] ?? null;
  });
  defineMethod(proto, "namedItem", function (this: unknown, name?: unknown): object | null {
    const state = stateOf(states, this);
    return state.items[state.names.indexOf(String(name))] ?? null;
  });
  defineIterator(proto, (receiver) => stateOf(states, receiver).items);
}

function buildUserActivationInterface(tracker: UserActivationTracker): {
  UserActivation: EnvConstructor;
  createUserActivation(): object;
} {
  const states = new WeakMap<object, UserActivationTracker>();
  const UserActivation = makeInterface("UserActivation");
  const proto = protoOf(UserActivation);

  defineGetter(proto, "hasBeenActive", function (this: unknown): boolean {
    return stateOf(states, this).hasBeenActive;
  });
  defineGetter(proto, "isActive", function (this: unknown): boolean {
    return stateOf(states, this).isActive;
  });
  finalizeEnvInterface(UserActivation, { name: "UserActivation" });

  return {
    UserActivation,
    createUserActivation(): object {
      const instance = constructInterface(UserActivation);
      states.set(instance, tracker);
      return instance;
    },
  };
}

function buildHistoryInterface(): {
  History: EnvConstructor;
  createHistory(backend: HistoryBackend): object;
} {
  const states = new WeakMap<object, HistoryBackend>();
  const History = makeInterface("History");
  const proto = protoOf(History);

  defineGetter(proto, "length", function (this: unknown): number {
    return stateOf(states, this).length;
  });
  defineGetter(proto, "state", function (this: unknown): unknown {
    return stateOf(states, this).state;
  });
  defineAccessor(
    proto,
    "scrollRestoration",
    function (this: unknown): "auto" | "manual" {
      return stateOf(states, this).scrollRestoration;
    },
    function (this: unknown, value?: unknown): void {
      // Enum setter: values outside the enum are ignored, not rejected.
      if (value !== "auto" && value !== "manual") return;
      stateOf(states, this).scrollRestoration = value;
    },
  );
  defineMethod(proto, "go", function (this: unknown, delta?: unknown): void {
    const backend = stateOf(states, this);
    if (delta === undefined) backend.go();
    else backend.go(Number(delta));
  });
  defineMethod(proto, "back", function (this: unknown): void {
    stateOf(states, this).back();
  });
  defineMethod(proto, "forward", function (this: unknown): void {
    stateOf(states, this).forward();
  });
  defineMethod(
    proto,
    "pushState",
    function (this: unknown, data?: unknown, unused?: unknown, url?: unknown): void {
      stateOf(states, this).pushState(data, String(unused), optionalUrl(url));
    },
  );
  defineMethod(
    proto,
    "replaceState",
    function (this: unknown, data?: unknown, unused?: unknown, url?: unknown): void {
      stateOf(states, this).replaceState(data, String(unused), optionalUrl(url));
    },
  );
  finalizeEnvInterface(History, {
    name: "History",
    methodLengths: { go: 0, back: 0, forward: 0, pushState: 2, replaceState: 2 },
  });

  return {
    History,
    createHistory(backend: HistoryBackend): object {
      const instance = constructInterface(History);
      states.set(instance, backend);
      return instance;
    },
  };
}

function optionalUrl(url: unknown): string | null {
  return url === undefined || url === null ? null : String(url);
}

interface MimeTypeEntry {
  readonly type: string;
  readonly description: string;
  readonly suffixes: string;
}

interface MimeTypeState {
  readonly entry: MimeTypeEntry;
  plugin: object | null;
}

interface PluginState extends CollectionState {
  readonly name: string;
  readonly description: string;
  readonly filename: string;
}

interface PluginArrays {
  readonly plugins: object;
  readonly mimeTypes: object;
}

interface PluginModel {
  readonly Plugin: EnvConstructor;
  readonly PluginArray: EnvConstructor;
  readonly MimeType: EnvConstructor;
  readonly MimeTypeArray: EnvConstructor;
  createArrays(pdfViewerEnabled: boolean): PluginArrays;
}

// The hard-coded list browsers expose when the PDF viewer is enabled; see the WPT test
// html/webappapis/system-state-and-capabilities/the-navigator-object/plugins-and-mimetypes.html.
const PDF_VIEWER_PLUGIN_NAMES = [
  "PDF Viewer",
  "Chrome PDF Viewer",
  "Chromium PDF Viewer",
  "Microsoft Edge PDF Viewer",
  "WebKit built-in PDF",
] as const;
const PDF_VIEWER_DESCRIPTION = "Portable Document Format";
const PDF_VIEWER_FILENAME = "internal-pdf-viewer";
const PDF_VIEWER_MIME_TYPES: readonly MimeTypeEntry[] = [
  { type: "application/pdf", description: PDF_VIEWER_DESCRIPTION, suffixes: "pdf" },
  { type: "text/pdf", description: PDF_VIEWER_DESCRIPTION, suffixes: "pdf" },
];

function buildPluginModel(): PluginModel {
  const mimeTypeStates = new WeakMap<object, MimeTypeState>();
  const pluginStates = new WeakMap<object, PluginState>();
  const pluginArrayStates = new WeakMap<object, CollectionState>();
  const mimeTypeArrayStates = new WeakMap<object, CollectionState>();

  const MimeType = makeInterface("MimeType");
  const mimeTypeProto = protoOf(MimeType);
  defineGetter(mimeTypeProto, "type", function (this: unknown): string {
    return stateOf(mimeTypeStates, this).entry.type;
  });
  defineGetter(mimeTypeProto, "description", function (this: unknown): string {
    return stateOf(mimeTypeStates, this).entry.description;
  });
  defineGetter(mimeTypeProto, "suffixes", function (this: unknown): string {
    return stateOf(mimeTypeStates, this).entry.suffixes;
  });
  defineGetter(mimeTypeProto, "enabledPlugin", function (this: unknown): object | null {
    return stateOf(mimeTypeStates, this).plugin;
  });
  finalizeEnvInterface(MimeType, { name: "MimeType" });

  const Plugin = makeInterface("Plugin");
  const pluginProto = protoOf(Plugin);
  defineGetter(pluginProto, "name", function (this: unknown): string {
    return stateOf(pluginStates, this).name;
  });
  defineGetter(pluginProto, "description", function (this: unknown): string {
    return stateOf(pluginStates, this).description;
  });
  defineGetter(pluginProto, "filename", function (this: unknown): string {
    return stateOf(pluginStates, this).filename;
  });
  defineCollectionMembers(pluginProto, pluginStates);
  finalizeEnvInterface(Plugin, { name: "Plugin", methodLengths: { item: 1, namedItem: 1 } });

  const PluginArray = makeInterface("PluginArray");
  const pluginArrayProto = protoOf(PluginArray);
  defineCollectionMembers(pluginArrayProto, pluginArrayStates);
  defineMethod(pluginArrayProto, "refresh", function (this: unknown): void {
    // Legacy no-op; the lookup still enforces the receiver brand.
    stateOf(pluginArrayStates, this);
  });
  finalizeEnvInterface(PluginArray, {
    name: "PluginArray",
    methodLengths: { refresh: 0, item: 1, namedItem: 1 },
  });

  const MimeTypeArray = makeInterface("MimeTypeArray");
  const mimeTypeArrayProto = protoOf(MimeTypeArray);
  defineCollectionMembers(mimeTypeArrayProto, mimeTypeArrayStates);
  finalizeEnvInterface(MimeTypeArray, {
    name: "MimeTypeArray",
    methodLengths: { item: 1, namedItem: 1 },
  });

  const createMimeType = (entry: MimeTypeEntry): object => {
    const instance = constructInterface(MimeType);
    mimeTypeStates.set(instance, { entry, plugin: null });
    return instance;
  };

  const createArrays = (pdfViewerEnabled: boolean): PluginArrays => {
    const mimeTypes = pdfViewerEnabled ? PDF_VIEWER_MIME_TYPES.map(createMimeType) : [];
    const mimeTypeNames = pdfViewerEnabled ? PDF_VIEWER_MIME_TYPES.map((entry) => entry.type) : [];
    const pluginDrafts = pdfViewerEnabled
      ? PDF_VIEWER_PLUGIN_NAMES.map((name) => ({
          instance: constructInterface(Plugin),
          state: {
            name,
            description: PDF_VIEWER_DESCRIPTION,
            filename: PDF_VIEWER_FILENAME,
            items: mimeTypes,
            names: mimeTypeNames,
          },
        }))
      : [];
    const plugins = pluginDrafts.map(({ instance, state }) => {
      pluginStates.set(instance, state);
      const proxy = indexedCollection(instance, state);
      pluginStates.set(proxy, state);
      return proxy;
    });
    for (const mimeType of mimeTypes) {
      stateOf(mimeTypeStates, mimeType).plugin = plugins[0] ?? null;
    }
    const pluginContent: CollectionState = {
      items: plugins,
      names: pluginDrafts.map(({ state }) => state.name),
    };
    const mimeTypeContent: CollectionState = { items: mimeTypes, names: mimeTypeNames };
    return {
      plugins: indexStatefulCollection(PluginArray, pluginArrayStates, pluginContent),
      mimeTypes: indexStatefulCollection(MimeTypeArray, mimeTypeArrayStates, mimeTypeContent),
    };
  };

  return { Plugin, PluginArray, MimeType, MimeTypeArray, createArrays };
}

function indexStatefulCollection(
  ctor: EnvConstructor,
  states: WeakMap<object, CollectionState>,
  content: CollectionState,
): object {
  const instance = constructInterface(ctor);
  states.set(instance, content);
  const proxy = indexedCollection(instance, content);
  states.set(proxy, content);
  return proxy;
}

const SAFE_PROTOCOL_SCHEMES = new Set([
  "bitcoin",
  "ftp",
  "ftps",
  "geo",
  "im",
  "irc",
  "ircs",
  "magnet",
  "mailto",
  "matrix",
  "mms",
  "news",
  "nntp",
  "openpgp4fpr",
  "sftp",
  "sip",
  "sms",
  "smsto",
  "ssh",
  "tel",
  "urn",
  "webcal",
  "wtai",
  "xmpp",
]);
const WEB_SCHEME = /^web\+[a-z]+$/;

function checkProtocolHandler(
  host: NavigatorHost,
  method: string,
  scheme: unknown,
  url: unknown,
): void {
  const normalizedScheme = String(scheme).toLowerCase();
  if (!SAFE_PROTOCOL_SCHEMES.has(normalizedScheme) && !WEB_SCHEME.test(normalizedScheme)) {
    throw new DOMException("The scheme is not permitted.", "SecurityError");
  }
  const template = String(url);
  if (!template.includes("%s")) {
    throw new DOMException(
      `Failed to execute '${method}' on 'Navigator': The URL '${template}' does not contain '%s'.`,
      "SyntaxError",
    );
  }
  const currentUrl = host.getCurrentUrl?.();
  let base: URL | null = null;
  if (currentUrl !== undefined) {
    try {
      base = new URL(currentUrl);
    } catch {
      base = null;
    }
  }
  let resolved: URL;
  try {
    resolved = base === null ? new URL(template) : new URL(template, base.href);
  } catch {
    throw new DOMException(
      `Failed to execute '${method}' on 'Navigator': The URL '${template}' could not be parsed.`,
      "SyntaxError",
    );
  }
  if (resolved.protocol !== "http:" && resolved.protocol !== "https:") {
    throw new DOMException(
      `Failed to execute '${method}' on 'Navigator': The URL scheme must be http or https.`,
      "SecurityError",
    );
  }
  if (base !== null && (base.protocol === "http:" || base.protocol === "https:")) {
    if (resolved.origin !== base.origin) {
      throw new DOMException(
        `Failed to execute '${method}' on 'Navigator': The URL must be same-origin with the document.`,
        "SecurityError",
      );
    }
  }
}

interface NavigatorState {
  readonly host: NavigatorHost;
  userActivation: object | null;
  arrays: PluginArrays | null;
  languages: readonly string[] | null;
}

function languageOf(host: NavigatorHost): string {
  return host.getLanguage?.() ?? "en-US";
}

function sameStrings(left: readonly string[], right: readonly string[]): boolean {
  if (left.length !== right.length) return false;
  for (let index = 0; index < left.length; index++) {
    if (left[index] !== right[index]) return false;
  }
  return true;
}

function buildNavigatorInterface(
  createUserActivation: () => object,
  pluginModel: PluginModel,
  isSecureContext: boolean,
): { Navigator: EnvConstructor; createNavigator(host: NavigatorHost): object } {
  const states = new WeakMap<object, NavigatorState>();
  const Navigator = makeInterface("Navigator");
  const proto = protoOf(Navigator);

  const arraysOf = (state: NavigatorState): PluginArrays => {
    state.arrays ??= pluginModel.createArrays(state.host.getPdfViewerEnabled?.() === true);
    return state.arrays;
  };

  defineGetter(proto, "userActivation", function (this: unknown): object {
    const state = stateOf(states, this);
    state.userActivation ??= createUserActivation();
    return state.userActivation;
  });
  defineGetter(proto, "maxTouchPoints", function (this: unknown): number {
    return stateOf(states, this).host.getMaxTouchPoints?.() ?? 0;
  });
  defineGetter(proto, "appCodeName", function (): string {
    return "Mozilla";
  });
  defineGetter(proto, "appName", function (): string {
    return "Netscape";
  });
  defineGetter(proto, "appVersion", function (this: unknown): string {
    const userAgent = stateOf(states, this).host.getUserAgent();
    return userAgent.startsWith("Mozilla/")
      ? userAgent.slice("Mozilla/".length)
      : userAgent || "5.0";
  });
  defineGetter(proto, "platform", function (this: unknown): string {
    return stateOf(states, this).host.getPlatform?.() ?? "";
  });
  defineGetter(proto, "product", function (): string {
    return "Gecko";
  });
  defineGetter(proto, "productSub", function (): string {
    return "20030107";
  });
  defineGetter(proto, "userAgent", function (this: unknown): string {
    return stateOf(states, this).host.getUserAgent();
  });
  defineGetter(proto, "vendor", function (this: unknown): string {
    return stateOf(states, this).host.getVendor?.() ?? "";
  });
  defineGetter(proto, "vendorSub", function (): string {
    return "";
  });
  defineGetter(proto, "oscpu", function (): string {
    return "";
  });
  defineGetter(proto, "language", function (this: unknown): string {
    return languageOf(stateOf(states, this).host);
  });
  defineGetter(proto, "languages", function (this: unknown): readonly string[] {
    const state = stateOf(states, this);
    const next = state.host.getLanguages?.() ?? [languageOf(state.host)];
    const cached = state.languages;
    if (cached !== null && sameStrings(cached, next)) return cached;
    const frozen = Object.freeze([...next]);
    state.languages = frozen;
    return frozen;
  });
  defineGetter(proto, "onLine", function (this: unknown): boolean {
    return stateOf(states, this).host.getOnLine?.() ?? true;
  });
  defineGetter(proto, "cookieEnabled", function (this: unknown): boolean {
    return stateOf(states, this).host.getCookieEnabled?.() ?? false;
  });
  defineGetter(proto, "plugins", function (this: unknown): object {
    return arraysOf(stateOf(states, this)).plugins;
  });
  defineGetter(proto, "mimeTypes", function (this: unknown): object {
    return arraysOf(stateOf(states, this)).mimeTypes;
  });
  defineGetter(proto, "pdfViewerEnabled", function (this: unknown): boolean {
    return stateOf(states, this).host.getPdfViewerEnabled?.() ?? false;
  });
  defineGetter(proto, "hardwareConcurrency", function (this: unknown): number {
    return stateOf(states, this).host.getHardwareConcurrency?.() ?? 4;
  });
  defineMethod(proto, "taintEnabled", function (): boolean {
    return false;
  });
  defineMethod(proto, "javaEnabled", function (): boolean {
    return false;
  });
  const methodLengths: Record<string, number> = {
    taintEnabled: 0,
    javaEnabled: 0,
    sendBeacon: 1,
  };
  if (isSecureContext) {
    defineMethod(
      proto,
      "registerProtocolHandler",
      function (this: unknown, scheme?: unknown, url?: unknown): void {
        checkProtocolHandler(stateOf(states, this).host, "registerProtocolHandler", scheme, url);
      },
    );
    defineMethod(
      proto,
      "unregisterProtocolHandler",
      function (this: unknown, scheme?: unknown, url?: unknown): void {
        checkProtocolHandler(stateOf(states, this).host, "unregisterProtocolHandler", scheme, url);
      },
    );
    methodLengths.registerProtocolHandler = 2;
    methodLengths.unregisterProtocolHandler = 2;
  }
  defineMethod(
    proto,
    "sendBeacon",
    function (this: unknown, url?: unknown, data?: unknown): boolean {
      const host = stateOf(states, this).host;
      const target = String(url);
      if (host.sendBeacon !== undefined) return host.sendBeacon(target, data);
      new URL(target, host.getCurrentUrl?.());
      return true;
    },
  );
  finalizeEnvInterface(Navigator, {
    name: "Navigator",
    methodLengths,
  });

  return {
    Navigator,
    createNavigator(host: NavigatorHost): object {
      const instance = constructInterface(Navigator);
      states.set(instance, { host, userActivation: null, arrays: null, languages: null });
      return instance;
    },
  };
}

interface ScreenState {
  readonly host: ScreenHost;
  orientation: object | null;
}

function widthOf(host: ScreenHost): number {
  return host.getWidth();
}

function heightOf(host: ScreenHost): number {
  return host.getHeight();
}

function createScreenOrientation(width: number, height: number): object {
  return {
    type: height >= width ? "portrait-primary" : "landscape-primary",
    angle: 0,
    addEventListener(): void {},
    removeEventListener(): void {},
  };
}

function buildScreenInterface(): {
  Screen: EnvConstructor;
  createScreen(host: ScreenHost): object;
} {
  const states = new WeakMap<object, ScreenState>();
  const Screen = makeInterface("Screen");
  const proto = protoOf(Screen);

  defineGetter(proto, "availWidth", function (this: unknown): number {
    const host = stateOf(states, this).host;
    return host.getAvailWidth?.() ?? widthOf(host);
  });
  defineGetter(proto, "availHeight", function (this: unknown): number {
    const host = stateOf(states, this).host;
    return host.getAvailHeight?.() ?? heightOf(host);
  });
  defineGetter(proto, "width", function (this: unknown): number {
    return widthOf(stateOf(states, this).host);
  });
  defineGetter(proto, "height", function (this: unknown): number {
    return heightOf(stateOf(states, this).host);
  });
  defineGetter(proto, "colorDepth", function (this: unknown): number {
    return stateOf(states, this).host.getColorDepth?.() ?? 24;
  });
  defineGetter(proto, "pixelDepth", function (this: unknown): number {
    return stateOf(states, this).host.getPixelDepth?.() ?? 24;
  });
  defineGetter(proto, "orientation", function (this: unknown): object {
    const state = stateOf(states, this);
    state.orientation ??= createScreenOrientation(widthOf(state.host), heightOf(state.host));
    return state.orientation;
  });
  finalizeEnvInterface(Screen, { name: "Screen" });

  return {
    Screen,
    createScreen(host: ScreenHost): object {
      const instance = constructInterface(Screen);
      states.set(instance, { host, orientation: null });
      return instance;
    },
  };
}

interface VisualViewportState {
  readonly host: VisualViewportHost;
  readonly target: EventTarget;
  readonly handlers: Map<string, EventListener>;
}

function setEventHandler(state: VisualViewportState, type: string, value: unknown): void {
  const previous = state.handlers.get(type);
  if (previous !== undefined) {
    state.target.removeEventListener(type, previous);
    state.handlers.delete(type);
  }
  if (typeof value !== "function") return;
  const handler = value as EventListener;
  state.target.addEventListener(type, handler);
  state.handlers.set(type, handler);
}

function buildVisualViewportInterface(EventTargetClass: BrowserEnvDeps["EventTarget"]): {
  VisualViewport: EnvConstructor;
  createVisualViewport(host: VisualViewportHost): BrowserEnvEventTarget;
} {
  const states = new WeakMap<object, VisualViewportState>();
  const VisualViewport = makeInterface("VisualViewport", (newTarget) =>
    Reflect.construct(EventTargetClass, [], newTarget),
  );
  const proto = protoOf(VisualViewport);

  defineGetter(proto, "offsetLeft", function (this: unknown): number {
    return stateOf(states, this).host.getOffsetLeft?.() ?? 0;
  });
  defineGetter(proto, "offsetTop", function (this: unknown): number {
    return stateOf(states, this).host.getOffsetTop?.() ?? 0;
  });
  defineGetter(proto, "pageLeft", function (this: unknown): number {
    return stateOf(states, this).host.getPageLeft();
  });
  defineGetter(proto, "pageTop", function (this: unknown): number {
    return stateOf(states, this).host.getPageTop();
  });
  defineGetter(proto, "width", function (this: unknown): number {
    return stateOf(states, this).host.getWidth();
  });
  defineGetter(proto, "height", function (this: unknown): number {
    return stateOf(states, this).host.getHeight();
  });
  defineGetter(proto, "scale", function (this: unknown): number {
    return stateOf(states, this).host.getScale?.() ?? 1;
  });
  for (const [property, type] of [
    ["onresize", "resize"],
    ["onscroll", "scroll"],
    ["onscrollend", "scrollend"],
  ] as const) {
    defineAccessor(
      proto,
      property,
      function (this: unknown): EventListener | null {
        return stateOf(states, this).handlers.get(type) ?? null;
      },
      function (this: unknown, value?: unknown): void {
        setEventHandler(stateOf(states, this), type, value);
      },
    );
  }
  finalizeEnvInterface(VisualViewport, { name: "VisualViewport", parent: EventTargetClass });

  return {
    VisualViewport,
    createVisualViewport(host: VisualViewportHost): EventTarget {
      const instance = constructInterface(VisualViewport) as EventTarget;
      states.set(instance, { host, target: instance, handlers: new Map() });
      return instance;
    },
  };
}

function buildBarPropInterface(): {
  BarProp: EnvConstructor;
  createBarProp(visible?: boolean): object;
} {
  const states = new WeakMap<object, boolean>();
  const BarProp = makeInterface("BarProp");
  const proto = protoOf(BarProp);

  defineGetter(proto, "visible", function (this: unknown): boolean {
    return stateOf(states, this);
  });
  finalizeEnvInterface(BarProp, { name: "BarProp" });

  return {
    BarProp,
    createBarProp(visible = true): object {
      const instance = constructInterface(BarProp);
      states.set(instance, visible);
      return instance;
    },
  };
}

function buildExternalInterface(): {
  External: EnvConstructor;
  createExternal(): object;
} {
  const External = makeInterface("External");
  const proto = protoOf(External);

  // Both are legacy no-ops taking no arguments.
  defineMethod(proto, "AddSearchProvider", function (): void {});
  defineMethod(proto, "IsSearchProviderInstalled", function (): void {});
  finalizeEnvInterface(External, {
    name: "External",
    methodLengths: { AddSearchProvider: 0, IsSearchProviderInstalled: 0 },
  });

  return {
    External,
    createExternal(): object {
      return constructInterface(External);
    },
  };
}

export function createBrowserEnvIdl(deps: BrowserEnvDeps): BrowserEnvIdl {
  const activationTracker = deps.activationTracker ?? createUserActivationTracker();
  const userActivation = buildUserActivationInterface(activationTracker);
  const pluginModel = buildPluginModel();
  const navigator = buildNavigatorInterface(
    userActivation.createUserActivation,
    pluginModel,
    deps.isSecureContext !== false,
  );
  const history = buildHistoryInterface();
  const screen = buildScreenInterface();
  const visualViewport = buildVisualViewportInterface(deps.EventTarget);
  const barProp = buildBarPropInterface();
  const external = buildExternalInterface();

  return {
    interfaces: {
      History: history.History,
      Navigator: navigator.Navigator,
      Plugin: pluginModel.Plugin,
      PluginArray: pluginModel.PluginArray,
      MimeType: pluginModel.MimeType,
      MimeTypeArray: pluginModel.MimeTypeArray,
      BarProp: barProp.BarProp,
      External: external.External,
      Screen: screen.Screen,
      VisualViewport: visualViewport.VisualViewport,
      UserActivation: userActivation.UserActivation,
    },
    activationTracker,
    createHistory: history.createHistory,
    createNavigator: navigator.createNavigator,
    createScreen: screen.createScreen,
    createVisualViewport: visualViewport.createVisualViewport,
    createBarProp: barProp.createBarProp,
    createExternal: external.createExternal,
  };
}
