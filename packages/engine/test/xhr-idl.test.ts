// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The XMLHttpRequest WebIDL hierarchy: interface objects, readyState constants, prototype
// accessors and operations, plus the request lifecycle the IDL describes.
// The page-script modules load through vi.importActual: engine's tsconfig must not check them.

import { beforeAll, describe, expect, it, vi } from "vitest";

const HANDLER_TYPES = ["loadstart", "progress", "abort", "error", "load", "timeout", "loadend"];

const READONLY_ATTRIBUTES = [
  "readyState",
  "responseURL",
  "status",
  "statusText",
  "upload",
  "response",
  "responseText",
  "responseXML",
];

const READWRITE_ATTRIBUTES = ["timeout", "withCredentials", "responseType", "onreadystatechange"];

const OPERATIONS: Record<string, number> = {
  open: 2,
  setRequestHeader: 2,
  send: 0,
  abort: 0,
  getResponseHeader: 1,
  getAllResponseHeaders: 0,
  overrideMimeType: 1,
};

const READY_STATE_CONSTANTS: Record<string, number> = {
  UNSENT: 0,
  OPENED: 1,
  HEADERS_RECEIVED: 2,
  LOADING: 3,
  DONE: 4,
};

interface XhrInterfaces {
  XMLHttpRequestEventTarget: any;
  XMLHttpRequestUpload: any;
  XMLHttpRequest: any;
}

let xhrIdl: any;
let EventTargetBase: any;

beforeAll(async () => {
  const pageScriptState = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const xhrModule = (await vi.importActual("../../page-script/src/xhr-idl.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;
  // Engine-created events use the shim classes, and the shim EventTarget dispatches only those.
  pageScriptState.ksEventCtors.Event = shimEvents.KsEvent;
  xhrIdl = xhrModule;
  EventTargetBase = shimNodes.KsEventTarget;
});

function noFetch(): Promise<Response> {
  return Promise.reject(new TypeError("no fetch"));
}

function interfaces(fetch: any = noFetch, parseXml?: any): XhrInterfaces {
  return xhrIdl.createXhrInterfaces({ EventTarget: EventTargetBase, fetch, parseXml });
}

function descriptorOf(target: object, name: string): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(target, name);
  if (!descriptor) throw new Error(`${name} is not an own property`);
  return descriptor;
}

function getterOf(target: object, name: string): (this: unknown) => unknown {
  const getter = descriptorOf(target, name).get;
  if (!getter) throw new Error(`${name} has no getter`);
  return getter;
}

function setterOf(target: object, name: string): (this: unknown, value: unknown) => void {
  const setter = descriptorOf(target, name).set;
  if (!setter) throw new Error(`${name} has no setter`);
  return setter;
}

function operationOf(target: object, name: string): (...args: unknown[]) => unknown {
  const value = descriptorOf(target, name).value;
  if (typeof value !== "function") throw new Error(`${name} is not a function`);
  return value;
}

function exceptionName(run: () => void): string | null {
  try {
    run();
  } catch (error) {
    const name = (error as { name?: unknown }).name;
    return typeof name === "string" ? name : null;
  }
  return null;
}

function whenLoadEnd(xhr: any): Promise<void> {
  return new Promise((resolve) => xhr.addEventListener("loadend", () => resolve()));
}

function withDocumentBase(base: string, run: () => Promise<void>): Promise<void> {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", {
    value: { baseURI: base },
    configurable: true,
    writable: true,
  });
  const restore = (): void => {
    if (previous) Object.defineProperty(globalThis, "document", previous);
    else Reflect.deleteProperty(globalThis, "document");
  };
  return run().finally(restore);
}

describe("XMLHttpRequestEventTarget IDL", () => {
  it("inherits the EventTarget interface object and prototype", () => {
    const { XMLHttpRequestEventTarget } = interfaces();
    expect(Object.getPrototypeOf(XMLHttpRequestEventTarget)).toBe(EventTargetBase);
    expect(Object.getPrototypeOf(XMLHttpRequestEventTarget.prototype)).toBe(
      EventTargetBase.prototype,
    );
    expect(XMLHttpRequestEventTarget.name).toBe("XMLHttpRequestEventTarget");
    expect(XMLHttpRequestEventTarget.length).toBe(0);
    expect(Object.prototype.toString.call(XMLHttpRequestEventTarget.prototype)).toBe(
      "[object XMLHttpRequestEventTarget]",
    );
    expect(() => new XMLHttpRequestEventTarget()).toThrow(TypeError);
  });

  it("owns the seven event handler attributes as enumerable accessors", () => {
    const { XMLHttpRequestEventTarget } = interfaces();
    for (const type of HANDLER_TYPES) {
      const descriptor = descriptorOf(XMLHttpRequestEventTarget.prototype, `on${type}`);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
    }
  });
});

describe("XMLHttpRequestUpload IDL", () => {
  it("inherits XMLHttpRequestEventTarget without owning its handlers", () => {
    const { XMLHttpRequestEventTarget, XMLHttpRequestUpload } = interfaces();
    expect(Object.getPrototypeOf(XMLHttpRequestUpload)).toBe(XMLHttpRequestEventTarget);
    expect(Object.getPrototypeOf(XMLHttpRequestUpload.prototype)).toBe(
      XMLHttpRequestEventTarget.prototype,
    );
    expect(XMLHttpRequestUpload.name).toBe("XMLHttpRequestUpload");
    expect(XMLHttpRequestUpload.length).toBe(0);
    expect(Object.prototype.toString.call(XMLHttpRequestUpload.prototype)).toBe(
      "[object XMLHttpRequestUpload]",
    );
    expect(() => new XMLHttpRequestUpload()).toThrow(TypeError);
    for (const type of HANDLER_TYPES) {
      expect(
        Object.getOwnPropertyDescriptor(XMLHttpRequestUpload.prototype, `on${type}`),
      ).toBeUndefined();
    }
  });
});

describe("XMLHttpRequest IDL", () => {
  it("inherits XMLHttpRequestEventTarget and reports its class string", () => {
    const { XMLHttpRequestEventTarget, XMLHttpRequest } = interfaces();
    expect(Object.getPrototypeOf(XMLHttpRequest)).toBe(XMLHttpRequestEventTarget);
    expect(Object.getPrototypeOf(XMLHttpRequest.prototype)).toBe(
      XMLHttpRequestEventTarget.prototype,
    );
    expect(XMLHttpRequest.name).toBe("XMLHttpRequest");
    expect(XMLHttpRequest.length).toBe(0);
    expect(Object.prototype.toString.call(XMLHttpRequest.prototype)).toBe(
      "[object XMLHttpRequest]",
    );
  });

  it("defines the readyState constants on the interface object and its prototype", () => {
    const { XMLHttpRequest } = interfaces();
    for (const [name, value] of Object.entries(READY_STATE_CONSTANTS)) {
      for (const target of [XMLHttpRequest, XMLHttpRequest.prototype]) {
        const descriptor = descriptorOf(target, name);
        expect([
          descriptor.value,
          descriptor.writable,
          descriptor.enumerable,
          descriptor.configurable,
        ]).toEqual([value, false, true, false]);
      }
    }
  });

  it("defines every attribute as an own enumerable accessor and no own instance data", () => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(Object.getOwnPropertyNames(xhr)).toEqual([]);
    for (const name of READONLY_ATTRIBUTES) {
      const descriptor = descriptorOf(XMLHttpRequest.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
    }
    for (const name of READWRITE_ATTRIBUTES) {
      const descriptor = descriptorOf(XMLHttpRequest.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
    }
  });

  it("defines the seven operations as own enumerable functions with IDL lengths", () => {
    const { XMLHttpRequest } = interfaces();
    for (const [name, length] of Object.entries(OPERATIONS)) {
      const descriptor = descriptorOf(XMLHttpRequest.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable, descriptor.writable]).toEqual([
        true,
        true,
        true,
      ]);
      expect(typeof descriptor.value).toBe("function");
      expect(descriptor.value.length).toBe(length);
    }
  });

  it("gives each instance its own XMLHttpRequestUpload", () => {
    const { XMLHttpRequest, XMLHttpRequestUpload, XMLHttpRequestEventTarget } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(xhr.upload).toBeInstanceOf(XMLHttpRequestUpload);
    expect(xhr.upload).toBeInstanceOf(XMLHttpRequestEventTarget);
    expect(xhr.upload).toBeInstanceOf(EventTargetBase);
    expect(xhr.upload).not.toBe(new XMLHttpRequest().upload);
  });
});

describe("brand checks", () => {
  it("rejects a foreign receiver on every attribute", () => {
    const { XMLHttpRequest, XMLHttpRequestEventTarget } = interfaces();
    const prototype = XMLHttpRequest.prototype;
    for (const name of [...READONLY_ATTRIBUTES, ...READWRITE_ATTRIBUTES]) {
      const getter = getterOf(prototype, name);
      expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
      expect(() => Reflect.apply(getter, prototype, [])).toThrow(TypeError);
    }
    for (const name of READWRITE_ATTRIBUTES) {
      const setter = setterOf(prototype, name);
      expect(() => Reflect.apply(setter, {}, [1])).toThrow(TypeError);
      expect(() => Reflect.apply(setter, prototype, [1])).toThrow(TypeError);
    }
    expect(() =>
      Reflect.apply(getterOf(XMLHttpRequestEventTarget.prototype, "onload"), {}, []),
    ).toThrow(TypeError);
    expect(() =>
      Reflect.apply(setterOf(XMLHttpRequestEventTarget.prototype, "onload"), {}, [() => {}]),
    ).toThrow(TypeError);
  });

  it("rejects a foreign receiver on every operation", () => {
    const { XMLHttpRequest } = interfaces();
    for (const name of Object.keys(OPERATIONS)) {
      const operation = operationOf(XMLHttpRequest.prototype, name);
      expect(() => Reflect.apply(operation, {}, ["GET", "https://page.test/"])).toThrow(TypeError);
    }
  });

  it("keeps the event handler attributes off XMLHttpRequest.prototype", () => {
    const { XMLHttpRequest } = interfaces();
    for (const type of HANDLER_TYPES) {
      expect(
        Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, `on${type}`),
      ).toBeUndefined();
    }
  });
});

describe("open()", () => {
  it.each(["", " GET", "G:ET", "GET\n"])("rejects %j as a method token", (method) => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(exceptionName(() => xhr.open(method, "https://page.test/"))).toBe("SyntaxError");
  });

  it.each(["CONNECT", "TRACE", "TRACK"])("rejects the forbidden method %s", (method) => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(exceptionName(() => xhr.open(method, "https://page.test/"))).toBe("SecurityError");
  });

  it("rejects a URL that cannot be resolved", () => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(exceptionName(() => xhr.open("GET", "https://[invalid"))).toBe("SyntaxError");
  });

  it("requires two arguments", () => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    const open = operationOf(XMLHttpRequest.prototype, "open");
    expect(exceptionName(() => Reflect.apply(open, xhr, ["GET"]))).toBe("TypeError");
  });

  it("normalizes standard methods and preserves a custom method's case", async () => {
    const methods: string[] = [];
    const { XMLHttpRequest } = interfaces(async (_url: unknown, init: any) => {
      methods.push(init.method);
      return new Response("ok");
    });
    for (const method of ["get", "post", "patch"]) {
      const xhr = new XMLHttpRequest();
      const done = whenLoadEnd(xhr);
      xhr.open(method, "https://page.test/");
      xhr.send();
      await done;
    }
    expect(methods).toEqual(["GET", "POST", "patch"]);
  });

  it("resolves a relative URL against the document base", async () => {
    const urls: string[] = [];
    await withDocumentBase("https://page.test/dir/page", async () => {
      const { XMLHttpRequest } = interfaces(async (url: unknown) => {
        urls.push(String(url));
        return new Response("ok");
      });
      const xhr = new XMLHttpRequest();
      const done = whenLoadEnd(xhr);
      xhr.open("GET", "/api");
      xhr.send();
      await done;
      expect(xhr.responseURL).toBe("https://page.test/api");
    });
    expect(urls).toEqual(["https://page.test/api"]);
  });

  it("keeps the empty-URL fallback at about:blank", async () => {
    const urls: string[] = [];
    const { XMLHttpRequest } = interfaces(async (url: unknown) => {
      urls.push(String(url));
      return new Response("ok");
    });
    const xhr = new XMLHttpRequest();
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "");
    xhr.send();
    await done;
    expect(urls).toEqual(["about:blank"]);
  });
});

describe("withCredentials", () => {
  it("is writable in UNSENT and OPENED and rejects later states", async () => {
    const { XMLHttpRequest } = interfaces(async () => new Response("ok"));
    const xhr = new XMLHttpRequest();
    xhr.withCredentials = true;
    expect(xhr.withCredentials).toBe(true);
    xhr.open("GET", "https://page.test/");
    xhr.withCredentials = false;
    expect(xhr.withCredentials).toBe(false);
    const done = whenLoadEnd(xhr);
    xhr.send();
    expect(exceptionName(() => (xhr.withCredentials = true))).toBe("InvalidStateError");
    await done;
    expect(exceptionName(() => (xhr.withCredentials = true))).toBe("InvalidStateError");
  });
});

describe("event handler ordering", () => {
  it("runs onreadystatechange in registration order with addEventListener", () => {
    const { XMLHttpRequest } = interfaces();
    const order: string[] = [];
    const xhr = new XMLHttpRequest();
    xhr.onreadystatechange = () => order.push("handler");
    xhr.addEventListener("readystatechange", () => order.push("listener"));
    xhr.open("GET", "https://page.test/");
    expect(order).toEqual(["handler", "listener"]);
  });

  it("keeps the handler's position when it is replaced", () => {
    const { XMLHttpRequest } = interfaces();
    const order: string[] = [];
    const xhr = new XMLHttpRequest();
    xhr.onreadystatechange = () => order.push("first");
    xhr.addEventListener("readystatechange", () => order.push("listener"));
    xhr.onreadystatechange = () => order.push("second");
    xhr.open("GET", "https://page.test/");
    expect(order).toEqual(["second", "listener"]);
  });

  it("runs a listener registered before the handler first", () => {
    const { XMLHttpRequest } = interfaces();
    const order: string[] = [];
    const xhr = new XMLHttpRequest();
    xhr.addEventListener("readystatechange", () => order.push("listener"));
    xhr.onreadystatechange = () => order.push("handler");
    xhr.open("GET", "https://page.test/");
    expect(order).toEqual(["listener", "handler"]);
  });

  it("clears the handler when it is set to a non-object", () => {
    const { XMLHttpRequest } = interfaces();
    const order: string[] = [];
    const xhr = new XMLHttpRequest();
    xhr.onreadystatechange = () => order.push("handler");
    xhr.onreadystatechange = null;
    expect(xhr.onreadystatechange).toBeNull();
    xhr.open("GET", "https://page.test/");
    expect(order).toEqual([]);
  });
});

describe("send()", () => {
  it("transitions OPENED to DONE and populates the response", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces(async (url: unknown, init: any, meta: any) => {
      requests.push({ url, init, meta });
      return new Response("hello", {
        status: 201,
        statusText: "Created",
        headers: {
          "content-type": "text/plain; charset=utf-8",
          "set-cookie": "sid=SECRET",
          "x-b": "2",
          "a-first": "1",
        },
      });
    });
    const xhr = new XMLHttpRequest();
    const states: number[] = [];
    xhr.addEventListener("readystatechange", () => states.push(xhr.readyState));
    const events: string[] = [];
    for (const type of ["loadstart", "load", "loadend", "error", "timeout"]) {
      xhr.addEventListener(type, () => events.push(type));
    }
    xhr.open("GET", "https://page.test/api");
    xhr.setRequestHeader("X-Test", "a");
    xhr.setRequestHeader("x-test", "b");
    xhr.setRequestHeader("Cookie", "leak=1");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(states).toEqual([1, 2, 3, 4]);
    expect(events).toEqual(["loadstart", "load", "loadend"]);
    expect(xhr.readyState).toBe(4);
    expect(xhr.status).toBe(201);
    expect(xhr.statusText).toBe("Created");
    expect(xhr.responseURL).toBe("https://page.test/api");
    expect(xhr.responseText).toBe("hello");
    expect(xhr.response).toBe("hello");
    expect(xhr.getResponseHeader("set-cookie")).toBeNull();
    expect(xhr.getResponseHeader("content-type")).toBe("text/plain; charset=utf-8");
    expect(xhr.getAllResponseHeaders()).toBe(
      "a-first: 1\r\ncontent-type: text/plain; charset=utf-8\r\nx-b: 2\r\n",
    );

    const headers = requests[0].init.headers as Headers;
    expect(headers.get("x-test")).toBe("a, b");
    expect(headers.get("cookie")).toBeNull();
    expect(headers.get("x-kitesurf-credentials")).toBe("same-origin");
    expect(requests[0].init.method).toBe("GET");
    expect(requests[0].meta).toEqual({ resourceType: "XHR", initiator: "script" });
  });

  it("sends the credentials carrier that withCredentials selects", async () => {
    const seen: Array<string | null> = [];
    const { XMLHttpRequest } = interfaces(async (_url: unknown, init: any) => {
      seen.push(init.headers.get("x-kitesurf-credentials"));
      return new Response("ok");
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/");
    xhr.withCredentials = true;
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;
    expect(seen).toEqual(["include"]);
  });

  it("rejects setRequestHeader outside OPENED and with an invalid name or value", () => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(exceptionName(() => xhr.setRequestHeader("x", "1"))).toBe("InvalidStateError");
    xhr.open("GET", "https://page.test/");
    expect(exceptionName(() => xhr.setRequestHeader("bad name", "1"))).toBe("SyntaxError");
    expect(exceptionName(() => xhr.setRequestHeader("x", "bad\nvalue"))).toBe("SyntaxError");
  });

  it("aborts an in-flight request and resets the instance", async () => {
    const seen: { signal: AbortSignal | null } = { signal: null };
    const { XMLHttpRequest } = interfaces((_url: unknown, init: any) => {
      seen.signal = init.signal;
      return new Promise<Response>((_resolve, reject) => {
        init.signal.addEventListener("abort", () =>
          reject(new DOMException("aborted", "AbortError")),
        );
      });
    });
    const xhr = new XMLHttpRequest();
    const states: number[] = [];
    const events: string[] = [];
    xhr.addEventListener("readystatechange", () => states.push(xhr.readyState));
    for (const type of ["abort", "loadend", "error"]) {
      xhr.addEventListener(type, () => events.push(type));
    }
    xhr.open("GET", "https://page.test/");
    xhr.send();
    xhr.abort();

    expect(states).toEqual([1, 4]);
    expect(events).toEqual(["abort", "loadend"]);
    expect(xhr.readyState).toBe(0);
    expect(xhr.status).toBe(0);
    expect(seen.signal?.aborted).toBe(true);
    await Promise.resolve();
    expect(events).toEqual(["abort", "loadend"]);
  });

  it("fires timeout and loadend when the request exceeds the timeout", async () => {
    const { XMLHttpRequest } = interfaces(
      (_url: unknown, init: any) =>
        new Promise<Response>((_resolve, reject) => {
          init.signal.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        }),
    );
    const xhr = new XMLHttpRequest();
    const events: string[] = [];
    for (const type of ["timeout", "loadend", "error"]) {
      xhr.addEventListener(type, () => events.push(type));
    }
    xhr.open("GET", "https://page.test/");
    xhr.timeout = 5;
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;
    expect(events).toEqual(["timeout", "loadend"]);
    expect(xhr.status).toBe(0);
  });

  it("locks responseType and rejects responseText for a non-text response", async () => {
    const { XMLHttpRequest } = interfaces(
      async () => new Response('{"a":1}', { headers: { "content-type": "application/json" } }),
    );
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/");
    xhr.responseType = "json";
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;
    expect(xhr.response).toEqual({ a: 1 });
    expect(exceptionName(() => xhr.responseText)).toBe("InvalidStateError");
    expect(exceptionName(() => (xhr.responseType = "text"))).toBe("InvalidStateError");
  });

  it("parses an XML document response through the injected parser", async () => {
    const calls: any[] = [];
    const document = { marker: "xml" };
    const { XMLHttpRequest } = interfaces(
      async () => new Response("<a/>", { headers: { "content-type": "text/xml; charset=utf-8" } }),
      (bytes: Uint8Array, charset: string | null, url: string, essence: string) => {
        calls.push([bytes, charset, url, essence]);
        return document;
      },
    );
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/doc.xml");
    xhr.responseType = "document";
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;
    expect(xhr.responseXML).toBe(document);
    expect(xhr.response).toBe(document);
    expect(calls).toHaveLength(1);
    expect(calls[0].slice(1)).toEqual(["utf-8", "https://page.test/doc.xml", "text/xml"]);
  });
});

describe("installXhr", () => {
  it("installs the three interfaces on globalThis", () => {
    const names = ["XMLHttpRequest", "XMLHttpRequestEventTarget", "XMLHttpRequestUpload"];
    const previous = names.map(
      (name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
    );
    try {
      const installed = xhrIdl.installXhr({ EventTarget: EventTargetBase, fetch: noFetch });
      expect((globalThis as any).XMLHttpRequest).toBe(installed.XMLHttpRequest);
      expect((globalThis as any).XMLHttpRequestEventTarget).toBe(
        installed.XMLHttpRequestEventTarget,
      );
      expect((globalThis as any).XMLHttpRequestUpload).toBe(installed.XMLHttpRequestUpload);
    } finally {
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
    }
  });

  it("drops page-set x-kitesurf-* headers before forwarding to trusted fetch", async () => {
    const seen: Headers[] = [];
    const { XMLHttpRequest } = xhrIdl.createXhrInterfaces({
      EventTarget: EventTargetBase,
      fetch: async (_url: string, init: RequestInit) => {
        seen.push(new Headers(init.headers));
        return new Response("ok", { status: 200 });
      },
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://example.test/echo");
    xhr.setRequestHeader("X-Kitesurf-Allow-Cross-Origin", "1");
    xhr.setRequestHeader("X-Custom-Header", "keep");
    await new Promise<void>((resolve) => {
      xhr.onloadend = () => resolve();
      xhr.send();
    });
    expect(seen).toHaveLength(1);
    const forwarded = seen[0];
    expect(forwarded).toBeDefined();
    expect(forwarded?.get("x-kitesurf-allow-cross-origin")).toBeNull();
    expect(forwarded?.get("x-kitesurf-credentials")).toBe("same-origin");
    expect(forwarded?.get("x-custom-header")).toBe("keep");
  });
});
