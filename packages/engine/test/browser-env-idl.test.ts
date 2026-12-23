// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import {
  createBrowserEnvIdl,
  type HistoryBackend,
  type NavigatorHost,
  type VisualViewportHost,
} from "../../page-script/src/browser-env-idl.ts";
import { runtimeInvokesHandlerProperties } from "../../page-script/src/event-handler-attributes.ts";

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
const ATTRIBUTES: Record<string, string> = {
  BarProp: "visible",
  External: "",
  History: "length scrollRestoration state",
  MimeType: "type description suffixes enabledPlugin",
  MimeTypeArray: "length",
  Navigator:
    "userActivation maxTouchPoints appCodeName appName appVersion platform product productSub userAgent vendor vendorSub oscpu language languages onLine cookieEnabled plugins mimeTypes pdfViewerEnabled hardwareConcurrency",
  Plugin: "name description filename length",
  PluginArray: "length",
  Screen: "availWidth availHeight width height colorDepth pixelDepth",
  UserActivation: "hasBeenActive isActive",
  VisualViewport:
    "offsetLeft offsetTop pageLeft pageTop width height scale onresize onscroll onscrollend",
};
const OPERATIONS: Record<string, string> = {
  BarProp: "",
  External: "AddSearchProvider:0 IsSearchProviderInstalled:0",
  History: "go:0 back:0 forward:0 pushState:2 replaceState:2",
  MimeType: "",
  MimeTypeArray: "item:1 namedItem:1",
  Navigator:
    "taintEnabled:0 javaEnabled:0 registerProtocolHandler:2 unregisterProtocolHandler:2 sendBeacon:1",
  Plugin: "item:1 namedItem:1",
  PluginArray: "refresh:0 item:1 namedItem:1",
  Screen: "",
  UserActivation: "",
  VisualViewport: "",
};
const READWRITE = new Set(["scrollRestoration", "onresize", "onscroll", "onscrollend"]);

interface Nav extends Record<string, unknown> {
  readonly userActivation: { readonly hasBeenActive: boolean; readonly isActive: boolean };
  readonly languages: readonly string[];
  readonly plugins: {
    readonly length: number;
    item(index: number): object | null;
    namedItem(name: string): object | null;
    [Symbol.iterator](): Iterator<object>;
  };
  readonly mimeTypes: Nav["plugins"];
  taintEnabled(): boolean;
  javaEnabled(): boolean;
  registerProtocolHandler(scheme: string, url: string): void;
  unregisterProtocolHandler(scheme: string, url: string): void;
  sendBeacon(url: string, data?: unknown): boolean;
}

function freshEnv() {
  return createBrowserEnvIdl({ EventTarget });
}

function view<T extends object>(value: object): T {
  return value as T;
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
    getPlatform: () => "",
    getLanguage: () => "en-US",
    getLanguages: () => ["en-US"],
    getOnLine: () => true,
    getCookieEnabled: () => false,
    getCurrentUrl: () => "https://example.com/index.html",
    sendBeacon: (url) => {
      new URL(url, "https://example.com/index.html");
      return true;
    },
    ...overrides,
  };
}

function fakeHistory(): { backend: HistoryBackend; calls: string[] } {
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

describe("browser environment IDL", () => {
  it("publishes interface metadata, shapes and brand checks", () => {
    const { interfaces } = freshEnv();
    for (const name of INTERFACES) {
      const ctor = interfaces[name];
      expect(ctor.name, name).toBe(name);
      expect(ctor.length, name).toBe(0);
      expect(Object.prototype.toString.call(ctor.prototype), name).toBe(`[object ${name}]`);
      const parent = name === "VisualViewport" ? EventTarget : Function.prototype;
      expect(Object.getPrototypeOf(ctor), name).toBe(parent);
      expect(Object.getPrototypeOf(ctor.prototype), name).toBe(
        name === "VisualViewport" ? EventTarget.prototype : Object.prototype,
      );
      expect(() => Reflect.construct(ctor, []), name).toThrow("Illegal constructor");
      const proto = ctor.prototype;
      for (const attribute of (ATTRIBUTES[name] ?? "").split(" ").filter(Boolean)) {
        const descriptor = descriptorOf(proto, attribute);
        expect(descriptor.enumerable, `${name}.${attribute}`).toBe(true);
        expect(descriptor.get?.name, `${name}.${attribute}`).toBe(`get ${attribute}`);
        expect(descriptor.set?.name, `${name}.${attribute}`).toBe(
          READWRITE.has(attribute) ? `set ${attribute}` : undefined,
        );
        expect(() => getterOf(proto, attribute).call({}), `${name}.${attribute}`).toThrow(
          "Illegal invocation",
        );
      }
      for (const entry of (OPERATIONS[name] ?? "").split(" ").filter(Boolean)) {
        const [operation = "", length = ""] = entry.split(":");
        const method = methodOf(proto, operation);
        expect(method.length, `${name}.${operation}`).toBe(Number(length));
        expect(method.name, `${name}.${operation}`).toBe(operation);
        expect(() => method.call({}), `${name}.${operation}`).toThrow("Illegal invocation");
      }
    }
  });

  it("delegates History members and validates arguments", () => {
    const env = freshEnv();
    const { backend, calls } = fakeHistory();
    const history = view<HistoryBackend>(env.createHistory(backend));
    expect(history.length).toBe(3);
    expect(history.state).toEqual({ entry: 1 });
    history.scrollRestoration = "manual";
    history.pushState({ page: 2 }, "", "/next");
    history.replaceState({ page: 3 }, "unused", null);
    history.go(-2);
    history.go();
    history.back();
    history.forward();
    setterOf(env.interfaces.History.prototype, "scrollRestoration").call(history, "invalid");
    expect(backend.scrollRestoration).toBe("manual");
    expect(calls).toEqual([
      'pushState:{"page":2}::/next',
      'replaceState:{"page":3}:unused:null',
      "go:-2",
      "go:undefined",
      "back",
      "forward",
    ]);
    const proto = env.interfaces.History.prototype;
    expect(() => methodOf(proto, "pushState").call(history, {})).toThrow(
      "Failed to execute 'pushState': 2 argument(s) required, but only 1 present.",
    );
    expect(() => methodOf(proto, "replaceState").call(history)).toThrow(
      "Failed to execute 'replaceState': 2 argument(s) required, but only 0 present.",
    );
  });

  it("derives Navigator attributes, caches state and validates protocol handlers", () => {
    const env = freshEnv();
    let languages: readonly string[] = ["en-US"];
    const navigator = view<Nav>(env.createNavigator(host({ getLanguages: () => languages })));
    expect(navigator.userAgent).toBe("Mozilla/5.0 (Test) Kitesurf/1.0");
    expect(navigator.appVersion).toBe("5.0 (Test) Kitesurf/1.0");
    expect([
      navigator.appCodeName,
      navigator.appName,
      navigator.product,
      navigator.productSub,
    ]).toEqual(["Mozilla", "Netscape", "Gecko", "20030107"]);
    expect([navigator.language, navigator.onLine, navigator.cookieEnabled]).toEqual([
      "en-US",
      true,
      false,
    ]);
    expect([
      navigator.maxTouchPoints,
      navigator.hardwareConcurrency,
      navigator.pdfViewerEnabled,
    ]).toEqual([0, 4, false]);
    expect(navigator.taintEnabled()).toBe(false);
    expect(view<Nav>(freshEnv().createNavigator(host({ getUserAgent: () => "" }))).appVersion).toBe(
      "5.0",
    );
    const overridden = view<Nav>(
      freshEnv().createNavigator(
        host({
          getPlatform: () => "Linux x86_64",
          getOnLine: () => false,
          getCookieEnabled: () => true,
          getLanguage: () => "fr-FR",
          getLanguages: () => ["fr-FR", "fr"],
        }),
      ),
    );
    expect([
      overridden.platform,
      overridden.onLine,
      overridden.cookieEnabled,
      overridden.language,
    ]).toEqual(["Linux x86_64", false, true, "fr-FR"]);
    expect(navigator.plugins).toBe(navigator.plugins);
    expect(navigator.languages).toBe(navigator.languages);
    expect(Object.isFrozen(navigator.languages)).toBe(true);
    const first = navigator.languages;
    languages = ["en-US", "en"];
    expect(navigator.languages).not.toBe(first);
    expect(navigator.languages).toEqual(["en-US", "en"]);
    expect(() =>
      navigator.registerProtocolHandler("mailto", "https://example.com/?to=%s"),
    ).not.toThrow();
    expect(() =>
      navigator.registerProtocolHandler("WEB+CUSTOM", "https://example.com/?u=%s"),
    ).not.toThrow();
    expect(() =>
      navigator.unregisterProtocolHandler("tel", "https://example.com/?tel=%s"),
    ).not.toThrow();
    expect(
      errorName(() => navigator.registerProtocolHandler("javascript", "https://example.com/?q=%s")),
    ).toBe("SecurityError");
    expect(
      errorName(() => navigator.registerProtocolHandler("mailto", "https://example.com/?to=")),
    ).toBe("SyntaxError");
    expect(
      errorName(() => navigator.registerProtocolHandler("mailto", "https://other.test/?to=%s")),
    ).toBe("SecurityError");
    const proto = env.interfaces.Navigator.prototype;
    expect(() => methodOf(proto, "registerProtocolHandler").call(navigator, "mailto")).toThrow(
      "2 argument(s) required, but only 1 present.",
    );
    const sent: string[] = [];
    const delegated = view<Nav>(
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
  });

  it("backs userActivation and reads Screen and VisualViewport geometry", () => {
    const env = freshEnv();
    const navigator = view<Nav>(env.createNavigator(host()));
    const userActivation = navigator.userActivation;
    expect(userActivation).toBe(navigator.userActivation);
    expect(userActivation instanceof env.interfaces.UserActivation).toBe(true);
    expect([userActivation.hasBeenActive, userActivation.isActive]).toEqual([false, false]);

    let width = 1280;
    let height = 800;
    const screen = view<{
      width: number;
      height: number;
      availWidth: number;
      availHeight: number;
      colorDepth: number;
      pixelDepth: number;
      orientation: { type: string; angle: number };
    }>(env.createScreen({ getWidth: () => width, getHeight: () => height }));
    expect([screen.width, screen.height, screen.availWidth, screen.availHeight]).toEqual([
      1280, 800, 1280, 800,
    ]);
    expect([screen.colorDepth, screen.pixelDepth]).toEqual([24, 24]);
    const orientation = screen.orientation;
    expect([orientation.type, orientation.angle, screen.orientation]).toEqual([
      "landscape-primary",
      0,
      orientation,
    ]);
    width = 600;
    height = 900;
    expect([screen.width, screen.height, screen.orientation]).toEqual([600, 900, orientation]);
    expect(
      view<typeof screen>(freshEnv().createScreen({ getWidth: () => 100, getHeight: () => 200 }))
        .orientation.type,
    ).toBe("portrait-primary");

    const viewport = env.createVisualViewport({
      getWidth: () => 800,
      getHeight: () => 600,
      getPageLeft: () => 10,
      getPageTop: () => 20,
    });
    expect(viewport instanceof EventTarget).toBe(true);
    expect(viewport instanceof env.interfaces.VisualViewport).toBe(true);
    const vv = view<
      VisualViewportHost &
        EventTarget & {
          offsetLeft: number;
          offsetTop: number;
          scale: number;
          pageLeft: number;
          pageTop: number;
          width: number;
          height: number;
          onresize: ((event: Event) => void) | null;
          onscroll: ((event: Event) => void) | null;
          onscrollend: ((event: Event) => void) | null;
        }
    >(viewport);
    expect([
      vv.width,
      vv.height,
      vv.offsetLeft,
      vv.offsetTop,
      vv.scale,
      vv.pageLeft,
      vv.pageTop,
    ]).toEqual([800, 600, 0, 0, 1, 10, 20]);
    const order: string[] = [];
    const handler = (): void => {
      order.push("onresize");
    };
    vv.addEventListener("resize", () => order.push("listener"));
    vv.onresize = handler;
    expect(vv.onresize).toBe(handler);
    vv.dispatchEvent(new Event("resize"));
    vv.onresize = null;
    vv.dispatchEvent(new Event("resize"));
    // HTML runs a handler where it was first set: the shim EventTarget gives
    // ["listener", "onresize", "listener"]. A runtime EventTarget that calls the on<type>
    // property itself gives ["onresize", "listener", "listener"], a known limit of that runtime
    // rather than shim behaviour.
    expect(order).toEqual(
      runtimeInvokesHandlerProperties(EventTarget)
        ? ["onresize", "listener", "listener"]
        : ["listener", "onresize", "listener"],
    );
    const seen: string[] = [];
    vv.onresize = () => seen.push("first");
    vv.onresize = () => seen.push("second");
    vv.dispatchEvent(new Event("resize"));
    vv.onscroll = () => seen.push("scroll");
    vv.onscrollend = () => seen.push("scrollend");
    vv.dispatchEvent(new Event("scroll"));
    vv.dispatchEvent(new Event("scrollend"));
    expect(seen).toEqual(["second", "scroll", "scrollend"]);
  });

  it("exposes BarProp, External and the empty plugin model", () => {
    const env = freshEnv();
    expect(view<{ visible: boolean }>(env.createBarProp()).visible).toBe(true);
    expect(view<{ visible: boolean }>(env.createBarProp(false)).visible).toBe(false);
    const external = view<{ AddSearchProvider(): void; IsSearchProviderInstalled(): void }>(
      env.createExternal(),
    );
    expect([external.AddSearchProvider(), external.IsSearchProviderInstalled()]).toEqual([
      undefined,
      undefined,
    ]);
    expect(env.createExternal() instanceof env.interfaces.External).toBe(true);
    const empty = view<Nav>(env.createNavigator(host()));
    expect([
      empty.plugins.length,
      empty.plugins.item(0),
      empty.plugins.namedItem("PDF Viewer"),
    ]).toEqual([0, null, null]);
    expect([...empty.plugins]).toEqual([]);
    const proto = env.interfaces.PluginArray.prototype;
    expect(() => methodOf(proto, "item").call(empty.plugins)).toThrow(
      "Failed to execute 'item': 1 argument(s) required, but only 0 present.",
    );
    expect(methodOf(proto, "item").call(empty.plugins, 0)).toBeNull();
    expect(() => getterOf(proto, "length").call({})).toThrow("Illegal invocation");
  });
});
