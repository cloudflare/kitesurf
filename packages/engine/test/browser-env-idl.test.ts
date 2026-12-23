// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `@kitesurf/page-script` has no vitest config of its own, so its unit tests live here and
// import the module directly. The module is self-contained (no imports), so it loads as-is.

import { beforeAll, describe, expect, it, vi } from "vitest";

import {
  TRANSIENT_ACTIVATION_DURATION_MS,
  createBrowserEnvIdl,
  createUserActivationTracker,
  type BrowserEnvDeps,
  type BrowserEnvIdl,
  type HistoryBackend,
  type NavigatorHost,
  type VisualViewportHost,
} from "../../page-script/src/browser-env-idl.ts";

type AttributeShape = "readonly" | "readwrite";

const INTERFACES = [
  "BarProp",
  "External",
  "History",
  "MimeType",
  "MimeTypeArray",
  "Navigator",
  "Plugin",
  "PluginArray",
  "Screen",
  "UserActivation",
  "VisualViewport",
] as const;

const ATTRIBUTES: Readonly<Record<string, Readonly<Record<string, AttributeShape>>>> = {
  BarProp: { visible: "readonly" },
  External: {},
  History: { length: "readonly", scrollRestoration: "readwrite", state: "readonly" },
  MimeType: {
    type: "readonly",
    description: "readonly",
    suffixes: "readonly",
    enabledPlugin: "readonly",
  },
  MimeTypeArray: { length: "readonly" },
  Navigator: {
    userActivation: "readonly",
    maxTouchPoints: "readonly",
    appCodeName: "readonly",
    appName: "readonly",
    appVersion: "readonly",
    platform: "readonly",
    product: "readonly",
    productSub: "readonly",
    userAgent: "readonly",
    vendor: "readonly",
    vendorSub: "readonly",
    oscpu: "readonly",
    language: "readonly",
    languages: "readonly",
    onLine: "readonly",
    cookieEnabled: "readonly",
    plugins: "readonly",
    mimeTypes: "readonly",
    pdfViewerEnabled: "readonly",
    hardwareConcurrency: "readonly",
  },
  Plugin: { name: "readonly", description: "readonly", filename: "readonly", length: "readonly" },
  PluginArray: { length: "readonly" },
  Screen: {
    availWidth: "readonly",
    availHeight: "readonly",
    width: "readonly",
    height: "readonly",
    colorDepth: "readonly",
    pixelDepth: "readonly",
  },
  UserActivation: { hasBeenActive: "readonly", isActive: "readonly" },
  VisualViewport: {
    offsetLeft: "readonly",
    offsetTop: "readonly",
    pageLeft: "readonly",
    pageTop: "readonly",
    width: "readonly",
    height: "readonly",
    scale: "readonly",
    onresize: "readwrite",
    onscroll: "readwrite",
    onscrollend: "readwrite",
  },
};

const OPERATIONS: Readonly<Record<string, Readonly<Record<string, number>>>> = {
  BarProp: {},
  External: { AddSearchProvider: 0, IsSearchProviderInstalled: 0 },
  History: { go: 0, back: 0, forward: 0, pushState: 2, replaceState: 2 },
  MimeType: {},
  MimeTypeArray: { item: 1, namedItem: 1 },
  Navigator: {
    taintEnabled: 0,
    javaEnabled: 0,
    registerProtocolHandler: 2,
    unregisterProtocolHandler: 2,
    sendBeacon: 1,
  },
  Plugin: { item: 1, namedItem: 1 },
  PluginArray: { refresh: 0, item: 1, namedItem: 1 },
  Screen: {},
  UserActivation: {},
  VisualViewport: {},
};

interface UserActivationView {
  readonly hasBeenActive: boolean;
  readonly isActive: boolean;
}

interface MimeTypeView {
  readonly type: string;
  readonly description: string;
  readonly suffixes: string;
  readonly enabledPlugin: PluginView | null;
}

interface PluginView {
  readonly name: string;
  readonly description: string;
  readonly filename: string;
  readonly length: number;
  item(index: number): MimeTypeView | null;
  namedItem(name: string): MimeTypeView | null;
  [Symbol.iterator](): Iterator<MimeTypeView>;
}

interface PluginArrayView {
  readonly length: number;
  readonly [index: number]: PluginView | undefined;
  refresh(): void;
  item(index: number): PluginView | null;
  namedItem(name: string): PluginView | null;
  [Symbol.iterator](): Iterator<PluginView>;
}

interface MimeTypeArrayView {
  readonly length: number;
  readonly [index: number]: MimeTypeView | undefined;
  item(index: number): MimeTypeView | null;
  namedItem(name: string): MimeTypeView | null;
  [Symbol.iterator](): Iterator<MimeTypeView>;
}

interface HistoryView {
  readonly length: number;
  scrollRestoration: "auto" | "manual";
  readonly state: unknown;
  go(delta?: number): void;
  back(): void;
  forward(): void;
  pushState(data: unknown, unused: string, url?: string | null): void;
  replaceState(data: unknown, unused: string, url?: string | null): void;
}

interface NavigatorView {
  readonly userActivation: UserActivationView;
  readonly maxTouchPoints: number;
  readonly appCodeName: string;
  readonly appName: string;
  readonly appVersion: string;
  readonly platform: string;
  readonly product: string;
  readonly productSub: string;
  readonly userAgent: string;
  readonly vendor: string;
  readonly vendorSub: string;
  readonly oscpu: string;
  readonly language: string;
  readonly languages: readonly string[];
  readonly onLine: boolean;
  readonly cookieEnabled: boolean;
  readonly plugins: PluginArrayView;
  readonly mimeTypes: MimeTypeArrayView;
  readonly pdfViewerEnabled: boolean;
  readonly hardwareConcurrency: number;
  taintEnabled(): boolean;
  javaEnabled(): boolean;
  registerProtocolHandler(scheme: string, url: string): void;
  unregisterProtocolHandler(scheme: string, url: string): void;
  sendBeacon(url: string, data?: unknown): boolean;
}

interface ScreenView {
  readonly availWidth: number;
  readonly availHeight: number;
  readonly width: number;
  readonly height: number;
  readonly colorDepth: number;
  readonly pixelDepth: number;
  readonly orientation: { readonly type: string; readonly angle: number };
}

interface VisualViewportView extends EventTarget {
  readonly offsetLeft: number;
  readonly offsetTop: number;
  readonly pageLeft: number;
  readonly pageTop: number;
  readonly width: number;
  readonly height: number;
  readonly scale: number;
  onresize: ((event: Event) => void) | null;
  onscroll: ((event: Event) => void) | null;
  onscrollend: ((event: Event) => void) | null;
}

interface ShimEvent {
  readonly type: string;
}

let RealmEventTarget: BrowserEnvDeps["EventTarget"];
let RealmEvent: new (type: string) => ShimEvent;

beforeAll(async () => {
  const shimNodes = await vi.importActual<{ KsEventTarget: BrowserEnvDeps["EventTarget"] }>(
    "../../dom-shim/src/node-base.ts",
  );
  const shimEvents = await vi.importActual<{ KsEvent: new (type: string) => ShimEvent }>(
    "../../dom-shim/src/events/event.ts",
  );
  // The page realm installs the shim EventTarget before page JS runs, so that is the class
  // createBrowserEnvIdl receives. Workerd's own EventTarget would also invoke `on<type>`
  // properties itself, which double-delivers the handlers this module registers.
  RealmEventTarget = shimNodes.KsEventTarget;
  RealmEvent = shimEvents.KsEvent;
});

function freshEnv(): BrowserEnvIdl {
  return createBrowserEnvIdl({ EventTarget: RealmEventTarget });
}

// Factories hand back `object`; each test narrows to the shape it exercises.
function view<T extends object>(value: object): T {
  return value as T;
}

function dispatch(target: EventTarget, type: string): void {
  target.dispatchEvent(new RealmEvent(type) as Event);
}

// Named properties are Proxy-only, so a typed index signature cannot describe them.
function namedProperty(holder: object, name: string): unknown {
  return Reflect.get(holder, name);
}

function descriptorOf(holder: object, key: string | symbol): PropertyDescriptor {
  const found = Object.getOwnPropertyDescriptor(holder, key);
  if (found === undefined) throw new Error(`missing own property ${String(key)}`);
  return found;
}

function getterOf(holder: object, key: string): Function {
  const get = descriptorOf(holder, key).get;
  if (get === undefined) throw new Error(`${key} has no getter`);
  return get;
}

function setterOf(holder: object, key: string): Function {
  const set = descriptorOf(holder, key).set;
  if (set === undefined) throw new Error(`${key} has no setter`);
  return set;
}

function methodOf(holder: object, key: string): Function {
  const value = descriptorOf(holder, key).value;
  if (typeof value !== "function") throw new Error(`${key} is not a method`);
  return value;
}

function errorName(run: () => void): string {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

function host(overrides: Partial<NavigatorHost> = {}): NavigatorHost {
  return {
    getUserAgent: () => "Mozilla/5.0 (Test) Kitesurf/1.0",
    getCurrentUrl: () => "https://example.com/index.html",
    ...overrides,
  };
}

function viewportHost(overrides: Partial<VisualViewportHost> = {}): VisualViewportHost {
  return {
    getWidth: () => 800,
    getHeight: () => 600,
    getPageLeft: () => 0,
    getPageTop: () => 0,
    ...overrides,
  };
}

interface FakeHistory {
  readonly backend: HistoryBackend;
  readonly calls: string[];
}

function fakeHistory(): FakeHistory {
  const calls: string[] = [];
  const backend: HistoryBackend = {
    length: 3,
    scrollRestoration: "auto",
    state: { entry: 1 },
    go(delta?: number): void {
      calls.push(`go:${String(delta)}`);
    },
    back(): void {
      calls.push("back");
    },
    forward(): void {
      calls.push("forward");
    },
    pushState(data: unknown, unused: string, url?: string | null): void {
      calls.push(`pushState:${JSON.stringify(data)}:${unused}:${String(url)}`);
    },
    replaceState(data: unknown, unused: string, url?: string | null): void {
      calls.push(`replaceState:${JSON.stringify(data)}:${unused}:${String(url)}`);
    },
  };
  return { backend, calls };
}

describe("interface objects", () => {
  it("publishes every interface with the WebIDL name, zero length and class string", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      const ctor = interfaces[name];
      expect(ctor.name, name).toBe(name);
      expect(ctor.length, name).toBe(0);
      expect(Object.prototype.toString.call(ctor.prototype), name).toBe(`[object ${name}]`);
      expect(descriptorOf(ctor.prototype, Symbol.toStringTag).enumerable, name).toBe(false);
    }
  });

  it("parents VisualViewport on the realm EventTarget and the rest on Object", () => {
    const { interfaces } = freshEnv();
    expect(Object.getPrototypeOf(interfaces.VisualViewport)).toBe(RealmEventTarget);
    expect(Object.getPrototypeOf(interfaces.VisualViewport.prototype)).toBe(
      RealmEventTarget.prototype,
    );
    for (const name of INTERFACES) {
      if (name === "VisualViewport") continue;
      expect(Object.getPrototypeOf(interfaces[name]), name).toBe(Function.prototype);
      expect(Object.getPrototypeOf(interfaces[name].prototype), name).toBe(Object.prototype);
    }
  });

  it("defines every attribute as an own enumerable accessor of the right shape", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      const proto = interfaces[name].prototype;
      for (const [attribute, shape] of Object.entries(ATTRIBUTES[name] ?? {})) {
        const descriptor = descriptorOf(proto, attribute);
        const where = `${name}.${attribute}`;
        expect(descriptor.enumerable, where).toBe(true);
        expect(descriptor.get, where).toBeTypeOf("function");
        expect(descriptor.get?.name, where).toBe(`get ${attribute}`);
        if (shape === "readwrite") {
          expect(descriptor.set, where).toBeTypeOf("function");
          expect(descriptor.set?.name, where).toBe(`set ${attribute}`);
        } else {
          expect(descriptor.set, where).toBeUndefined();
        }
      }
    }
  });

  it("defines every operation as an own enumerable function with the IDL length", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      const proto = interfaces[name].prototype;
      for (const [operation, length] of Object.entries(OPERATIONS[name] ?? {})) {
        const method = methodOf(proto, operation);
        const where = `${name}.${operation}()`;
        expect(method.length, where).toBe(length);
        expect(method.name, where).toBe(operation);
        expect(descriptorOf(proto, operation).enumerable, where).toBe(true);
      }
    }
  });

  it("refuses construction without the internal token", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      expect(() => Reflect.construct(interfaces[name], []), name).toThrow(TypeError);
      expect(() => Reflect.construct(interfaces[name], []), name).toThrow("Illegal constructor");
    }
  });

  it("throws Illegal invocation for foreign receivers on every member", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      const proto = interfaces[name].prototype;
      const foreign = {};
      for (const attribute of Object.keys(ATTRIBUTES[name] ?? {})) {
        expect(() => getterOf(proto, attribute).call(foreign), `${name}.${attribute}`).toThrow(
          "Illegal invocation",
        );
        expect(
          () => getterOf(proto, attribute).call(proto),
          `${name}.${attribute} on its prototype`,
        ).toThrow("Illegal invocation");
      }
      for (const operation of Object.keys(OPERATIONS[name] ?? {})) {
        expect(() => methodOf(proto, operation).call(foreign), `${name}.${operation}`).toThrow(
          "Illegal invocation",
        );
      }
    }
  });
});

describe("UserActivation", () => {
  it("tracks activation through the transient window", () => {
    let now = 1000;
    const tracker = createUserActivationTracker(() => now);
    expect(tracker.hasBeenActive).toBe(false);
    expect(tracker.isActive).toBe(false);

    tracker.notifyActivation();
    expect(tracker.hasBeenActive).toBe(true);
    expect(tracker.isActive).toBe(true);

    now = 1000 + TRANSIENT_ACTIVATION_DURATION_MS - 1;
    expect(tracker.isActive).toBe(true);

    now = 1000 + TRANSIENT_ACTIVATION_DURATION_MS;
    expect(tracker.isActive).toBe(false);
    expect(tracker.hasBeenActive).toBe(true);

    // A clock that steps backwards cannot make the activation look current.
    now = 999;
    expect(tracker.isActive).toBe(false);
  });

  it("consumes transient activation once and keeps hasBeenActive", () => {
    const tracker = createUserActivationTracker(() => 0);
    tracker.notifyActivation();
    expect(tracker.consumeTransientActivation()).toBe(true);
    expect(tracker.isActive).toBe(false);
    expect(tracker.hasBeenActive).toBe(true);
    expect(tracker.consumeTransientActivation()).toBe(false);
    expect(tracker.hasBeenActive).toBe(true);
  });

  it("resets both flags for a new navigation", () => {
    const tracker = createUserActivationTracker();
    tracker.notifyActivation();
    tracker.reset();
    expect(tracker.hasBeenActive).toBe(false);
    expect(tracker.isActive).toBe(false);
  });

  it("backs navigator.userActivation with the realm tracker", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(env.createNavigator(host()));
    const userActivation = navigator.userActivation;
    expect(userActivation).toBe(navigator.userActivation);
    expect(userActivation instanceof env.interfaces.UserActivation).toBe(true);
    expect(userActivation.hasBeenActive).toBe(false);
    expect(userActivation.isActive).toBe(false);

    env.activationTracker.notifyActivation();
    expect(userActivation.hasBeenActive).toBe(true);
    expect(userActivation.isActive).toBe(true);
    expect(userActivation).toBe(navigator.userActivation);
  });
});

describe("History", () => {
  it("delegates every member to the backend", () => {
    const env = freshEnv();
    const { backend, calls } = fakeHistory();
    const history = view<HistoryView>(env.createHistory(backend));

    expect(history.length).toBe(3);
    expect(history.state).toEqual({ entry: 1 });
    expect(history.scrollRestoration).toBe("auto");

    history.scrollRestoration = "manual";
    expect(backend.scrollRestoration).toBe("manual");

    history.pushState({ page: 2 }, "", "/next");
    history.replaceState({ page: 3 }, "unused", null);
    history.go(-2);
    history.back();
    history.forward();
    expect(calls).toEqual([
      'pushState:{"page":2}::/next',
      'replaceState:{"page":3}:unused:null',
      "go:-2",
      "back",
      "forward",
    ]);
  });

  it("passes an absent delta through and ignores scrollRestoration outside the enum", () => {
    const env = freshEnv();
    const { backend, calls } = fakeHistory();
    const history = view<HistoryView>(env.createHistory(backend));

    history.go();
    expect(calls).toEqual(["go:undefined"]);

    setterOf(env.interfaces.History.prototype, "scrollRestoration").call(history, "invalid");
    expect(backend.scrollRestoration).toBe("auto");
  });

  it("requires two arguments for pushState and replaceState", () => {
    const env = freshEnv();
    const { backend, calls } = fakeHistory();
    const history = view<HistoryView>(env.createHistory(backend));
    const proto = env.interfaces.History.prototype;

    expect(() => methodOf(proto, "pushState").call(history, {})).toThrow(
      "Failed to execute 'pushState': 2 argument(s) required, but only 1 present.",
    );
    expect(() => methodOf(proto, "replaceState").call(history)).toThrow(
      "Failed to execute 'replaceState': 2 argument(s) required, but only 0 present.",
    );
    expect(calls).toEqual([]);
  });
});

describe("Navigator", () => {
  it("derives the NavigatorID attributes from the host", () => {
    const navigator = view<NavigatorView>(freshEnv().createNavigator(host()));

    expect(navigator.userAgent).toBe("Mozilla/5.0 (Test) Kitesurf/1.0");
    expect(navigator.appVersion).toBe("5.0 (Test) Kitesurf/1.0");
    expect(navigator.appCodeName).toBe("Mozilla");
    expect(navigator.appName).toBe("Netscape");
    expect(navigator.product).toBe("Gecko");
    expect(navigator.productSub).toBe("20030107");
    expect(navigator.vendor).toBe("");
    expect(navigator.vendorSub).toBe("");
    expect(navigator.oscpu).toBe("");
    expect(navigator.platform).toBe("");
    expect(navigator.language).toBe("en-US");
    expect(navigator.languages).toEqual(["en-US"]);
    expect(navigator.onLine).toBe(true);
    expect(navigator.cookieEnabled).toBe(false);
    expect(navigator.maxTouchPoints).toBe(0);
    expect(navigator.hardwareConcurrency).toBe(4);
    expect(navigator.pdfViewerEnabled).toBe(false);
    expect(navigator.taintEnabled()).toBe(false);
    expect(navigator.javaEnabled()).toBe(false);
  });

  it("falls back to appVersion 5.0 for an empty user agent", () => {
    const navigator = view<NavigatorView>(
      freshEnv().createNavigator(host({ getUserAgent: () => "" })),
    );
    expect(navigator.userAgent).toBe("");
    expect(navigator.appVersion).toBe("5.0");
  });

  it("honours host overrides", () => {
    const navigator = view<NavigatorView>(
      freshEnv().createNavigator(
        host({
          getPlatform: () => "Linux x86_64",
          getVendor: () => "Kitesurf",
          getOnLine: () => false,
          getCookieEnabled: () => true,
          getMaxTouchPoints: () => 5,
          getHardwareConcurrency: () => 8,
          getLanguage: () => "fr-FR",
          getLanguages: () => ["fr-FR", "fr"],
        }),
      ),
    );
    expect(navigator.platform).toBe("Linux x86_64");
    expect(navigator.vendor).toBe("Kitesurf");
    expect(navigator.onLine).toBe(false);
    expect(navigator.cookieEnabled).toBe(true);
    expect(navigator.maxTouchPoints).toBe(5);
    expect(navigator.hardwareConcurrency).toBe(8);
    expect(navigator.language).toBe("fr-FR");
    expect(navigator.languages).toEqual(["fr-FR", "fr"]);
  });

  it("caches userActivation, plugins, mimeTypes and languages per instance", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(env.createNavigator(host()));

    expect(navigator.plugins).toBe(navigator.plugins);
    expect(navigator.mimeTypes).toBe(navigator.mimeTypes);
    expect(navigator.languages).toBe(navigator.languages);
    expect(navigator.userActivation).toBe(navigator.userActivation);
    expect(Object.isFrozen(navigator.languages)).toBe(true);
    expect(navigator.plugins instanceof env.interfaces.PluginArray).toBe(true);
    expect(navigator.mimeTypes instanceof env.interfaces.MimeTypeArray).toBe(true);
    expect(Object.prototype.toString.call(navigator.plugins)).toBe("[object PluginArray]");
    expect(Object.prototype.toString.call(navigator.mimeTypes)).toBe("[object MimeTypeArray]");
  });

  it("refreshes languages only when the host list changes", () => {
    let languages: readonly string[] = ["en-US"];
    const navigator = view<NavigatorView>(
      freshEnv().createNavigator(host({ getLanguages: () => languages })),
    );

    const first = navigator.languages;
    languages = ["en-US"];
    expect(navigator.languages).toBe(first);

    languages = ["en-US", "en"];
    expect(navigator.languages).not.toBe(first);
    expect(navigator.languages).toEqual(["en-US", "en"]);
  });

  it("accepts safelisted and web+ protocol handler schemes", () => {
    const navigator = view<NavigatorView>(freshEnv().createNavigator(host()));

    expect(() =>
      navigator.registerProtocolHandler("mailto", "https://example.com/?to=%s"),
    ).not.toThrow();
    expect(() =>
      navigator.registerProtocolHandler("WEB+CUSTOM", "https://example.com/?u=%s"),
    ).not.toThrow();
    expect(() =>
      navigator.unregisterProtocolHandler("tel", "https://example.com/?tel=%s"),
    ).not.toThrow();
  });

  it("rejects disallowed schemes, templates and origins", () => {
    const navigator = view<NavigatorView>(freshEnv().createNavigator(host()));

    expect(
      errorName(() => navigator.registerProtocolHandler("javascript", "https://example.com/?q=%s")),
    ).toBe("SecurityError");
    expect(
      errorName(() => navigator.registerProtocolHandler("mailto", "https://example.com/?to=")),
    ).toBe("SyntaxError");
    expect(
      errorName(() => navigator.registerProtocolHandler("mailto", "https://other.test/?to=%s")),
    ).toBe("SecurityError");
    expect(errorName(() => navigator.registerProtocolHandler("mailto", "mailto:%s"))).toBe(
      "SecurityError",
    );
    expect(
      errorName(() => navigator.registerProtocolHandler("mailto", "https://exa mple.com/?to=%s")),
    ).toBe("SyntaxError");
  });

  it("requires both protocol handler arguments", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(env.createNavigator(host()));
    const proto = env.interfaces.Navigator.prototype;

    expect(() => methodOf(proto, "registerProtocolHandler").call(navigator, "mailto")).toThrow(
      "2 argument(s) required, but only 1 present.",
    );
    expect(() => methodOf(proto, "unregisterProtocolHandler").call(navigator, "mailto")).toThrow(
      "2 argument(s) required, but only 1 present.",
    );
  });

  it("delegates sendBeacon to the host or validates the URL", () => {
    const sent: string[] = [];
    const delegated = view<NavigatorView>(
      freshEnv().createNavigator(
        host({
          sendBeacon: (url: string): boolean => {
            sent.push(url);
            return false;
          },
        }),
      ),
    );
    expect(delegated.sendBeacon("/beacon", "payload")).toBe(false);
    expect(sent).toEqual(["/beacon"]);

    const validated = view<NavigatorView>(freshEnv().createNavigator(host()));
    expect(validated.sendBeacon("/beacon")).toBe(true);
    expect(() => validated.sendBeacon("https://[bad")).toThrow();
  });
});

describe("Screen", () => {
  it("reads geometry live and caches orientation", () => {
    const env = freshEnv();
    let width = 1280;
    let height = 800;
    const screen = view<ScreenView>(
      env.createScreen({ getWidth: () => width, getHeight: () => height }),
    );

    expect(screen.width).toBe(1280);
    expect(screen.height).toBe(800);
    expect(screen.availWidth).toBe(1280);
    expect(screen.availHeight).toBe(800);
    expect(screen.colorDepth).toBe(24);
    expect(screen.pixelDepth).toBe(24);
    expect(screen instanceof env.interfaces.Screen).toBe(true);

    const orientation = screen.orientation;
    expect(orientation.type).toBe("landscape-primary");
    expect(orientation.angle).toBe(0);
    expect(screen.orientation).toBe(orientation);

    width = 600;
    height = 900;
    expect(screen.width).toBe(600);
    expect(screen.height).toBe(900);
    expect(screen.orientation).toBe(orientation);
  });

  it("uses host overrides for available size and depths", () => {
    const screen = view<ScreenView>(
      freshEnv().createScreen({
        getWidth: () => 100,
        getHeight: () => 200,
        getAvailWidth: () => 90,
        getAvailHeight: () => 180,
        getColorDepth: () => 30,
        getPixelDepth: () => 30,
      }),
    );
    expect(screen.availWidth).toBe(90);
    expect(screen.availHeight).toBe(180);
    expect(screen.colorDepth).toBe(30);
    expect(screen.pixelDepth).toBe(30);
    expect(screen.orientation.type).toBe("portrait-primary");
  });
});

describe("VisualViewport", () => {
  it("is a real EventTarget with live geometry", () => {
    const env = freshEnv();
    const viewport = env.createVisualViewport(viewportHost());

    expect(viewport instanceof RealmEventTarget).toBe(true);
    expect(viewport instanceof env.interfaces.VisualViewport).toBe(true);
    expect(Object.getPrototypeOf(env.interfaces.VisualViewport)).toBe(RealmEventTarget);
    expect(Object.getPrototypeOf(env.interfaces.VisualViewport.prototype)).toBe(
      RealmEventTarget.prototype,
    );

    const vv = view<VisualViewportView>(viewport);
    expect(vv.width).toBe(800);
    expect(vv.height).toBe(600);
    expect(vv.offsetLeft).toBe(0);
    expect(vv.offsetTop).toBe(0);
    expect(vv.scale).toBe(1);
    expect(vv.pageLeft).toBe(0);
    expect(vv.pageTop).toBe(0);
  });

  it("reads offsets and scale from the host", () => {
    const vv = view<VisualViewportView>(
      freshEnv().createVisualViewport(
        viewportHost({
          getOffsetLeft: () => 3,
          getOffsetTop: () => 4,
          getScale: () => 2,
          getPageLeft: () => 10,
          getPageTop: () => 20,
        }),
      ),
    );
    expect(vv.offsetLeft).toBe(3);
    expect(vv.offsetTop).toBe(4);
    expect(vv.scale).toBe(2);
    expect(vv.pageLeft).toBe(10);
    expect(vv.pageTop).toBe(20);
  });

  it("delivers events to listeners and onresize in registration order", () => {
    const vv = view<VisualViewportView>(freshEnv().createVisualViewport(viewportHost()));
    const order: string[] = [];
    const handler = (): void => {
      order.push("onresize");
    };

    vv.addEventListener("resize", () => order.push("listener"));
    vv.onresize = handler;
    expect(vv.onresize).toBe(handler);

    dispatch(vv, "resize");
    expect(order).toEqual(["listener", "onresize"]);

    vv.onresize = null;
    expect(vv.onresize).toBeNull();
    dispatch(vv, "resize");
    expect(order).toEqual(["listener", "onresize", "listener"]);
  });

  it("replaces the previous handler instead of stacking it", () => {
    const vv = view<VisualViewportView>(freshEnv().createVisualViewport(viewportHost()));
    const seen: string[] = [];
    vv.onresize = () => seen.push("first");
    vv.onresize = () => seen.push("second");

    dispatch(vv, "resize");
    expect(seen).toEqual(["second"]);
  });

  it("wires onscroll and onscrollend to their event types", () => {
    const vv = view<VisualViewportView>(freshEnv().createVisualViewport(viewportHost()));
    const seen: string[] = [];
    vv.onscroll = () => seen.push("scroll");
    vv.onscrollend = () => seen.push("scrollend");

    dispatch(vv, "scroll");
    dispatch(vv, "scrollend");
    dispatch(vv, "resize");
    expect(seen).toEqual(["scroll", "scrollend"]);
  });
});

describe("legacy plugin model", () => {
  it("reflects the configured bar visibility", () => {
    const env = freshEnv();
    expect(view<{ visible: boolean }>(env.createBarProp()).visible).toBe(true);
    expect(view<{ visible: boolean }>(env.createBarProp(false)).visible).toBe(false);
    expect(env.createBarProp(false) instanceof env.interfaces.BarProp).toBe(true);
  });

  it("exposes the External no-ops", () => {
    const env = freshEnv();
    const external = view<{
      AddSearchProvider(): void;
      IsSearchProviderInstalled(): void;
    }>(env.createExternal());

    expect(external.AddSearchProvider()).toBeUndefined();
    expect(external.IsSearchProviderInstalled()).toBeUndefined();
    expect(env.createExternal() instanceof env.interfaces.External).toBe(true);
  });

  it("exposes empty plugin and mime type arrays by default", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(env.createNavigator(host()));

    expect(navigator.plugins.length).toBe(0);
    expect(navigator.plugins.item(0)).toBeNull();
    expect(navigator.plugins.namedItem("PDF Viewer")).toBeNull();
    expect([...navigator.plugins]).toEqual([]);
    expect(Object.keys(navigator.plugins)).toEqual([]);

    expect(navigator.mimeTypes.length).toBe(0);
    expect(navigator.mimeTypes.item(0)).toBeNull();
    expect(navigator.mimeTypes.namedItem("application/pdf")).toBeNull();
    expect([...navigator.mimeTypes]).toEqual([]);
    expect(Object.keys(navigator.mimeTypes)).toEqual([]);

    expect(Reflect.set(navigator.plugins, "0", {})).toBe(false);
  });

  it("brand-checks members called on the array proxy", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(env.createNavigator(host()));
    const proto = env.interfaces.PluginArray.prototype;

    expect(() => methodOf(proto, "item").call(navigator.plugins)).toThrow(
      "Failed to execute 'item': 1 argument(s) required, but only 0 present.",
    );
    expect(methodOf(proto, "item").call(navigator.plugins, 0)).toBeNull();
    expect(getterOf(proto, "length").call(navigator.plugins)).toBe(0);
    expect(() => getterOf(proto, "length").call({})).toThrow("Illegal invocation");
  });

  it("exposes the hard-coded PDF viewer list when the host reports one", () => {
    const env = freshEnv();
    const navigator = view<NavigatorView>(
      env.createNavigator(host({ getPdfViewerEnabled: () => true })),
    );

    expect(navigator.pdfViewerEnabled).toBe(true);
    expect(navigator.plugins.length).toBe(5);
    expect(navigator.plugins.item(0)?.name).toBe("PDF Viewer");
    expect(navigator.plugins[0]).toBe(navigator.plugins.item(0));
    expect(navigator.plugins.namedItem("Chrome PDF Viewer")).toBe(navigator.plugins[1]);
    expect(navigator.plugins.namedItem("missing")).toBeNull();
    expect(Object.keys(navigator.plugins)).toEqual(["0", "1", "2", "3", "4"]);
    expect("PDF Viewer" in navigator.plugins).toBe(true);

    expect(navigator.mimeTypes.length).toBe(2);
    expect(navigator.mimeTypes.item(0)?.type).toBe("application/pdf");
    expect(navigator.mimeTypes.item(0)?.description).toBe("Portable Document Format");
    expect(navigator.mimeTypes.item(1)?.suffixes).toBe("pdf");
    expect(namedProperty(navigator.mimeTypes, "application/pdf")).toBe(navigator.mimeTypes.item(0));
    expect(navigator.mimeTypes.item(0)?.enabledPlugin).toBe(navigator.plugins[0]);
    expect([...navigator.mimeTypes].map((entry) => entry.type)).toEqual([
      "application/pdf",
      "text/pdf",
    ]);

    const plugin = navigator.plugins[0];
    expect(plugin?.filename).toBe("internal-pdf-viewer");
    expect(plugin?.length).toBe(2);
    expect(plugin?.item(1)?.type).toBe("text/pdf");
    expect(plugin?.namedItem("application/pdf")).toBe(plugin?.item(0));
    expect([...navigator.plugins].map((entry) => entry.name)).toEqual([
      "PDF Viewer",
      "Chrome PDF Viewer",
      "Chromium PDF Viewer",
      "Microsoft Edge PDF Viewer",
      "WebKit built-in PDF",
    ]);
    expect(getterOf(env.interfaces.Plugin.prototype, "name").call(plugin)).toBe("PDF Viewer");
  });
});
