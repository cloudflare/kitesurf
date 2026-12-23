// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XHR depth: abort/error lifecycle, ProgressEvent upload and download progress, responseType
// rules, MIME/override decoding, and send() body serialization. The page-script modules load
// through vi.importActual because engine's tsconfig must not check them.

import { beforeAll, describe, expect, it, vi } from "vitest";

let xhrIdl: any;
let EventTargetBase: any;
let KsProgressEvent: any;

beforeAll(async () => {
  const pageScriptState = (await vi.importActual("../../page-script/src/state.ts")) as any;
  const xhrModule = (await vi.importActual("../../page-script/src/xhr-idl.ts")) as any;
  const shimEvents = (await vi.importActual("../../dom-shim/src/events/event.ts")) as any;
  const shimWebEvents = (await vi.importActual("../../dom-shim/src/events/web-events.ts")) as any;
  const shimNodes = (await vi.importActual("../../dom-shim/src/node-base.ts")) as any;
  // Engine-created events use the shim classes, and the shim EventTarget dispatches only those.
  pageScriptState.ksEventCtors.Event = shimEvents.KsEvent;
  xhrIdl = xhrModule;
  EventTargetBase = shimNodes.KsEventTarget;
  KsProgressEvent = shimWebEvents.KsProgressEvent;
});

interface InterfaceOptions {
  fetch?: any;
  parseXml?: any;
  isWindow?: boolean;
}

function interfaces(options: InterfaceOptions = {}): any {
  return xhrIdl.createXhrInterfaces({
    EventTarget: EventTargetBase,
    fetch: options.fetch ?? (() => Promise.reject(new TypeError("no fetch"))),
    parseXml: options.parseXml,
    isWindow: options.isWindow ?? true,
    ProgressEvent: KsProgressEvent,
  });
}

function whenLoadEnd(xhr: any): Promise<void> {
  return new Promise((resolve) => xhr.addEventListener("loadend", () => resolve()));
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

function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 10));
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

function withGlobal(name: string, value: unknown, run: () => Promise<void>): Promise<void> {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  const restore = (): void => {
    if (previous) Object.defineProperty(globalThis, name, previous);
    else Reflect.deleteProperty(globalThis, name);
  };
  return run().finally(restore);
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

const EMPTY_NETWORK_ERROR = {
  status: 0,
  statusText: "",
  responseURL: "",
  headers: "",
  responseText: "",
};

function bytesOf(value: unknown): number[] {
  return Array.from(value as Uint8Array);
}

function requestBody(requests: any[], index: number): Uint8Array {
  return requests[index].init.body as Uint8Array;
}

function requestHeaders(requests: any[], index: number): Headers {
  return requests[index].init.headers as Headers;
}

function okFetch(requests: any[]): any {
  return async (url: string, init: any) => {
    requests.push({ url, init });
    return new Response("ok");
  };
}

function xmlBytes(contentByte: number): Uint8Array {
  const prefix = new TextEncoder().encode("<?xml version='1.0' encoding='windows-1252'?><x>");
  const suffix = new TextEncoder().encode("</x>");
  const bytes = new Uint8Array(prefix.length + 1 + suffix.length);
  bytes.set(prefix, 0);
  bytes[prefix.length] = contentByte;
  bytes.set(suffix, prefix.length + 1);
  return bytes;
}

function htmlBytes(contentByte: number): Uint8Array {
  const prefix = new TextEncoder().encode("<!doctype html><meta charset=windows-1252><x>");
  const suffix = new TextEncoder().encode("</x>");
  const bytes = new Uint8Array(prefix.length + 1 + suffix.length);
  bytes.set(prefix, 0);
  bytes[prefix.length] = contentByte;
  bytes.set(suffix, prefix.length + 1);
  return bytes;
}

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

  it("clears the network error state when aborting a DONE request without firing abort", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("ok") });
    const xhr = new XMLHttpRequest();
    const events: string[] = [];
    for (const type of ["abort", "loadend"]) xhr.addEventListener(type, () => events.push(type));
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(xhr.responseURL).toBe("https://page.test/x");
    xhr.abort();
    expect(xhr.readyState).toBe(0);
    expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
    expect(events).toEqual(["loadend"]);
  });

  it("keeps a re-opened request OPENED and stops stale transitions", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("ok") });
    const xhr = new XMLHttpRequest();
    const states: number[] = [];
    let reopened = false;
    xhr.onreadystatechange = () => {
      states.push(xhr.readyState);
      if (xhr.readyState === 2) {
        xhr.abort();
      } else if (xhr.readyState === 4 && !reopened) {
        reopened = true;
        xhr.open("GET", "https://page.test/next");
      }
    };
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await tick();

    expect(reopened).toBe(true);
    expect(states).toEqual([1, 2, 4, 1]);
    expect(xhr.readyState).toBe(1);
  });

  it("clears the response on a network error", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: () => Promise.reject(new TypeError("connection failed")),
    });
    const xhr = new XMLHttpRequest();
    let textInError: string | null = null;
    xhr.onerror = () => {
      textInError = xhr.responseText;
    };
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(textInError).toBe("");
    expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
  });

  it("clears the response when the body errors mid-stream", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () =>
        new Response(
          new ReadableStream({
            start(controller) {
              controller.error(new TypeError("bad chunk"));
            },
          }),
          { headers: { "content-type": "text/plain" } },
        ),
    });
    const xhr = new XMLHttpRequest();
    const events: string[] = [];
    for (const type of ["error", "load"]) xhr.addEventListener(type, () => events.push(type));
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(events).toEqual(["error"]);
    expect(networkErrorState(xhr)).toEqual(EMPTY_NETWORK_ERROR);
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
});

describe("ProgressEvent and upload progress", () => {
  it("fires loadstart, progress, load and loadend with the declared Content-Length", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () => new Response("hello", { headers: { "content-length": "5" } }),
    });
    const xhr = new XMLHttpRequest();
    const seen: any[] = [];
    for (const type of ["loadstart", "progress", "load", "loadend"]) {
      xhr.addEventListener(type, (event: any) => {
        seen.push({
          type,
          progressEvent: event instanceof KsProgressEvent,
          lengthComputable: event.lengthComputable,
          loaded: event.loaded,
          total: event.total,
        });
      });
    }
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(seen.map((entry) => entry.type)).toEqual(["loadstart", "progress", "load", "loadend"]);
    for (const entry of seen) expect(entry.progressEvent).toBe(true);
    expect(seen[0]).toMatchObject({ lengthComputable: false, loaded: 0, total: 0 });
    expect(seen[1]).toMatchObject({ lengthComputable: true, loaded: 5, total: 5 });
    expect(seen[2]).toMatchObject({ lengthComputable: true, loaded: 5, total: 5 });
    expect(seen[3]).toMatchObject({ lengthComputable: true, loaded: 5, total: 5 });
  });

  it("falls back to the body length when the response has no Content-Length", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () => new Response(new Uint8Array([1, 2, 3])),
    });
    const xhr = new XMLHttpRequest();
    let progress: any = null;
    xhr.addEventListener("progress", (event: any) => {
      progress = event;
    });
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(progress.lengthComputable).toBe(true);
    expect(progress.loaded).toBe(3);
    expect(progress.total).toBe(3);
  });

  it("fires upload progress for listeners registered before send()", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("ok") });
    const xhr = new XMLHttpRequest();
    const upload: any[] = [];
    xhr.upload.onprogress = (event: any) =>
      upload.push({
        progressEvent: event instanceof KsProgressEvent,
        lengthComputable: event.lengthComputable,
        loaded: event.loaded,
        total: event.total,
      });
    const done = whenLoadEnd(xhr);
    xhr.open("POST", "https://page.test/up");
    xhr.send("data");
    await done;

    expect(upload).toEqual([{ progressEvent: true, lengthComputable: true, loaded: 4, total: 4 }]);
  });

  it("does not fire upload events for listeners registered after send()", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("ok") });
    const xhr = new XMLHttpRequest();
    const upload: string[] = [];
    const done = whenLoadEnd(xhr);
    xhr.open("POST", "https://page.test/up");
    xhr.send("data");
    xhr.upload.onloadstart = () => upload.push("loadstart");
    xhr.upload.onprogress = () => upload.push("progress");
    xhr.upload.onload = () => upload.push("load");
    await done;

    expect(upload).toEqual([]);
  });
});

describe("responseType and sync rules", () => {
  it("ignores an unknown responseType in LOADING and DONE", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("hi") });
    const xhr = new XMLHttpRequest();
    let thrown: unknown = null;
    xhr.addEventListener("readystatechange", () => {
      if (xhr.readyState !== 3 && xhr.readyState !== 4) return;
      try {
        xhr.responseType = "nosuchtype";
      } catch (error) {
        thrown = error;
      }
    });
    const done = whenLoadEnd(xhr);
    xhr.open("GET", "https://page.test/x");
    xhr.send();
    await done;

    expect(thrown).toBeNull();
    expect(xhr.responseType).toBe("");
  });

  it("ignores document responseType in a worker realm even in LOADING and DONE", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () => new Response("hi"),
      isWindow: false,
    });
    const xhr = new XMLHttpRequest();
    let thrown: unknown = null;
    xhr.addEventListener("readystatechange", () => {
      if (xhr.readyState !== 3 && xhr.readyState !== 4) return;
      try {
        xhr.responseType = "document";
      } catch (error) {
        thrown = error;
      }
    });
    xhr.open("GET", "https://page.test/x");
    xhr.responseType = "document";
    expect(xhr.responseType).toBe("");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(thrown).toBeNull();
    expect(xhr.responseType).toBe("");
  });

  it("rejects responseType and timeout on a sync Window request while allowing withCredentials", () => {
    const { XMLHttpRequest } = interfaces({ isWindow: true });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x", false);
    expect(exceptionName(() => (xhr.responseType = "text"))).toBe("InvalidAccessError");
    expect(exceptionName(() => (xhr.timeout = 5))).toBe("InvalidAccessError");
    expect(exceptionName(() => (xhr.withCredentials = true))).toBeNull();
  });

  it("rejects a sync Window open() when timeout, withCredentials or responseType is set", () => {
    const { XMLHttpRequest } = interfaces({ isWindow: true });
    const xhr = new XMLHttpRequest();
    xhr.timeout = 5;
    expect(exceptionName(() => xhr.open("GET", "https://page.test/x", false))).toBe(
      "InvalidAccessError",
    );
  });

  it("allows responseType and timeout on a sync Worker request", () => {
    const { XMLHttpRequest } = interfaces({ isWindow: false });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x", false);
    xhr.responseType = "text";
    xhr.timeout = 5;
    expect(xhr.responseType).toBe("text");
    expect(xhr.timeout).toBe(5);
  });
});

describe("MIME overrides and response decoding", () => {
  it("decodes a bogus override with the response charset and nulls responseXML", async () => {
    for (const mime of ["bogus", "bogus;charset=Shift_JIS"]) {
      const { XMLHttpRequest } = interfaces({
        fetch: async () =>
          new Response(new Uint8Array([0xff]), {
            headers: { "content-type": "text/html;charset=windows-1252" },
          }),
        parseXml: () => ({ marker: "xml" }),
      });
      const xhr = new XMLHttpRequest();
      xhr.open("GET", "https://page.test/x");
      xhr.overrideMimeType(mime);
      const done = whenLoadEnd(xhr);
      xhr.send();
      await done;

      expect(xhr.responseText).toBe("\u00ff");
      expect(xhr.responseXML).toBeNull();
    }
  });

  it("turns a bogus override into application/octet-stream for a blob response", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () =>
        new Response(new Uint8Array([0xff]), {
          headers: { "content-type": "text/html;charset=windows-1252" },
        }),
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x");
    xhr.responseType = "blob";
    xhr.overrideMimeType("bogus;charset=Shift_JIS");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.response.type).toBe("application/octet-stream");
  });

  it("nulls responseXML for an XML response behind a bogus override", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () => new Response("<a/>", { headers: { "content-type": "application/xml" } }),
      parseXml: () => ({ marker: "xml" }),
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x");
    xhr.overrideMimeType("bogus");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.responseXML).toBeNull();
  });

  it("uses text/xml as the blob type when the response has no Content-Type", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () => new Response(new Uint8Array([1, 2, 3])),
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x");
    xhr.responseType = "blob";
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.getResponseHeader("content-type")).toBeNull();
    expect(xhr.response.type).toBe("text/xml");
  });

  it("sniffs an XML declaration only for the empty responseType", async () => {
    const { XMLHttpRequest } = interfaces({
      fetch: async () =>
        new Response(xmlBytes(0xe6), { headers: { "content-type": "application/xml" } }),
    });
    const emptyType = new XMLHttpRequest();
    emptyType.open("GET", "https://page.test/x");
    const emptyDone = whenLoadEnd(emptyType);
    emptyType.send();
    await emptyDone;
    expect(emptyType.responseText).toContain("\u00e6");

    const textType = new XMLHttpRequest();
    textType.open("GET", "https://page.test/x");
    textType.responseType = "text";
    const textDone = whenLoadEnd(textType);
    textType.send();
    await textDone;
    expect(textType.responseText).toContain("\ufffd");
    expect(textType.responseText).not.toContain("\u00e6");
  });

  it("sniffs a meta charset for an HTML document response", async () => {
    const decoded: string[] = [];
    class RecordingDOMParser {
      parseFromString(html: string): unknown {
        decoded.push(html);
        return { nodeType: 9, querySelector: () => null };
      }
    }
    await withGlobal("DOMParser", RecordingDOMParser, async () => {
      const { XMLHttpRequest } = interfaces({
        fetch: async () =>
          new Response(htmlBytes(0xe6), { headers: { "content-type": "text/html" } }),
      });
      const xhr = new XMLHttpRequest();
      xhr.open("GET", "https://page.test/x");
      xhr.responseType = "document";
      const done = whenLoadEnd(xhr);
      xhr.send();
      await done;

      expect(xhr.responseXML).not.toBeNull();
    });

    expect(decoded).toHaveLength(1);
    expect(decoded[0]).toContain("\u00e6");
    expect(decoded[0]).not.toContain("\ufffd");
  });

  it("returns null responseXML for a zero-byte XML response without calling the parser", async () => {
    const calls: unknown[][] = [];
    const { XMLHttpRequest } = interfaces({
      fetch: async () =>
        new Response(new Uint8Array(0), { headers: { "content-type": "application/xml" } }),
      parseXml: (...args: unknown[]) => {
        calls.push(args);
        return { marker: "xml" };
      },
    });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.responseXML).toBeNull();
    expect(calls).toHaveLength(0);
  });

  it("strips the URL fragment from responseURL", async () => {
    const { XMLHttpRequest } = interfaces({ fetch: async () => new Response("ok") });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/x#fragment");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    expect(xhr.responseURL).toBe("https://page.test/x");
  });
});

describe("send() body and request headers", () => {
  it("replaces unpaired surrogates with U+FFFD and keeps valid pairs", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    const cases: Array<[string, number[]]> = [
      ["\ud83d", [0xef, 0xbf, 0xbd]],
      ["a\udc94b", [0x61, 0xef, 0xbf, 0xbd, 0x62]],
      ["\ud83d\udc94", [0xf0, 0x9f, 0x92, 0x94]],
    ];
    for (const [body] of cases) {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", "https://page.test/x");
      const done = whenLoadEnd(xhr);
      xhr.send(body);
      await done;
    }

    expect(cases.map((_entry, index) => bytesOf(requestBody(requests, index)))).toEqual(
      cases.map(([, expected]) => expected),
    );
    expect(requestHeaders(requests, 0).get("content-type")).toBe("text/plain;charset=UTF-8");
  });

  it("sends URLSearchParams with its MIME type and an adjusted author charset", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    const url = "https://page.test/x";
    const params = new URLSearchParams("a=b");

    const defaulted = new XMLHttpRequest();
    defaulted.open("POST", url);
    const defaultDone = whenLoadEnd(defaulted);
    defaulted.send(params);
    await defaultDone;

    const adjusted = new XMLHttpRequest();
    adjusted.open("POST", url);
    adjusted.setRequestHeader("Content-Type", "text/plain;charset=windows-1252");
    const adjustedDone = whenLoadEnd(adjusted);
    adjusted.send(params);
    await adjustedDone;

    const kept = new XMLHttpRequest();
    kept.open("POST", url);
    kept.setRequestHeader("Content-Type", "application/xml");
    const keptDone = whenLoadEnd(kept);
    kept.send(params);
    await keptDone;

    expect(requestHeaders(requests, 0).get("content-type")).toBe(
      "application/x-www-form-urlencoded;charset=UTF-8",
    );
    expect(new TextDecoder().decode(requestBody(requests, 0))).toBe("a=b");
    expect(requestHeaders(requests, 1).get("content-type")).toBe("text/plain;charset=UTF-8");
    expect(requestHeaders(requests, 2).get("content-type")).toBe("application/xml");
  });

  it("sends neither a body nor a default Content-Type for GET and HEAD", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    for (const method of ["GET", "HEAD"]) {
      const xhr = new XMLHttpRequest();
      xhr.open(method, "https://page.test/x");
      const done = whenLoadEnd(xhr);
      xhr.send(new URLSearchParams("a=b"));
      await done;
    }

    for (const index of [0, 1]) {
      expect(requests[index].init.body).toBeUndefined();
      expect(requestHeaders(requests, index).get("content-type")).toBeNull();
    }
  });

  it("uses a Blob type only when it has one", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    const cases: Array<[Blob, string | null]> = [
      [new Blob(["data"]), null],
      [new Blob(["data"], { type: "application/xml" }), "application/xml"],
    ];
    for (const [body] of cases) {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", "https://page.test/x");
      const done = whenLoadEnd(xhr);
      xhr.send(body);
      await done;
    }

    expect(requestHeaders(requests, 0).get("content-type")).toBeNull();
    expect(requestHeaders(requests, 1).get("content-type")).toBe("application/xml");
  });

  it.each([
    ["X-HTTP-Method-Override", "TRACE", null],
    ["X-HTTP-Method", "GET, track", null],
    ["X-Method-Override", " connect", null],
    ["X-HTTP-Method-Override", "GETTRACE", "GETTRACE"],
    ["X-HTTP-Method-Override", "GET", "GET"],
    ["X-HTTP-Method-Override", '",TRACE",', '",TRACE",'],
  ])("filters the method-override header %s: %s", async (name, value, forwarded) => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    const xhr = new XMLHttpRequest();
    xhr.open("POST", "https://page.test/x");
    xhr.setRequestHeader(name, value);
    const done = whenLoadEnd(xhr);
    xhr.send(null);
    await done;

    expect(requestHeaders(requests, 0).get(name.toLowerCase())).toBe(forwarded);
  });

  it("still strips x-kitesurf-* page headers and stamps the credentials carrier", async () => {
    const requests: any[] = [];
    const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
    const xhr = new XMLHttpRequest();
    xhr.open("GET", "https://page.test/echo");
    xhr.setRequestHeader("X-Kitesurf-Allow-Cross-Origin", "1");
    xhr.setRequestHeader("X-Custom-Header", "keep");
    const done = whenLoadEnd(xhr);
    xhr.send();
    await done;

    const headers = requestHeaders(requests, 0);
    expect(headers.get("x-kitesurf-allow-cross-origin")).toBeNull();
    expect(headers.get("x-kitesurf-credentials")).toBe("same-origin");
    expect(headers.get("x-custom-header")).toBe("keep");
  });

  it("still resolves a relative URL against the document base", async () => {
    const requests: any[] = [];
    await withDocumentBase("https://page.test/dir/page", async () => {
      const { XMLHttpRequest } = interfaces({ fetch: okFetch(requests) });
      const xhr = new XMLHttpRequest();
      xhr.open("GET", "/api");
      const done = whenLoadEnd(xhr);
      xhr.send();
      await done;
      expect(xhr.responseURL).toBe("https://page.test/api");
    });

    expect(requests[0].url).toBe("https://page.test/api");
  });
});
