// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the page-side Worker API and relays worker lifecycle events.
// Every worker URL, including blob: and data:, passes the inserted-script CSP gate; blob: sources
// are read here because no other isolate can resolve them.

import type {
  WorkerEventParams,
  WorkerImportedScript,
} from "@kitesurf/jsrpc-types/dedicated-worker";
import { sendUpstreamEvent } from "./internal-state.js";
import { fetchInsertedScript } from "./resource-fetch.ts";
import {
  insertedRedirectGate,
  insertedResponseAllowed,
  insertedScriptAllowed,
  reportBlocked,
  reportOnly,
} from "./script-policy.ts";
import { holdsSharedMemory } from "./shared-memory.ts";
import { ksEventCtors, ksGlobal, shimEventCtor, state, type ShimEventCtors } from "./state.ts";
import { trustedFetch } from "./trusted-fetch.ts";
import { ks_import_scripts_literals } from "./wasm-glue.js";

// Events here are always the shim's (ksEventCtors), never workerd's.
type PageEvent = InstanceType<ShimEventCtors["Event"]>;
type ListenerFn = (this: unknown, event: PageEvent) => unknown;
type Listener = { fn: ListenerFn; once: boolean; src: unknown };

type MessageEventCtor = new (type: string, init: { data: unknown; origin: string }) => PageEvent;
type ErrorEventCtor = new (
  type: string,
  init: { message: string; filename: string; lineno: number; colno: number; cancelable: boolean },
) => PageEvent;

function isIterable(value: unknown): value is Iterable<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    Symbol.iterator in value &&
    typeof value[Symbol.iterator] === "function"
  );
}

function isListenerFn(value: unknown): value is ListenerFn {
  return typeof value === "function";
}

function hasHandleEvent(value: unknown): value is { handleEvent(event: PageEvent): unknown } {
  return (
    typeof value === "object" &&
    value !== null &&
    "handleEvent" in value &&
    typeof value.handleEvent === "function"
  );
}

const live = new Map<number, KsWorkerState>();
let nextWorkerId = 1;

interface KsWorkerState {
  id: number;
  owner: object;
  queue: unknown[];
  created: boolean;
  done: boolean;
  listeners: Map<string, Listener[]>;
  handlers: Map<string, ListenerFn | null>;
}

function domException(message: string, name: string): Error {
  try {
    return new ksGlobal.DOMException(message, name);
  } catch {
    const error = new Error(message);
    error.name = name;
    return error;
  }
}

// Capture these before page code can replace URL or its prototype accessors: a worker's creator
// origin and every redirect hop must be compared with an origin the page cannot forge.
const NativeURL = URL;
const nativeStructuredClone = structuredClone;
const nativeApply = Reflect.apply;
const nativeOriginGetter = Object.getOwnPropertyDescriptor(NativeURL.prototype, "origin")?.get;

function urlOrigin(href: string): string | null {
  try {
    const url = new NativeURL(href);
    const origin: unknown = nativeOriginGetter
      ? nativeApply(nativeOriginGetter, url, [])
      : url.origin;
    return typeof origin === "string" ? origin : null;
  } catch {
    return null;
  }
}

// The committed document origin, or "null" for an opaque sandboxed origin. A worker script URL
// from an opaque document never matches, so the constructor refuses it.
function documentOrigin(): string {
  return state.documentOrigin === "" ? "null" : state.documentOrigin;
}

function documentBase(): string {
  try {
    const base = ksGlobal.document?.baseURI;
    if (typeof base === "string" && base) return base;
  } catch {}
  return state.pageUrl;
}

function cloneForWorker(message: unknown, transferOrOptions: unknown): unknown {
  let transfer: unknown[] = [];
  if (transferOrOptions !== undefined && transferOrOptions !== null) {
    if (typeof transferOrOptions !== "object") {
      throw new TypeError("Transfer list must be an object");
    }
    if (isIterable(transferOrOptions)) {
      transfer = Array.from(transferOrOptions);
    } else if ("transfer" in transferOrOptions && transferOrOptions.transfer !== undefined) {
      const list = transferOrOptions.transfer;
      if (!isIterable(list)) throw new TypeError("Transfer list must be iterable");
      transfer = Array.from(list);
    }
  }
  const seen = new Set<unknown>();
  for (const item of transfer) {
    if ((typeof item !== "object" && typeof item !== "function") || item === null) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'Worker': Transfer list items must be objects",
      );
    }
    if (seen.has(item))
      throw domException("Duplicate transferable in transfer list", "DataCloneError");
    seen.add(item);
    if (!(item instanceof ksGlobal.ArrayBuffer)) {
      throw domException("Kitesurf can only transfer ArrayBuffers to a worker", "DataCloneError");
    }
  }
  const clone: (value: unknown, options?: { transfer: unknown[] }) => unknown =
    ksGlobal.structuredClone;
  const data = transfer.length ? clone(message, { transfer }) : clone(message);
  if (holdsSharedMemory(data)) {
    throw domException(
      "Failed to execute 'postMessage' on 'Worker': SharedArrayBuffer transfer requires self.crossOriginIsolated.",
      "DataCloneError",
    );
  }
  // Workerd RPC strips WeakMap-backed getters when crossing isolates; materialize ImageData into
  // plain data fields only when the payload actually contains an ImageData instance.
  const ImageDataCtor = ksGlobal.ImageData;
  if (typeof ImageDataCtor === "function") {
    const hasImageData = (value: unknown, seen: WeakSet<object>): boolean => {
      if (value === null || typeof value !== "object") return false;
      if (value instanceof (ImageDataCtor as any)) return true;
      if (seen.has(value)) return false;
      seen.add(value);
      if (Array.isArray(value)) {
        for (let i = 0; i < value.length; i++) {
          if (hasImageData(value[i], seen)) return true;
        }
        return false;
      }
      const proto = Object.getPrototypeOf(value);
      if (proto !== Object.prototype && proto !== null) return false;
      for (const k of Object.keys(value as Record<string, unknown>)) {
        if (hasImageData((value as Record<string, unknown>)[k], seen)) return true;
      }
      return false;
    };
    const plainifyImageData = (value: unknown, memo: WeakMap<object, unknown>): unknown => {
      if (value === null || typeof value !== "object") return value;
      if (memo.has(value)) return memo.get(value);
      if (value instanceof (ImageDataCtor as any)) {
        const img = value as {
          data: Uint8ClampedArray;
          width: number;
          height: number;
          colorSpace?: string;
          pixelFormat?: string;
        };
        const plain = {
          data: img.data,
          width: img.width,
          height: img.height,
          colorSpace: img.colorSpace ?? "srgb",
          pixelFormat: img.pixelFormat ?? "rgba-unorm8",
        };
        memo.set(value, plain);
        return plain;
      }
      if (Array.isArray(value)) {
        const out: unknown[] = new Array(value.length);
        memo.set(value, out);
        for (let i = 0; i < value.length; i++) out[i] = plainifyImageData(value[i], memo);
        return out;
      }
      const proto = Object.getPrototypeOf(value);
      if (proto !== Object.prototype && proto !== null) return value;
      const out: Record<string, unknown> = {};
      memo.set(value, out);
      for (const k of Object.keys(value as Record<string, unknown>)) {
        out[k] = plainifyImageData((value as Record<string, unknown>)[k], memo);
      }
      return out;
    };
    const prepared = hasImageData(data, new WeakSet())
      ? plainifyImageData(data, new WeakMap())
      : data;
    if (prepared !== null && (typeof prepared === "object" || typeof prepared === "function")) {
      return nativeStructuredClone(prepared);
    }
    return prepared;
  }
  if (data !== null && (typeof data === "object" || typeof data === "function")) {
    return nativeStructuredClone(data);
  }
  return data;
}

interface LoadedScript {
  source: string;
  // The URL after redirects, or the requested URL when nothing was fetched over the network.
  finalUrl: string;
  // A cross-origin response fetched no-cors.
  opaque: boolean;
}

// A null creatorOrigin loads a script for importScripts, which may come from any origin: like a
// classic script it is fetched no-cors and runs with the worker's origin.
async function loadSource(url: string, creatorOrigin: string | null): Promise<LoadedScript> {
  const meta = { url };
  const pre = await insertedScriptAllowed(meta);
  reportOnly(pre);
  if (!pre.allowed) {
    reportBlocked(pre);
    throw new Error(pre.reason ?? "blocked by policy");
  }
  if (url.startsWith("blob:")) {
    const blob = state.blobUrls.get(url);
    if (!blob) throw new Error("blob URL is not registered (revoked?)");
    return { source: await blob.text(), finalUrl: url, opaque: false };
  }
  if (url.startsWith("data:")) {
    const response = await trustedFetch(url);
    if (!response.ok) throw new Error(`data: URL failed to load`);
    return { source: await response.text(), finalUrl: url, opaque: false };
  }
  const redirects = insertedRedirectGate(meta);
  // A worker runs under its creator's origin, so every hop of its script fetch must stay
  // same-origin: a cross-origin redirect with CORS would otherwise supply source the engine
  // still treats as the creator's own. The origin is the one the constructor already checked.
  const checkWorkerRedirect = (next: string): string | null => {
    const checked = redirects.check ? redirects.check(next) : next;
    if (checked === null || creatorOrigin === null) return checked;
    return urlOrigin(checked) === creatorOrigin ? checked : null;
  };
  const fetchUrl = pre.upgradeTo ?? url;
  if (creatorOrigin !== null && urlOrigin(fetchUrl) !== creatorOrigin) {
    throw new Error("worker origin mismatch");
  }
  // A null crossOrigin is no-cors; the worker's own script keeps the CORS mode it had.
  const response = await fetchInsertedScript(
    fetchUrl,
    creatorOrigin === null ? null : "",
    checkWorkerRedirect,
  );
  if (redirects.refusal) {
    reportBlocked(redirects.refusal);
    throw new Error(redirects.refusal.reason ?? "blocked by policy");
  }
  if (response.status === 0) throw new Error("fetch failed");
  if (response.status >= 400) throw new Error(`HTTP ${response.status}`);
  // Defense in depth: a successful response must still be the creator's own, and a successful
  // fetch without a final URL fails closed.
  if (
    !response.finalUrl ||
    (creatorOrigin !== null && urlOrigin(response.finalUrl) !== creatorOrigin)
  ) {
    throw new Error("worker origin mismatch");
  }
  const post = await insertedResponseAllowed(
    meta,
    {
      contentType: response.contentType,
      contentTypeOptions: response.nosniff,
      bytes: response.bytes,
      opaque: response.opaque,
      finalUrl: response.finalUrl,
    },
    pre.upgradeTo ?? url,
  );
  if (!post.allowed) {
    reportBlocked(post);
    throw new Error(post.reason ?? "blocked by policy");
  }
  return { source: response.source, finalUrl: response.finalUrl, opaque: response.opaque };
}

// Bounds what one worker imports, counted over every nesting level: scripts that loaded, fetch
// attempts, and source size (the inserted-script caps, which keep the workerCreate event under
// the JSRPC argument limit).
const MAX_WORKER_IMPORTS = 64;
const MAX_WORKER_IMPORT_ATTEMPTS = 256;
const MAX_WORKER_IMPORT_BYTES = 8 * 1024 * 1024;
const MAX_WORKER_IMPORT_TOTAL_BYTES = 32 * 1024 * 1024;
// Boa's parse of a 1 MB script takes about 100 ms and grows wasm memory by about 20 MB for good.
const MAX_IMPORT_SCAN_CHARS = 1024 * 1024;

// The literal importScripts URLs of a script, found with Boa's parser; V8 still runs the script.
// A script without the name has none, and one over the cap is not parsed, so its imports throw
// NetworkError. A trap ends the page through the wasm glue; a panic leaves the module usable.
function importScriptsLiterals(source: string): string[] {
  if (source.length > MAX_IMPORT_SCAN_CHARS || !source.includes("importScripts")) return [];
  try {
    return ks_import_scripts_literals(source);
  } catch {
    return [];
  }
}

// Prefetches the literal importScripts URLs of a worker's source and of the scripts it imports.
// importScripts resolves every URL against the worker's base, never the importing script's. A
// script that fails to load is left out, so importScripts throws NetworkError for it.
async function loadImports(
  source: string,
  base: string,
  cancelled: () => boolean,
): Promise<WorkerImportedScript[]> {
  const imports: WorkerImportedScript[] = [];
  const seen = new Set<string>();
  let bytes = 0;
  let sources = [source];
  while (sources.length > 0 && !cancelled()) {
    const urls: string[] = [];
    for (const text of sources) {
      for (const spec of importScriptsLiterals(text)) {
        let href: string;
        try {
          href = new NativeURL(spec, base).href;
        } catch {
          continue;
        }
        if (seen.has(href) || seen.size >= MAX_WORKER_IMPORT_ATTEMPTS) continue;
        seen.add(href);
        urls.push(href);
      }
    }
    const loaded = await Promise.all(
      urls.map((url) =>
        loadSource(url, null).then(
          (script) => ({ url, script }),
          () => null,
        ),
      ),
    );
    sources = [];
    for (const entry of loaded) {
      if (!entry || cancelled() || imports.length >= MAX_WORKER_IMPORTS) continue;
      const size = entry.script.source.length;
      if (size > MAX_WORKER_IMPORT_BYTES || bytes + size > MAX_WORKER_IMPORT_TOTAL_BYTES) continue;
      bytes += size;
      imports.push({ url: entry.url, source: entry.script.source, muted: entry.script.opaque });
      sources.push(entry.script.source);
    }
  }
  return imports;
}

// The worker's script, then its imports. importScripts resolves against the worker's final URL,
// as browsers do; a blob: or data: URL cannot be a base, so a relative import there fails.
async function loadWorker(
  url: string,
  creatorOrigin: string,
  cancelled: () => boolean,
): Promise<{ source: string; importBase: string; imports: WorkerImportedScript[] }> {
  const script = await loadSource(url, creatorOrigin);
  const importBase = script.finalUrl;
  const imports = await loadImports(script.source, importBase, cancelled);
  return { source: script.source, importBase, imports };
}

let WorkerClass: unknown = null;

export function installWorker(): void {
  WorkerClass ??= buildWorkerClass();
  Object.defineProperty(globalThis, "Worker", {
    value: WorkerClass,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function buildWorkerClass(): unknown {
  const EventTargetBase = ksGlobal.EventTarget;
  const STATE = Symbol("kitesurf-worker-state");

  class Worker extends EventTargetBase {
    declare [STATE]: KsWorkerState;

    constructor(scriptURL: unknown, options?: unknown) {
      super();
      if (arguments.length === 0) {
        throw new TypeError(
          "Failed to construct 'Worker': 1 argument required, but only 0 present.",
        );
      }
      const opts: { type?: unknown; name?: unknown } =
        options && typeof options === "object" ? options : {};
      if (opts.type !== undefined && String(opts.type) === "module") {
        throw domException(
          "Failed to construct 'Worker': Kitesurf does not support module workers yet.",
          "NotSupportedError",
        );
      }
      let url: URL;
      try {
        url = new URL(String(scriptURL), documentBase());
      } catch {
        throw domException(
          `Failed to construct 'Worker': The URL '${String(scriptURL)}' is invalid.`,
          "SyntaxError",
        );
      }
      const href = url.href;
      const origin = documentOrigin();
      const protocol = url.protocol;
      const sameOrigin =
        protocol === "data:" ||
        (protocol === "blob:" && state.blobUrls.has(href)) ||
        ((protocol === "http:" || protocol === "https:") && url.origin === origin);
      if (!sameOrigin) {
        throw domException(
          `Failed to construct 'Worker': Script at '${href}' cannot be accessed from origin '${origin}'.`,
          "SecurityError",
        );
      }
      const id = nextWorkerId++;
      const ws: KsWorkerState = {
        id,
        owner: this,
        queue: [],
        created: false,
        done: false,
        listeners: new Map(),
        handlers: new Map(),
      };
      Object.defineProperty(this, STATE, { value: ws });
      live.set(id, ws);
      const name = opts.name === undefined ? "" : String(opts.name);
      const nav: {
        userAgent?: unknown;
        language?: unknown;
        languages?: unknown;
        platform?: unknown;
      } = ksGlobal.navigator ?? {};
      const navigatorInfo = {
        userAgent: String(nav.userAgent ?? ""),
        language: String(nav.language ?? "en-US"),
        languages: isIterable(nav.languages) ? Array.from(nav.languages, String) : ["en-US"],
        platform: String(nav.platform ?? ""),
      };
      void loadWorker(href, origin, () => ws.done).then(
        ({ source, importBase, imports }) => {
          if (ws.done) return;
          sendUpstreamEvent({
            event: "kitesurf.workerCreate",
            params: {
              workerId: id,
              url: href,
              name,
              source,
              importBase,
              imports,
              navigator: navigatorInfo,
            },
          });
          ws.created = true;
          for (const data of ws.queue) {
            sendUpstreamEvent({
              event: "kitesurf.workerPostMessage",
              params: { workerId: id, data },
            });
          }
          ws.queue = [];
        },
        (err) => {
          if (ws.done) return;
          try {
            console.error(
              `Failed to load worker script at '${href}': ` +
                (err instanceof Error ? err.message : String(err)),
            );
          } catch {}
          finish(ws);
          dispatch(ws, new (shimEventCtor("Event"))("error"));
        },
      );
    }

    postMessage(message?: unknown, transferOrOptions?: unknown): void {
      if (arguments.length === 0) {
        throw new TypeError(
          "Failed to execute 'postMessage' on 'Worker': 1 argument required, but only 0 present.",
        );
      }
      const ws = this[STATE];
      const data = cloneForWorker(message, transferOrOptions);
      if (ws.done) return;
      if (!ws.created) {
        ws.queue.push(data);
        return;
      }
      sendUpstreamEvent({ event: "kitesurf.workerPostMessage", params: { workerId: ws.id, data } });
    }

    terminate(): void {
      const ws = this[STATE];
      if (ws.done) return;
      const wasCreated = ws.created;
      finish(ws);
      if (wasCreated) {
        sendUpstreamEvent({ event: "kitesurf.workerTerminate", params: { workerId: ws.id } });
      }
    }

    addEventListener(type: unknown, listener: unknown, options?: unknown): void {
      let fn: ListenerFn | null = null;
      if (isListenerFn(listener)) {
        fn = listener;
      } else if (hasHandleEvent(listener)) {
        fn = function (event: PageEvent) {
          return listener.handleEvent(event);
        };
      }
      if (!fn) return;
      const once = !!(options && typeof options === "object" && "once" in options && options.once);
      const listeners = this[STATE].listeners;
      const key = String(type);
      const list = listeners.get(key) ?? [];
      if (list.some((l) => l.src === listener)) return;
      list.push({ fn, once, src: listener });
      listeners.set(key, list);
    }

    removeEventListener(type: unknown, listener: unknown): void {
      removeListener(this[STATE], String(type), listener);
    }

    dispatchEvent(event: PageEvent): boolean {
      dispatch(this[STATE], event);
      return !event.defaultPrevented;
    }
  }

  for (const type of ["message", "error", "messageerror"]) {
    Object.defineProperty(Worker.prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: Worker) {
        return this[STATE].handlers.get(type) ?? null;
      },
      set(this: Worker, fn: unknown) {
        this[STATE].handlers.set(type, isListenerFn(fn) ? fn : null);
      },
    });
  }

  function removeListener(ws: KsWorkerState, type: string, listener: unknown): void {
    const list = ws.listeners.get(type);
    if (!list) return;
    const i = list.findIndex((l) => l.src === listener);
    if (i >= 0) list.splice(i, 1);
  }

  function dispatch(ws: KsWorkerState, event: PageEvent): void {
    if (state.scriptExecutionDisabled) return;
    const worker = ws.owner;
    for (const key of ["target", "currentTarget", "srcElement"]) {
      try {
        Object.defineProperty(event, key, { value: worker, configurable: true, enumerable: true });
      } catch {}
    }
    const type = String(event.type);
    const handler = ws.handlers.get(type);
    const list = (ws.listeners.get(type) ?? []).slice();
    for (const l of list) {
      if (l.once) removeListener(ws, type, l.src);
      try {
        l.fn.call(worker, event);
      } catch (error) {
        try {
          console.error(error);
        } catch {}
      }
    }
    if (handler) {
      try {
        handler.call(worker, event);
      } catch (error) {
        try {
          console.error(error);
        } catch {}
      }
    }
  }

  function finish(ws: KsWorkerState): void {
    ws.done = true;
    ws.queue = [];
    live.delete(ws.id);
  }

  deliverWorkerEventImpl = (params: WorkerEventParams) => {
    const ws = live.get(Number(params?.workerId));
    if (!ws || ws.done) return;
    if (params.type === "message") {
      const Ctor: MessageEventCtor = ksEventCtors.MessageEvent || ksGlobal.MessageEvent;
      const event = new Ctor("message", { data: params.data, origin: "" });
      if (params.data === undefined) {
        try {
          Object.defineProperty(event, "data", {
            value: undefined,
            configurable: true,
            enumerable: true,
          });
        } catch {}
      }
      dispatch(ws, event);
    } else if (params.type === "error") {
      const Ctor: ErrorEventCtor = ksEventCtors.ErrorEvent || ksGlobal.ErrorEvent;
      const init = {
        message: params.message,
        filename: params.filename,
        lineno: params.lineno,
        colno: params.colno,
        cancelable: true,
      };
      let event: PageEvent;
      try {
        event = new Ctor("error", init);
      } catch {
        event = Object.assign(new (shimEventCtor("Event"))("error", { cancelable: true }), init);
      }
      dispatch(ws, event);
      if (!event.defaultPrevented) {
        try {
          console.error(params.message || "Uncaught error in worker");
        } catch {}
      }
    } else if (params.type === "loadError") {
      finish(ws);
      dispatch(ws, new (shimEventCtor("Event"))("error"));
    } else if (params.type === "closed") {
      finish(ws);
    }
  };

  Object.defineProperty(Worker, "name", { value: "Worker", configurable: true });
  Object.defineProperty(Worker, "length", { value: 1, configurable: true });
  Object.defineProperty(Worker.prototype.postMessage, "length", { value: 1, configurable: true });
  for (const op of ["postMessage", "terminate"]) {
    Object.defineProperty(Worker.prototype, op, { enumerable: true });
  }
  Object.defineProperty(Worker.prototype, Symbol.toStringTag, {
    value: "Worker",
    configurable: true,
  });
  return Worker;
}

let deliverWorkerEventImpl: ((params: WorkerEventParams) => void) | null = null;

export function deliverWorkerEvent(params: WorkerEventParams): void {
  deliverWorkerEventImpl?.(params);
}
