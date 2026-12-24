// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Worker-realm XMLHttpRequest: the fetch-backed request object and its event sequence. The page's
// XHR (page-script/xhr-idl.ts) is not reused: the package does not export it, and it builds its
// ProgressEvents from the page's dom-shim event registry, which a worker isolate never fills.

import { isStrippedPageRequestHeader } from "@kitesurf/page-script/http-shared";

export interface XmlHttpRequestEnv {
  /** ProgressEvent constructor for the request and its upload. */
  readonly ProgressEvent: new (
    type: string,
    init?: { lengthComputable?: boolean; loaded?: number; total?: number },
  ) => Event;
  /** Reports a listener's exception to the worker's error event. */
  readonly reportException: (error: unknown) => void;
}

type XhrHandler = (event: unknown) => void;

const XHR_TOKEN = Symbol("kitesurfXMLHttpRequest");
const XHR_EVENT_TYPES = [
  "loadstart",
  "progress",
  "abort",
  "error",
  "load",
  "timeout",
  "loadend",
] as const;
const XHR_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["UNSENT", 0],
  ["OPENED", 1],
  ["HEADERS_RECEIVED", 2],
  ["LOADING", 3],
  ["DONE", 4],
];

interface XhrState {
  readyState: number;
  method: string;
  url: string;
  requestHeaders: Map<string, string>;
  responseHeaders: Map<string, string>;
  status: number;
  statusText: string;
  responseType: string;
  response: unknown;
  responseText: string;
  responseURL: string;
  generation: number;
  handlers: Map<string, XhrHandler | null>;
  /** Event types whose handler attribute the realm's own dispatch already invoked. */
  invoked: Set<string>;
  upload: XMLHttpRequestUpload | null;
}

const states = new WeakMap<object, XhrState>();

// Set by installXmlHttpRequest, before the interface objects that reach these helpers exist.
let env: XmlHttpRequestEnv;

function stateOf(receiver: unknown): XhrState {
  const state =
    typeof receiver === "object" && receiver !== null ? states.get(receiver) : undefined;
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function asHandler(value: unknown): XhrHandler | null {
  return typeof value === "function" ? (value as XhrHandler) : null;
}

function createState(): XhrState {
  return {
    readyState: 0,
    method: "GET",
    url: "",
    requestHeaders: new Map(),
    responseHeaders: new Map(),
    status: 0,
    statusText: "",
    responseType: "",
    response: null,
    responseText: "",
    responseURL: "",
    generation: 0,
    handlers: new Map(),
    invoked: new Set(),
    upload: null,
  };
}

// workerd's EventTarget runs an on<type> handler itself during dispatch; a realm whose EventTarget
// ignores handler attributes needs the handler called here.
function fire(target: EventTarget, type: string): void {
  const state = stateOf(target);
  const handler = state.handlers.get(type) ?? null;
  const event = type === "readystatechange" ? new Event(type) : new env.ProgressEvent(type);
  state.invoked.delete(type);
  try {
    target.dispatchEvent(event);
  } catch (error) {
    env.reportException(error);
  }
  if (handler !== null && !state.invoked.has(type)) {
    try {
      handler.call(target, event);
    } catch (error) {
      env.reportException(error);
    }
  }
}

function defineHandlerAttribute(prototype: object, type: string): void {
  Object.defineProperty(prototype, "on" + type, {
    configurable: true,
    enumerable: true,
    get(this: object): XhrHandler | null {
      return stateOf(this).handlers.get(type) ?? null;
    },
    set(this: object, handler: unknown): void {
      const state = stateOf(this);
      const callback = asHandler(handler);
      if (callback === null) {
        state.handlers.set(type, null);
        return;
      }
      // The stored value wraps the script handler so fire() can tell whether the realm's own
      // dispatch already ran it; reading the attribute still yields a function.
      state.handlers.set(type, (event: unknown): void => {
        state.invoked.add(type);
        callback.call(this, event);
      });
    },
  });
}

function requestInit(method: string, headers: Headers, body: unknown): RequestInit {
  if (body === null || body === undefined || method === "GET" || method === "HEAD") {
    return { method, headers };
  }
  if (typeof body === "string") return { method, headers, body };
  if (body instanceof Blob) return { method, headers, body };
  if (body instanceof ArrayBuffer) return { method, headers, body };
  if (ArrayBuffer.isView(body)) return { method, headers, body };
  if (body instanceof FormData) return { method, headers, body };
  if (body instanceof URLSearchParams) return { method, headers, body };
  throw new DOMException("Unsupported XMLHttpRequest body.", "NotSupportedError");
}

class XMLHttpRequestEventTarget extends EventTarget {
  constructor(token: unknown) {
    super();
    if (token !== XHR_TOKEN) throw new TypeError("Illegal constructor");
    states.set(this, createState());
  }
}

class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}

class XMLHttpRequest extends XMLHttpRequestEventTarget {
  constructor() {
    super(XHR_TOKEN);
  }

  open(method: unknown, url: unknown, async: unknown = true): void {
    const state = stateOf(this);
    if (async === false) {
      throw new DOMException(
        "Synchronous XMLHttpRequest is not supported in workers.",
        "NotSupportedError",
      );
    }
    state.method = String(method).toUpperCase();
    state.url = String(url);
    state.requestHeaders.clear();
    state.responseHeaders.clear();
    state.status = 0;
    state.statusText = "";
    state.response = null;
    state.responseText = "";
    state.responseURL = "";
    state.generation += 1;
    state.readyState = 1;
    fire(this, "readystatechange");
  }

  setRequestHeader(name: unknown, value: unknown): void {
    const state = stateOf(this);
    if (state.readyState !== 1) {
      throw new DOMException("The object's state must be OPENED.", "InvalidStateError");
    }
    const header = String(name).toLowerCase();
    // Forbidden and engine-owned carriers are ignored, as a browser ignores forbidden headers.
    if (isStrippedPageRequestHeader(header)) return;
    const previous = state.requestHeaders.get(header);
    const next = String(value);
    state.requestHeaders.set(header, previous === undefined ? next : `${previous}, ${next}`);
  }

  send(body: unknown = null): void {
    const state = stateOf(this);
    if (state.readyState !== 1) {
      throw new DOMException("The object's state must be OPENED.", "InvalidStateError");
    }
    const fetchFn: unknown = Reflect.get(globalThis, "fetch");
    if (typeof fetchFn !== "function") {
      throw new DOMException("fetch is not available.", "NotSupportedError");
    }
    const headers = new Headers();
    for (const [name, value] of state.requestHeaders) headers.set(name, value);
    const init = requestInit(state.method, headers, body);
    const generation = state.generation;
    const live = (): boolean => state.generation === generation;
    const fail = (): void => {
      if (!live()) return;
      state.status = 0;
      state.readyState = 4;
      fire(this, "readystatechange");
      fire(this, "error");
      fire(this, "loadend");
    };
    fire(this, "loadstart");
    const request = Promise.resolve(Reflect.apply(fetchFn, globalThis, [state.url, init]));
    void request.then(
      (response: unknown) => {
        if (!live() || !(response instanceof Response)) return;
        state.status = response.status;
        state.statusText = response.statusText;
        state.responseURL = response.url;
        state.responseHeaders.clear();
        response.headers.forEach((value, name) => {
          state.responseHeaders.set(name.toLowerCase(), value);
        });
        state.readyState = 2;
        fire(this, "readystatechange");
        state.readyState = 3;
        fire(this, "readystatechange");
        const read =
          state.responseType === "arraybuffer"
            ? response.arrayBuffer()
            : state.responseType === "blob"
              ? response.blob()
              : response.text();
        void read.then((value: unknown) => {
          if (!live()) return;
          if (typeof value === "string") {
            state.responseText = value;
            state.response = value;
          } else {
            state.response = value;
          }
          state.readyState = 4;
          fire(this, "readystatechange");
          fire(this, "load");
          fire(this, "loadend");
        }, fail);
      },
      () => fail(),
    );
  }

  abort(): void {
    const state = stateOf(this);
    if (state.readyState === 0 || state.readyState === 4) {
      state.readyState = 0;
      return;
    }
    state.generation += 1;
    state.status = 0;
    state.statusText = "";
    state.response = null;
    state.responseText = "";
    state.readyState = 4;
    fire(this, "readystatechange");
    fire(this, "abort");
    fire(this, "loadend");
  }

  getResponseHeader(name: unknown): string | null {
    return stateOf(this).responseHeaders.get(String(name).toLowerCase()) ?? null;
  }

  getAllResponseHeaders(): string {
    let output = "";
    for (const [name, value] of stateOf(this).responseHeaders) {
      output += `${name}: ${value}\r\n`;
    }
    return output;
  }

  get readyState(): number {
    return stateOf(this).readyState;
  }
  get status(): number {
    return stateOf(this).status;
  }
  get statusText(): string {
    return stateOf(this).statusText;
  }
  get response(): unknown {
    return stateOf(this).response;
  }
  get responseText(): string {
    return stateOf(this).responseText;
  }
  get responseURL(): string {
    return stateOf(this).responseURL;
  }
  get responseXML(): null {
    return null;
  }
  get responseType(): string {
    return stateOf(this).responseType;
  }
  set responseType(value: unknown) {
    stateOf(this).responseType = String(value);
  }
  get timeout(): number {
    stateOf(this);
    return 0;
  }
  set timeout(value: unknown) {
    void value;
    stateOf(this);
  }
  get withCredentials(): boolean {
    stateOf(this);
    return false;
  }
  set withCredentials(value: unknown) {
    void value;
    stateOf(this);
  }
  get upload(): XMLHttpRequestUpload {
    const state = stateOf(this);
    if (state.upload === null) state.upload = new XMLHttpRequestUpload(XHR_TOKEN);
    return state.upload;
  }
}

function defineInterface(name: string, value: unknown): void {
  Object.defineProperty(globalThis, name, {
    value,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function defineConstants(
  target: object,
  constants: ReadonlyArray<readonly [string, number]>,
): void {
  for (const [name, value] of constants) {
    Object.defineProperty(target, name, {
      value,
      writable: false,
      enumerable: true,
      configurable: true,
    });
  }
}

/** Installs the XMLHttpRequest interface hierarchy on the worker global. */
export function installXmlHttpRequest(next: XmlHttpRequestEnv): void {
  env = next;
  for (const type of XHR_EVENT_TYPES) {
    defineHandlerAttribute(XMLHttpRequestEventTarget.prototype, type);
  }
  defineHandlerAttribute(XMLHttpRequest.prototype, "readystatechange");
  for (const [name, value] of [
    ["XMLHttpRequestEventTarget", XMLHttpRequestEventTarget],
    ["XMLHttpRequestUpload", XMLHttpRequestUpload],
    ["XMLHttpRequest", XMLHttpRequest],
  ] as const) {
    defineInterface(name, value);
  }
  defineConstants(XMLHttpRequest, XHR_CONSTANTS);
  defineConstants(XMLHttpRequest.prototype, XHR_CONSTANTS);
}
