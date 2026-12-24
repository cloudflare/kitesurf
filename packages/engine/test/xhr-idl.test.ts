// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The XMLHttpRequest WebIDL hierarchy and request lifecycle: interface objects, readyState
// constants, prototype accessors and operations, abort/error paths, ProgressEvent upload and
// download progress, responseType rules, MIME decoding and send() body serialization.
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
const EMPTY_NETWORK_ERROR = {
  status: 0,
  statusText: "",
  responseURL: "",
  headers: "",
  responseText: "",
};

let xhrIdl: any;
let EventTargetBase: any;
let KsProgressEvent: any;
let currentFetch: any = noFetch;

beforeAll(async () => {
  const pageScriptState = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const xhrModule = (await vi.importActual("../../page-script/src/xhr-idl.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;
  const trusted = (await vi.importActual("../../page-script/src/trusted-fetch.ts")) as any;
  // Engine-created events use the shim classes, and the shim EventTarget dispatches only those.
  pageScriptState.ksEventCtors.Event = shimEvents.KsEvent;
  pageScriptState.ksEventCtors.ProgressEvent = shimEvents.KsProgressEvent;
  Object.defineProperty(globalThis, "EventTarget", {
    value: shimNodes.KsEventTarget,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  globalThis.fetch = ((input: any, init: any) =>
    currentFetch(input, init, trusted.takeTrustedRequestMeta(init))) as typeof fetch;
  trusted.captureTrustedFetch();
  xhrIdl = xhrModule;
  EventTargetBase = shimNodes.KsEventTarget;
  KsProgressEvent = shimEvents.KsProgressEvent;
});

interface InterfaceOptions {
  fetch?: any;
}

function noFetch(): Promise<Response> {
  return Promise.reject(new TypeError("no fetch"));
}

function interfaces(options: InterfaceOptions = {}): any {
  currentFetch = options.fetch ?? noFetch;
  return xhrIdl.createXhrInterfaces({});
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

// Creates an XHR from the given deps, runs setup (open, headers, listeners) and send(body), and
// resolves once loadend fires.
async function request(
  options: InterfaceOptions,
  setup: (xhr: any) => void,
  body: unknown = null,
): Promise<any> {
  const xhr = new (interfaces(options).XMLHttpRequest)();
  const done = whenLoadEnd(xhr);
  setup(xhr);
  xhr.send(body);
  await done;
  return xhr;
}

function networkErrorState(xhr: any): Record<string, unknown> {
  return {
    status: xhr.status,
    statusText: xhr.statusText,
    responseURL: xhr.responseURL,
    headers: xhr.getAllResponseHeaders(),
    responseText: xhr.responseText,
  };
}

function okFetch(requests: any[]): any {
  return async (url: string, init: any) => {
    requests.push({ url, init });
    return new Response("ok");
  };
}

describe("XHR interface metadata", () => {
  it("defines interface objects, handlers, constants, attributes and uploads", () => {
    const {
      XMLHttpRequestEventTarget: Target,
      XMLHttpRequestUpload: Upload,
      XMLHttpRequest: Xhr,
    } = interfaces();
    for (const [ctor, name, parent, protoParent] of [
      [Target, "XMLHttpRequestEventTarget", EventTargetBase, EventTargetBase.prototype],
      [Upload, "XMLHttpRequestUpload", Target, Target.prototype],
      [Xhr, "XMLHttpRequest", Target, Target.prototype],
    ] as const) {
      expect(Object.getPrototypeOf(ctor)).toBe(parent);
      expect(Object.getPrototypeOf(ctor.prototype)).toBe(protoParent);
      expect(ctor.name).toBe(name);
      expect(ctor.length).toBe(0);
      expect(Object.prototype.toString.call(ctor.prototype)).toBe(`[object ${name}]`);
    }
    expect(() => new Target()).toThrow(TypeError);
    expect(() => new Upload()).toThrow(TypeError);

    for (const type of HANDLER_TYPES) {
      const descriptor = descriptorOf(Target.prototype, `on${type}`);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
      expect(Object.getOwnPropertyDescriptor(Upload.prototype, `on${type}`)).toBeUndefined();
      expect(Object.getOwnPropertyDescriptor(Xhr.prototype, `on${type}`)).toBeUndefined();
    }

    for (const [name, value] of Object.entries(READY_STATE_CONSTANTS)) {
      for (const target of [Xhr, Xhr.prototype]) {
        expect(descriptorOf(target, name)).toMatchObject({
          value,
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
    }

    expect(Object.getOwnPropertyNames(new Xhr())).toEqual([]);
    for (const name of READONLY_ATTRIBUTES) {
      const descriptor = descriptorOf(Xhr.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
    }
    for (const name of READWRITE_ATTRIBUTES) {
      const descriptor = descriptorOf(Xhr.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable]).toEqual([true, true]);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
    }
    for (const [name, length] of Object.entries(OPERATIONS)) {
      const descriptor = descriptorOf(Xhr.prototype, name);
      expect([descriptor.enumerable, descriptor.configurable, descriptor.writable]).toEqual([
        true,
        true,
        true,
      ]);
      expect(typeof descriptor.value).toBe("function");
      expect(descriptor.value.length).toBe(length);
    }

    const xhr = new Xhr();
    expect(xhr.upload).toBeInstanceOf(Upload);
    expect(xhr.upload).toBeInstanceOf(Target);
    expect(xhr.upload).toBeInstanceOf(EventTargetBase);
    expect(xhr.upload).not.toBe(new Xhr().upload);
  });

  it("rejects a foreign receiver on every attribute, operation and handler", () => {
    const { XMLHttpRequest: Xhr, XMLHttpRequestEventTarget: Target } = interfaces();
    const prototype = Xhr.prototype;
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
    for (const name of Object.keys(OPERATIONS)) {
      const operation = operationOf(prototype, name);
      expect(() => Reflect.apply(operation, {}, ["GET", "https://page.test/"])).toThrow(TypeError);
    }
    expect(() => Reflect.apply(getterOf(Target.prototype, "onload"), {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(setterOf(Target.prototype, "onload"), {}, [() => {}])).toThrow(
      TypeError,
    );
  });
});

describe("open()", () => {
  it.each([
    ["", "SyntaxError"],
    [" GET", "SyntaxError"],
    ["G:ET", "SyntaxError"],
    ["GET\n", "SyntaxError"],
    ["CONNECT", "SecurityError"],
    ["TRACE", "SecurityError"],
    ["TRACK", "SecurityError"],
  ] as const)("rejects method %j with %s", (method, expected) => {
    const xhr = new (interfaces().XMLHttpRequest)();
    expect(exceptionName(() => xhr.open(method, "https://page.test/"))).toBe(expected);
  });

  it("rejects bad URLs and arguments, defaults empty URLs and resolves relative URLs", async () => {
    const { XMLHttpRequest } = interfaces();
    const xhr = new XMLHttpRequest();
    expect(exceptionName(() => xhr.open("GET", "https://[invalid"))).toBe("SyntaxError");
    const open = operationOf(XMLHttpRequest.prototype, "open");
    expect(exceptionName(() => Reflect.apply(open, xhr, ["GET"]))).toBe("TypeError");

    const requests: any[] = [];
    const options = { fetch: okFetch(requests) };
    await request(options, (x) => x.open("GET", ""));
    expect(requests[0].url).toBe("about:blank");

    for (const method of ["get", "post", "patch"]) {
      await request(options, (x) => x.open(method, "https://page.test/"));
    }
    expect(requests.slice(1, 4).map((r) => r.init.method)).toEqual(["GET", "POST", "patch"]);

    const previous = Object.getOwnPropertyDescriptor(globalThis, "document");
    Object.defineProperty(globalThis, "document", {
      value: { baseURI: "https://page.test/dir/page" },
      configurable: true,
      writable: true,
    });
    try {
      const relative = await request(options, (x) => x.open("GET", "/api"));
      expect(relative.responseURL).toBe("https://page.test/api");
    } finally {
      if (previous) Object.defineProperty(globalThis, "document", previous);
      else Reflect.deleteProperty(globalThis, "document");
    }
    expect(requests[4].url).toBe("https://page.test/api");
  });
});

describe("withCredentials", () => {
  it("is writable in UNSENT and OPENED and rejects later states", async () => {
    const xhr = new (interfaces({ fetch: async () => new Response("ok") }).XMLHttpRequest)();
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

describe("send() lifecycle and response", () => {
  it("transitions OPENED to DONE and populates the response and credentials", async () => {
    const requests: any[] = [];
    const xhr = new (interfaces({
      fetch: async (url: unknown, init: any, meta: any) => {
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
      },
    }).XMLHttpRequest)();
    xhr.open("GET", "https://page.test/api");
    xhr.setRequestHeader("X-Test", "a");
    xhr.setRequestHeader("x-test", "b");
    xhr.setRequestHeader("Cookie", "leak=1");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.statusText).toBe("Created");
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

    const seen: Array<string | null> = [];
    await request(
      {
        fetch: async (_url: unknown, init: any) => {
          seen.push(init.headers.get("x-kitesurf-credentials"));
          return new Response("ok");
        },
      },
      (x) => {
        x.open("GET", "https://page.test/");
        x.withCredentials = true;
      },
    );
    expect(seen).toEqual(["include"]);
  });

  it("rejects setRequestHeader outside OPENED and with an invalid name or value", () => {
    const xhr = new (interfaces().XMLHttpRequest)();
    expect(exceptionName(() => xhr.setRequestHeader("x", "1"))).toBe("InvalidStateError");
    xhr.open("GET", "https://page.test/");
    expect(exceptionName(() => xhr.setRequestHeader("bad name", "1"))).toBe("SyntaxError");
    expect(exceptionName(() => xhr.setRequestHeader("x", "bad\nvalue"))).toBe("SyntaxError");
  });

  it("aborts an in-flight request and resets the instance", async () => {
    const seen: { signal: AbortSignal | null } = { signal: null };
    const { XMLHttpRequest } = interfaces({
      fetch: (_url: unknown, init: any) => {
        seen.signal = init.signal;
        return new Promise<Response>((_resolve, reject) => {
          init.signal.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        });
      },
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

  it("fires timeout and loadend as ProgressEvents and does not re-fire abort", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: (_url: string, init: any) =>
        new Promise<Response>((_resolve, reject) => {
          init.signal.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        }),
    });
    const xhr = new XMLHttpRequest();
    const events: Array<[string, boolean, number, number]> = [];
    let timeoutEvent: unknown = null;
    for (const type of ["timeout", "loadend", "abort"]) {
      xhr.addEventListener(type, (event: any) => {
        if (type === "timeout") timeoutEvent = event;
        events.push([type, event.lengthComputable, event.loaded, event.total]);
      });
    }
    xhr.open("GET", "https://page.test/slow");
    xhr.timeout = 5;
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(events.map(([type]) => type)).toEqual(["timeout", "loadend"]);
    expect(timeoutEvent).toBeInstanceOf(KsProgressEvent);
    expect(events[0]).toEqual(["timeout", false, 0, 0]);
    expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
    xhr.abort();
    expect(events.map(([type]) => type)).toEqual(["timeout", "loadend"]);
    expect(xhr.readyState).toBe(0);
  });

  it("locks responseType and rejects responseText for a non-text response", async () => {
    const json = await request(
      {
        fetch: async () =>
          new Response('{"a":1}', { headers: { "content-type": "application/json" } }),
      },
      (x) => {
        x.open("GET", "https://page.test/");
        x.responseType = "json";
      },
    );
    expect(json.response).toEqual({ a: 1 });
    expect(exceptionName(() => json.responseText)).toBe("InvalidStateError");
    expect(exceptionName(() => (json.responseType = "text"))).toBe("InvalidStateError");
  });
});

describe("abort() and error lifecycle", () => {
  it.each([2, 3])(
    "clears the network error state at readyState %i, inside loadend and after abort()",
    async (abortState) => {
      const { XMLHttpRequest } = interfaces({
        fetch: async () => new Response("<a/>", { headers: { "content-type": "application/xml" } }),
      });
      const xhr = new XMLHttpRequest();
      let urlBeforeAbort = "";
      let stateInLoadEnd: Record<string, unknown> | null = null;
      xhr.onreadystatechange = () => {
        if (xhr.readyState === abortState) {
          urlBeforeAbort = xhr.responseURL;
          xhr.abort();
        }
      };
      xhr.onloadend = () => {
        stateInLoadEnd = networkErrorState(xhr);
      };
      const done = whenLoadEnd(xhr);
      xhr.open("GET", "https://page.test/well-formed.xml");
      xhr.send();
      await done;
      expect(urlBeforeAbort).toBe("https://page.test/well-formed.xml");
      expect(stateInLoadEnd).toEqual(EMPTY_NETWORK_ERROR);
      expect(xhr.readyState).toBe(0);
      expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
    },
  );

  it("clears the network error state on DONE abort and keeps re-opened requests", async () => {
    const events: string[] = [];
    const doneXhr = await request({ fetch: async () => new Response("ok") }, (x) => {
      x.open("GET", "https://page.test/x");
      for (const type of ["abort", "loadend"]) x.addEventListener(type, () => events.push(type));
    });
    expect(doneXhr.responseURL).toBe("https://page.test/x");
    doneXhr.abort();
    expect(doneXhr.readyState).toBe(0);
    expect(networkErrorState(doneXhr)).toEqual(EMPTY_NETWORK_ERROR);
    expect(events).toEqual(["loadend"]);

    const reopenedXhr = new (interfaces({
      fetch: async () => new Response("ok"),
    }).XMLHttpRequest)();
    const states: number[] = [];
    let reopened = false;
    reopenedXhr.onreadystatechange = () => {
      states.push(reopenedXhr.readyState);
      if (reopenedXhr.readyState === 2) reopenedXhr.abort();
      else if (reopenedXhr.readyState === 4 && !reopened) {
        reopened = true;
        reopenedXhr.open("GET", "https://page.test/next");
      }
    };
    reopenedXhr.open("GET", "https://page.test/x");
    reopenedXhr.send();
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(reopened).toBe(true);
    expect(states).toEqual([1, 2, 4, 1]);
    expect(reopenedXhr.readyState).toBe(1);
  });

  it.each([
    ["a network error", () => Promise.reject(new TypeError("connection failed"))],
    [
      "a body error mid-stream",
      async () =>
        new Response(
          new ReadableStream({
            start(controller) {
              controller.error(new TypeError("bad chunk"));
            },
          }),
          { headers: { "content-type": "text/plain" } },
        ),
    ],
  ] as const)("clears the response on %s", async (_label, fetchImpl) => {
    const events: string[] = [];
    let textInError: string | null = null;
    const xhr = await request({ fetch: fetchImpl }, (x) => {
      x.onerror = () => {
        textInError = x.responseText;
      };
      for (const type of ["error", "load"]) x.addEventListener(type, () => events.push(type));
      x.open("GET", "https://page.test/x");
    });
    expect(events).toEqual(["error"]);
    expect(textInError).toBe("");
    expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
  });
});

describe("ProgressEvent and upload progress", () => {
  it.each([
    [
      "declared Content-Length",
      () => new Response("hello", { headers: { "content-length": "5" } }),
      5,
    ],
    ["body length fallback", () => new Response(new Uint8Array([1, 2, 3])), 3],
  ] as const)("fires all progress events with %s", async (_label, make, total) => {
    const seen: any[] = [];
    await request({ fetch: async () => make() }, (x) => {
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        x.addEventListener(type, (event: any) => {
          seen.push({
            type,
            progressEvent: event instanceof KsProgressEvent,
            lengthComputable: event.lengthComputable,
            loaded: event.loaded,
            total: event.total,
          });
        });
      }
      x.open("GET", "https://page.test/x");
    });
    expect(seen.map((entry) => entry.type)).toEqual(["loadstart", "progress", "load", "loadend"]);
    for (const entry of seen) expect(entry.progressEvent).toBe(true);
    expect(seen[0]).toMatchObject({ lengthComputable: false, loaded: 0, total: 0 });
    for (const entry of seen.slice(1)) {
      expect(entry).toMatchObject({ lengthComputable: true, loaded: total, total });
    }
  });

  it("fires upload progress only for listeners registered before send()", async () => {
    const upload: any[] = [];
    await request(
      { fetch: async () => new Response("ok") },
      (x) => {
        x.upload.onprogress = (event: any) =>
          upload.push({
            progressEvent: event instanceof KsProgressEvent,
            lengthComputable: event.lengthComputable,
            loaded: event.loaded,
            total: event.total,
          });
        x.open("POST", "https://page.test/up");
      },
      "data",
    );
    expect(upload).toEqual([{ progressEvent: true, lengthComputable: true, loaded: 4, total: 4 }]);

    const late: string[] = [];
    const xhr = new (interfaces({ fetch: async () => new Response("ok") }).XMLHttpRequest)();
    const done = whenLoadEnd(xhr);
    xhr.open("POST", "https://page.test/up");
    xhr.send("data");
    xhr.upload.onloadstart = () => late.push("loadstart");
    xhr.upload.onprogress = () => late.push("progress");
    xhr.upload.onload = () => late.push("load");
    await done;
    expect(late).toEqual([]);
  });
});

describe("responseType and sync rules", () => {
  it("ignores unknown responseTypes and enforces sync Window rules", async () => {
    const unknown = new (interfaces({ fetch: async () => new Response("hi") }).XMLHttpRequest)();
    let thrown: unknown = null;
    unknown.addEventListener("readystatechange", () => {
      if (unknown.readyState !== 3 && unknown.readyState !== 4) return;
      try {
        unknown.responseType = "nosuchtype";
      } catch (error) {
        thrown = error;
      }
    });
    const done = whenLoadEnd(unknown);
    unknown.open("GET", "https://page.test/x");
    unknown.send();
    await done;
    expect(thrown).toBeNull();
    expect(unknown.responseType).toBe("");

    const windowXhr = new (interfaces().XMLHttpRequest)();
    windowXhr.open("GET", "https://page.test/x", false);
    expect(exceptionName(() => (windowXhr.responseType = "text"))).toBe("InvalidAccessError");
    expect(exceptionName(() => (windowXhr.timeout = 5))).toBe("InvalidAccessError");
    expect(exceptionName(() => (windowXhr.withCredentials = true))).toBeNull();
    const timedOpen = new (interfaces().XMLHttpRequest)();
    timedOpen.timeout = 5;
    expect(exceptionName(() => timedOpen.open("GET", "https://page.test/x", false))).toBe(
      "InvalidAccessError",
    );
  });
});

describe("MIME overrides and response decoding", () => {
  it("decodes responseText by XML declaration, bogus override and HTML meta charset", async () => {
    const withByte = (prefix: string, byte: number, suffix: string) => {
      const head = new TextEncoder().encode(prefix);
      const tail = new TextEncoder().encode(suffix);
      const bytes = new Uint8Array(head.length + 1 + tail.length);
      bytes.set(head, 0);
      bytes[head.length] = byte;
      bytes.set(tail, head.length + 1);
      return bytes;
    };
    const xmlOptions = {
      fetch: async () =>
        new Response(withByte("<?xml version='1.0' encoding='windows-1252'?><x>", 0xe6, "</x>"), {
          headers: { "content-type": "application/xml" },
        }),
    };
    const emptyType = await request(xmlOptions, (x) => x.open("GET", "https://page.test/x"));
    expect(emptyType.responseText).toContain("\u00e6");
    const textType = await request(xmlOptions, (x) => {
      x.open("GET", "https://page.test/x");
      x.responseType = "text";
    });
    expect(textType.responseText).toContain("\ufffd");

    const bogus = await request(
      {
        fetch: async () =>
          new Response(new Uint8Array([0xff]), {
            headers: { "content-type": "text/html;charset=windows-1252" },
          }),
      },
      (x) => {
        x.open("GET", "https://page.test/x");
        x.overrideMimeType("bogus");
      },
    );
    expect(bogus.responseText).toBe("\u00ff");

    const decoded: string[] = [];
    class RecordingDOMParser {
      parseFromString(html: string): unknown {
        decoded.push(html);
        return { nodeType: 9, querySelector: () => null };
      }
    }
    const previous = Object.getOwnPropertyDescriptor(globalThis, "DOMParser");
    Object.defineProperty(globalThis, "DOMParser", {
      value: RecordingDOMParser,
      configurable: true,
      writable: true,
    });
    try {
      const htmlRequest = await request(
        {
          fetch: async () =>
            new Response(withByte("<!doctype html><meta charset=windows-1252><x>", 0xe6, "</x>"), {
              headers: { "content-type": "text/html" },
            }),
        },
        (x) => {
          x.open("GET", "https://page.test/x");
          x.responseType = "document";
        },
      );
      // The document response is parsed when the response is first read.
      expect(htmlRequest.response).not.toBeNull();
    } finally {
      if (previous) Object.defineProperty(globalThis, "DOMParser", previous);
      else Reflect.deleteProperty(globalThis, "DOMParser");
    }
    expect(decoded[0]).toContain("\u00e6");
  });

  it("uses overrideMimeType for blob types and strips URL fragments", async () => {
    const blob = await request(
      {
        fetch: async () =>
          new Response(new Uint8Array([0xff]), {
            headers: { "content-type": "text/html;charset=windows-1252" },
          }),
      },
      (x) => {
        x.open("GET", "https://page.test/x");
        x.responseType = "blob";
        x.overrideMimeType("bogus;charset=Shift_JIS");
      },
    );
    expect(blob.response.type).toBe("application/octet-stream");

    const noType = await request(
      { fetch: async () => new Response(new Uint8Array([1, 2, 3])) },
      (x) => {
        x.open("GET", "https://page.test/x");
        x.responseType = "blob";
      },
    );
    expect(noType.getResponseHeader("content-type")).toBeNull();
    expect(noType.response.type).toBe("text/xml");

    const fragment = await request({ fetch: async () => new Response("ok") }, (x) =>
      x.open("GET", "https://page.test/x#fragment"),
    );
    expect(fragment.responseURL).toBe("https://page.test/x");
  });
});

describe("send() body and request headers", () => {
  it.each([
    ["\ud83d", [0xef, 0xbf, 0xbd]],
    ["a\udc94b", [0x61, 0xef, 0xbf, 0xbd, 0x62]],
    ["\ud83d\udc94", [0xf0, 0x9f, 0x92, 0x94]],
  ] as const)("replaces unpaired surrogates in %j with U+FFFD", async (body, expected) => {
    const requests: any[] = [];
    await request({ fetch: okFetch(requests) }, (x) => x.open("POST", "https://page.test/x"), body);
    expect(Array.from(requests[0].init.body as Uint8Array)).toEqual([...expected]);
    expect((requests[0].init.headers as Headers).get("content-type")).toBe(
      "text/plain;charset=UTF-8",
    );
  });

  it.each([
    [null, "application/x-www-form-urlencoded;charset=UTF-8"],
    ["text/plain;charset=windows-1252", "text/plain;charset=UTF-8"],
    ["application/xml", "application/xml"],
  ] as const)(
    "sends URLSearchParams with author Content-Type %j",
    async (authorContentType, expectedContentType) => {
      const requests: any[] = [];
      await request(
        { fetch: okFetch(requests) },
        (x) => {
          x.open("POST", "https://page.test/x");
          if (authorContentType !== null) x.setRequestHeader("Content-Type", authorContentType);
        },
        new URLSearchParams("a=b"),
      );
      const headers = requests[0].init.headers as Headers;
      expect(headers.get("content-type")).toBe(expectedContentType);
      expect(new TextDecoder().decode(requests[0].init.body)).toBe("a=b");
    },
  );

  it.each([
    [new Blob(["data"]), null],
    [new Blob(["data"], { type: "application/xml" }), "application/xml"],
  ] as const)("uses a Blob type only when it has one", async (body, expected) => {
    const requests: any[] = [];
    await request({ fetch: okFetch(requests) }, (x) => x.open("POST", "https://page.test/x"), body);
    expect((requests[0].init.headers as Headers).get("content-type")).toBe(expected);
  });

  it("sends no GET/HEAD body, filters overrides and strips x-kitesurf-* headers", async () => {
    const requests: any[] = [];
    const options = { fetch: okFetch(requests) };
    for (const method of ["GET", "HEAD"]) {
      await request(
        options,
        (x) => x.open(method, "https://page.test/x"),
        new URLSearchParams("a=b"),
      );
    }
    for (const index of [0, 1]) {
      expect(requests[index].init.body).toBeUndefined();
      expect((requests[index].init.headers as Headers).get("content-type")).toBeNull();
    }

    const overrides: Array<[string, string, string | null]> = [
      ["X-HTTP-Method-Override", "TRACE", null],
      ["X-HTTP-Method", "GET, track", null],
      ["X-Method-Override", " connect", null],
      ["X-HTTP-Method-Override", "GETTRACE", "GETTRACE"],
      ["X-HTTP-Method-Override", "GET", "GET"],
      ["X-HTTP-Method-Override", '",TRACE",', '",TRACE",'],
    ];
    for (const [name, value, forwarded] of overrides) {
      await request(options, (x) => {
        x.open("POST", "https://page.test/x");
        x.setRequestHeader(name, value);
      });
      expect((requests[requests.length - 1].init.headers as Headers).get(name.toLowerCase())).toBe(
        forwarded,
      );
    }

    await request(options, (x) => {
      x.open("GET", "https://page.test/echo");
      x.setRequestHeader("X-Kitesurf-Allow-Cross-Origin", "1");
      x.setRequestHeader("X-Custom-Header", "keep");
    });
    const headers = requests[requests.length - 1].init.headers as Headers;
    expect(headers.get("x-kitesurf-allow-cross-origin")).toBeNull();
    expect(headers.get("x-kitesurf-credentials")).toBe("same-origin");
    expect(headers.get("x-custom-header")).toBe("keep");
  });
});
