// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL interfaces for the browser-environment objects a page realm exposes: history,
// navigator, screen, visual viewport and the legacy plugin model.

import {
  constructInterface,
  defineAccessor,
  defineBrandedMethod,
  defineGetter,
  defineStateGetter,
  makeInterface,
  stateOf,
  type IdlConstructor,
} from "@kitesurf/dom-shim/idl-install";
import { defineEventHandlerAttributes } from "./event-handler-attributes.ts";

export type HistoryBackend = {
  readonly length: number;
  scrollRestoration: "auto" | "manual";
  readonly state: unknown;
  go(delta?: number): void;
  back(): void;
  forward(): void;
  pushState(data: unknown, unused: string, url?: string | null): void;
  replaceState(data: unknown, unused: string, url?: string | null): void;
};

export interface NavigatorHost {
  getUserAgent(): string;
  getPlatform(): string;
  getLanguage(): string;
  getLanguages(): readonly string[];
  getOnLine(): boolean;
  getCookieEnabled(): boolean;
  getCurrentUrl(): string;
  sendBeacon(url: string, data?: unknown): boolean;
}

type ScreenHost = {
  getWidth(): number;
  getHeight(): number;
};

export interface VisualViewportHost {
  getWidth(): number;
  getHeight(): number;
  getPageLeft(): number;
  getPageTop(): number;
}

export interface BrowserEnvEventTarget {
  addEventListener(type: any, listener: any, options?: any): void;
  removeEventListener(type: any, listener: any, options?: any): void;
  dispatchEvent(event: any): boolean;
}

export interface BrowserEnvDeps {
  EventTarget: { new (): BrowserEnvEventTarget; readonly prototype: BrowserEnvEventTarget };
  isSecureContext?: boolean;
}

type NavigatorState = {
  readonly host: NavigatorHost;
  userActivation: object | null;
  arrays: { plugins: object; mimeTypes: object } | null;
  languages: readonly string[] | null;
};
type VisualViewportState = {
  readonly host: VisualViewportHost;
};

const SAFE_PROTOCOL_SCHEMES = new Set(
  "bitcoin ftp ftps geo im irc ircs magnet mailto matrix mms news nntp openpgp4fpr sftp sip sms smsto ssh tel urn webcal wtai xmpp".split(
    " ",
  ),
);
const WEB_SCHEME = /^web\+[a-z]+$/;

function indexFromKey(key: string): number | null {
  if (key === "") return null;
  const index = Number(key);
  return Number.isInteger(index) && index >= 0 && String(index) === key ? index : null;
}

function emptyCollection(instance: object): object {
  return new Proxy(instance, {
    get(target, key, receiver) {
      if (key === "length") return 0;
      if (typeof key === "string" && indexFromKey(key) !== null) return undefined;
      return Reflect.get(target, key, receiver);
    },
    has(target, key) {
      if (key === "length") return true;
      if (typeof key === "string" && indexFromKey(key) !== null) return false;
      return Reflect.has(target, key);
    },
    set(target, key, value, receiver) {
      if (key === "length" || (typeof key === "string" && indexFromKey(key) !== null)) {
        return false;
      }
      return Reflect.set(target, key, value, receiver);
    },
  });
}

function defineEmptyCollectionMembers(proto: object, states: WeakMap<object, true>): void {
  defineStateGetter(proto, "length", states, () => 0);
  defineBrandedMethod(proto, "item", states, 1, () => null);
  defineBrandedMethod(proto, "namedItem", states, 1, () => null);
  Object.defineProperty(proto, Symbol.iterator, {
    value: function (this: unknown): Iterator<object> {
      stateOf(states, this);
      return [][Symbol.iterator]();
    },
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function buildPluginModel() {
  const mimeTypeStates = new WeakMap<object, true>();
  const pluginStates = new WeakMap<object, true>();
  const pluginArrayStates = new WeakMap<object, true>();
  const mimeTypeArrayStates = new WeakMap<object, true>();
  const MimeType = makeInterface("MimeType");
  for (const field of ["type", "description", "suffixes"] as const) {
    defineStateGetter(MimeType.prototype, field, mimeTypeStates, () => "");
  }
  defineStateGetter(MimeType.prototype, "enabledPlugin", mimeTypeStates, () => null);
  const Plugin = makeInterface("Plugin");
  for (const field of ["name", "description", "filename"] as const) {
    defineStateGetter(Plugin.prototype, field, pluginStates, () => "");
  }
  defineEmptyCollectionMembers(Plugin.prototype, pluginStates);
  const PluginArray = makeInterface("PluginArray");
  defineEmptyCollectionMembers(PluginArray.prototype, pluginArrayStates);
  defineBrandedMethod(PluginArray.prototype, "refresh", pluginArrayStates, 0, () => undefined);
  const MimeTypeArray = makeInterface("MimeTypeArray");
  defineEmptyCollectionMembers(MimeTypeArray.prototype, mimeTypeArrayStates);
  const makeCollection = (
    ctor: ReturnType<typeof makeInterface>,
    states: WeakMap<object, true>,
  ) => {
    const instance = constructInterface(ctor);
    states.set(instance, true);
    const proxy = emptyCollection(instance);
    states.set(proxy, true);
    return proxy;
  };
  const createArrays = () => ({
    plugins: makeCollection(PluginArray, pluginArrayStates),
    mimeTypes: makeCollection(MimeTypeArray, mimeTypeArrayStates),
  });
  return { Plugin, PluginArray, MimeType, MimeTypeArray, createArrays };
}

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
  let base: URL | null = null;
  try {
    base = new URL(host.getCurrentUrl());
  } catch {
    // No document base URL is available.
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
  if (
    base !== null &&
    (base.protocol === "http:" || base.protocol === "https:") &&
    resolved.origin !== base.origin
  ) {
    throw new DOMException(
      `Failed to execute '${method}' on 'Navigator': The URL must be same-origin with the document.`,
      "SecurityError",
    );
  }
}

function buildHistory() {
  const states = new WeakMap<object, HistoryBackend>();
  const History = makeInterface("History");
  const proto = History.prototype;
  defineStateGetter(proto, "length", states, (backend) => backend.length);
  defineStateGetter(proto, "state", states, (backend) => backend.state);
  defineAccessor(
    proto,
    "scrollRestoration",
    function (this: unknown): "auto" | "manual" {
      return stateOf(states, this).scrollRestoration;
    },
    function (this: unknown, value: unknown): void {
      if (value === "auto" || value === "manual") stateOf(states, this).scrollRestoration = value;
    },
  );
  const optionalUrl = (url: unknown): string | null =>
    url === undefined || url === null ? null : String(url);
  defineBrandedMethod(proto, "go", states, 0, (backend, args) => {
    if (args[0] === undefined) backend.go();
    else backend.go(Number(args[0]));
  });
  defineBrandedMethod(proto, "back", states, 0, (backend) => backend.back());
  defineBrandedMethod(proto, "forward", states, 0, (backend) => backend.forward());
  defineBrandedMethod(proto, "pushState", states, 2, (backend, args) =>
    backend.pushState(args[0], String(args[1]), optionalUrl(args[2])),
  );
  defineBrandedMethod(proto, "replaceState", states, 2, (backend, args) =>
    backend.replaceState(args[0], String(args[1]), optionalUrl(args[2])),
  );
  const createHistory = (backend: HistoryBackend): object => {
    const instance = constructInterface(History);
    states.set(instance, backend);
    return instance;
  };
  return { History, createHistory };
}

function buildNavigator(
  createUserActivation: () => object,
  pluginModel: ReturnType<typeof buildPluginModel>,
  isSecureContext: boolean,
) {
  const states = new WeakMap<object, NavigatorState>();
  const Navigator = makeInterface("Navigator");
  const proto = Navigator.prototype;
  const arraysOf = (state: NavigatorState) => {
    state.arrays ??= pluginModel.createArrays();
    return state.arrays;
  };
  for (const [name, value] of Object.entries({
    appCodeName: "Mozilla",
    appName: "Netscape",
    product: "Gecko",
    productSub: "20030107",
    vendor: "",
    vendorSub: "",
    oscpu: "",
    maxTouchPoints: 0,
    pdfViewerEnabled: false,
    hardwareConcurrency: 4,
  })) {
    defineStateGetter(proto, name, states, () => value);
  }
  const hostGetters: ReadonlyArray<readonly [string, (host: NavigatorHost) => unknown]> = [
    ["platform", (host) => host.getPlatform()],
    ["userAgent", (host) => host.getUserAgent()],
    ["onLine", (host) => host.getOnLine()],
    ["cookieEnabled", (host) => host.getCookieEnabled()],
  ];
  for (const [name, read] of hostGetters)
    defineStateGetter(proto, name, states, (state) => read(state.host));
  defineGetter(proto, "userActivation", function (this: unknown): object {
    const state = stateOf(states, this);
    state.userActivation ??= createUserActivation();
    return state.userActivation;
  });
  defineStateGetter(proto, "appVersion", states, (state) => {
    const userAgent = state.host.getUserAgent();
    return userAgent.startsWith("Mozilla/") ? userAgent.slice(8) : userAgent || "5.0";
  });
  defineStateGetter(proto, "language", states, (state) => state.host.getLanguage());
  defineStateGetter(proto, "languages", states, (state) => {
    const next = state.host.getLanguages();
    if (
      state.languages !== null &&
      state.languages.length === next.length &&
      state.languages.every((value, index) => value === next[index])
    )
      return state.languages;
    state.languages = Object.freeze([...next]);
    return state.languages;
  });
  defineStateGetter(proto, "plugins", states, (state) => arraysOf(state).plugins);
  defineStateGetter(proto, "mimeTypes", states, (state) => arraysOf(state).mimeTypes);
  for (const name of ["taintEnabled", "javaEnabled"]) {
    defineBrandedMethod(proto, name, states, 0, () => false);
  }
  if (isSecureContext) {
    for (const name of ["registerProtocolHandler", "unregisterProtocolHandler"]) {
      defineBrandedMethod(proto, name, states, 2, (state, args) =>
        checkProtocolHandler(state.host, name, args[0], args[1]),
      );
    }
  }
  defineBrandedMethod(proto, "sendBeacon", states, 1, (state, args) =>
    state.host.sendBeacon(String(args[0]), args[1]),
  );
  const createNavigator = (host: NavigatorHost): object => {
    const instance = constructInterface(Navigator);
    states.set(instance, { host, userActivation: null, arrays: null, languages: null });
    return instance;
  };
  return { Navigator, createNavigator };
}

function buildScreen() {
  const states = new WeakMap<object, { host: ScreenHost; orientation: object | null }>();
  const Screen = makeInterface("Screen");
  const proto = Screen.prototype;
  for (const [name, read] of [
    ["availWidth", (host: ScreenHost) => host.getWidth()],
    ["availHeight", (host: ScreenHost) => host.getHeight()],
    ["width", (host: ScreenHost) => host.getWidth()],
    ["height", (host: ScreenHost) => host.getHeight()],
  ] as const) {
    defineStateGetter(proto, name, states, (state) => read(state.host));
  }
  defineStateGetter(proto, "colorDepth", states, () => 24);
  defineStateGetter(proto, "pixelDepth", states, () => 24);
  defineStateGetter(proto, "orientation", states, (state) => {
    state.orientation ??= {
      type:
        state.host.getHeight() >= state.host.getWidth() ? "portrait-primary" : "landscape-primary",
      angle: 0,
      addEventListener(): void {},
      removeEventListener(): void {},
    };
    return state.orientation;
  });
  const createScreen = (host: ScreenHost): object => {
    const instance = constructInterface(Screen);
    states.set(instance, { host, orientation: null });
    return instance;
  };
  return { Screen, createScreen };
}

function buildVisualViewport(EventTargetClass: BrowserEnvDeps["EventTarget"]) {
  const states = new WeakMap<object, VisualViewportState>();
  const VisualViewport = makeInterface(
    "VisualViewport",
    (newTarget) => Reflect.construct(EventTargetClass, [], newTarget),
    EventTargetClass,
  );
  const proto = VisualViewport.prototype;
  for (const [name, read] of [
    ["pageLeft", (host: VisualViewportHost) => host.getPageLeft()],
    ["pageTop", (host: VisualViewportHost) => host.getPageTop()],
    ["width", (host: VisualViewportHost) => host.getWidth()],
    ["height", (host: VisualViewportHost) => host.getHeight()],
  ] as const) {
    defineStateGetter(proto, name, states, (state) => read(state.host));
  }
  defineStateGetter(proto, "offsetLeft", states, () => 0);
  defineStateGetter(proto, "offsetTop", states, () => 0);
  defineStateGetter(proto, "scale", states, () => 1);
  defineEventHandlerAttributes({
    proto,
    types: ["resize", "scroll", "scrollend"],
    EventTarget: EventTargetClass,
    requireReceiver: (receiver) => {
      stateOf(states, receiver);
      if (typeof receiver !== "object" || receiver === null) {
        throw new TypeError("Illegal invocation");
      }
      return receiver;
    },
  });
  const createVisualViewport = (host: VisualViewportHost): BrowserEnvEventTarget => {
    const instance = constructInterface(VisualViewport);
    states.set(instance, { host });
    return instance as BrowserEnvEventTarget;
  };
  return { VisualViewport, createVisualViewport };
}

function buildBarProp() {
  const states = new WeakMap<object, boolean>();
  const BarProp = makeInterface("BarProp");
  defineStateGetter(BarProp.prototype, "visible", states, (value) => value);
  const createBarProp = (visible = true): object => {
    const instance = constructInterface(BarProp);
    states.set(instance, visible);
    return instance;
  };
  return { BarProp, createBarProp };
}

function buildExternal() {
  const states = new WeakMap<object, true>();
  const External = makeInterface("External");
  for (const name of ["AddSearchProvider", "IsSearchProviderInstalled"]) {
    defineBrandedMethod(External.prototype, name, states, 0, () => undefined);
  }
  const createExternal = (): object => {
    const instance = constructInterface(External);
    states.set(instance, true);
    return instance;
  };
  return { External, createExternal };
}

/** The interface objects and factories createBrowserEnvIdl builds for a page realm. */
export interface BrowserEnvIdl {
  readonly interfaces: {
    readonly History: IdlConstructor;
    readonly Navigator: IdlConstructor;
    readonly Plugin: IdlConstructor;
    readonly PluginArray: IdlConstructor;
    readonly MimeType: IdlConstructor;
    readonly MimeTypeArray: IdlConstructor;
    readonly BarProp: IdlConstructor;
    readonly External: IdlConstructor;
    readonly Screen: IdlConstructor;
    readonly VisualViewport: IdlConstructor;
    readonly UserActivation: IdlConstructor;
  };
  readonly createHistory: (backend: HistoryBackend) => object;
  readonly createNavigator: (host: NavigatorHost) => object;
  readonly createScreen: (host: ScreenHost) => object;
  readonly createVisualViewport: (host: VisualViewportHost) => BrowserEnvEventTarget;
  readonly createBarProp: (visible?: boolean) => object;
  readonly createExternal: () => object;
}

export function createBrowserEnvIdl(deps: BrowserEnvDeps): BrowserEnvIdl {
  const userActivationStates = new WeakMap<object, true>();
  const UserActivation = makeInterface("UserActivation");
  defineStateGetter(UserActivation.prototype, "hasBeenActive", userActivationStates, () => false);
  defineStateGetter(UserActivation.prototype, "isActive", userActivationStates, () => false);
  const createUserActivation = (): object => {
    const instance = constructInterface(UserActivation);
    userActivationStates.set(instance, true);
    return instance;
  };
  const pluginModel = buildPluginModel();
  const navigator = buildNavigator(
    createUserActivation,
    pluginModel,
    deps.isSecureContext !== false,
  );
  const history = buildHistory();
  const screen = buildScreen();
  const visualViewport = buildVisualViewport(deps.EventTarget);
  const barProp = buildBarProp();
  const external = buildExternal();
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
      UserActivation,
    },
    createHistory: history.createHistory,
    createNavigator: navigator.createNavigator,
    createScreen: screen.createScreen,
    createVisualViewport: visualViewport.createVisualViewport,
    createBarProp: barProp.createBarProp,
    createExternal: external.createExternal,
  };
}
