// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// RetainedPageScriptSession and RenderPort coordinating Wasm, host events, subresources, and CDP.

import { RpcTarget } from "cloudflare:workers";
import {
  FORM_SUBMIT_BINDING,
  RELOAD_HOOK_BINDING,
  STREAM_PARSE_THRESHOLD,
  textDecoder,
  textEncoder,
} from "./constants.ts";
import { scanSubresources, stripXhtmlStyleCdata } from "./html-css-scan.ts";
import { dupStub, isCrossOriginUrl } from "./http.ts";
import {
  absorbHostEvents,
  closePageSockets,
  flushHostEvents,
  scheduleHostFlush,
  trackBackgroundPreload,
  trackBackgroundScriptLoad,
} from "./host-events.ts";
import { PAGE_SHIM_SCRIPT } from "./page-shim.ts";
import {
  accessibilityTree,
  callFunctionOn,
  compileScript,
  dispatchKeyEvent,
  dispatchMouseEvent,
  dispatchWindowResize,
  evaluate,
  getOuterHTMLStream,
  getProperties,
  getRectFor,
  insertText,
  layoutMetrics,
  queryDom,
  readLocationHref,
  recordScene,
  releaseObject,
  runScript,
  setMediaType,
  setViewport,
  updateScrollFromLayout,
} from "./query-dom.ts";
import {
  ensureUaFonts,
  fetchFontBytes,
  fetchFrameDocument,
  fetchOutboundResource,
  iframeInstallsSettled,
  installAttachedFrame,
  installIframeContent,
  loadPendingImages,
  preloadSubresource,
  prepareModuleScripts,
  raceClosed,
  readResponseBytes,
  readResponseText,
  releaseDeferredLoadInner,
} from "./subresources.ts";
import type {
  DrainFields,
  FlushHostOptions,
  FlushHostResult,
  FollowRedirectsResult,
  HeaderPair,
  JsonRecord,
  KeyReply,
  OutboundStub,
  SessionBoot,
  SessionHost,
  SessionInit,
  SubresourceSpec,
  UpstreamStub,
  WasmRuntime,
} from "./types.ts";
import { createWasm } from "./wasm-host.ts";
import {
  intersectSandboxFlags,
  parseSandboxAttributeFull,
  sandboxBits,
  sandboxFromOption,
  SANDBOX_ALL,
  type RuntimeSandbox,
} from "./sandbox.ts";

interface LockTask {
  fn: () => Promise<unknown> | unknown;
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
}

class RenderPort extends RpcTarget {
  private readonly host: RetainedPageScriptSession;

  constructor(host: RetainedPageScriptSession) {
    super();
    this.host = host;
  }

  recordScene(args?: JsonRecord): Promise<unknown> {
    return this.host.call("queryDom", { method: "recordScene", args: args || {} });
  }

  getPaintResources(args?: JsonRecord): Promise<unknown> {
    return this.host.call("queryDom", { method: "getPaintResources", args: args || {} });
  }

  getFontUrlData(args?: JsonRecord): Promise<unknown> {
    return this.host.call("queryDom", { method: "getFontUrlData", args: args || {} });
  }

  refetchImage(args?: JsonRecord): Promise<unknown> {
    return this.host.call("queryDom", { method: "refetchImage", args: args || {} });
  }

  recordPdfScenes(args?: JsonRecord): Promise<unknown> {
    return this.host.call("queryDom", { method: "recordPdfScenes", args: args || {} });
  }
}

export class RetainedPageScriptSession extends RpcTarget implements SessionHost {
  upstream: UpstreamStub | null;
  outbound: OutboundStub | null;
  stamp: string;
  initScripts: string[];
  userAgent: string;
  referrer: string;
  pendingConsole: JsonRecord[] = [];
  pendingCookieWrites: unknown[] = [];
  pendingExceptions: JsonRecord[] = [];
  pendingMutations: JsonRecord[] = [];
  pendingUpstream: Array<{ event: string; params: unknown }> = [];
  cryptoKeys = new Map<number, CryptoKey>();
  cryptoKeySeq = 0;
  wsSockets = new Map<number, WebSocket>();
  wsCloseRequests = new Map<number, { code?: number; reason?: string }>();
  pageEpoch = 0;
  hostFlushScheduled = false;
  pendingDocumentReopened = false;
  loadGatePending = false;
  loadGateSerial = 0;
  reopenedNeedsLoad = false;
  reopenedProcessing = false;
  reopenedDepth = 0;
  reopenedScripts = new Set<unknown>();
  scriptLoadUrls = new Set<string>();
  pendingPreloads: Promise<unknown>[] = [];
  backgroundScriptLoadIds = new Map<unknown, unknown>();
  initialNavigateFlush = false;
  imageStates = new Map<number, string>();
  awaitSeq = 0;
  settleWaiters = 0;
  timerClockAt = Date.now();
  smoothFrameMs = 33;
  lastFiredHostMs = 0;
  ticksSinceClockMove = 0;
  cdpDomActive = false;
  bufferedSameDocNavs: JsonRecord[] = [];
  bufferingNavs = false;
  private priorityQueue: LockTask[] = [];
  private normalQueue: LockTask[] = [];
  private lockBusy = false;
  wasm: WasmRuntime = createWasm();
  inited = false;
  pageLoaded = false;
  viewportWidth = 1280;
  viewportHeight = 720;
  url = "about:blank";
  title = "";
  seq = 0;
  scrollX = 0;
  scrollY = 0;
  scriptExecutionDisabled = false;
  sandbox: RuntimeSandbox = SANDBOX_ALL;
  layoutMode = "full";
  preloaded = new Set<string>();
  preloadTasks = new Map<string, Promise<unknown>>();
  activeAsyncDeliveries = 0;
  uaFontsLoaded = false;
  detachedFrames = new Set<string>();
  scripts = new Map<string, { source: string; sourceURL: string }>();
  scriptSeq = 0;
  cookies = "";
  reloadSerial = 0;
  closed = false;
  private closedResolve: (() => void) | null = null;
  closedPromise: Promise<void>;

  constructor(init?: SessionInit, stamp?: string, boot?: SessionBoot) {
    super();
    const open = init || {};
    const b = boot || {};
    this.upstream = dupStub(open.upstream ?? null);
    this.outbound = dupStub(open.outbound ?? null);
    this.stamp = stamp || "";
    this.initScripts = Array.isArray(b.initScripts) ? b.initScripts.slice() : [];
    this.userAgent = typeof b.userAgent === "string" ? b.userAgent : "";
    this.referrer = typeof b.referrer === "string" ? b.referrer : "";
    this.closedPromise = new Promise<void>((resolve) => {
      this.closedResolve = resolve;
    });
  }

  withLock<T>(fn: () => Promise<T> | T, priority = false): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      const task: LockTask = {
        fn,
        resolve: resolve as (value: unknown) => void,
        reject,
      };
      if (priority) this.priorityQueue.push(task);
      else this.normalQueue.push(task);
      if (!this.lockBusy) {
        this.lockBusy = true;
        void this.drainLock();
      }
    });
  }

  private async drainLock(): Promise<void> {
    for (;;) {
      // Yield a microtask so settled callers can enqueue before the next task is chosen.
      await Promise.resolve();
      const task = this.priorityQueue.shift() || this.normalQueue.shift();
      if (!task) {
        this.lockBusy = false;
        return;
      }
      try {
        const value = await task.fn();
        task.resolve(value);
      } catch (err) {
        task.reject(err);
      }
    }
  }

  call(method: string, params?: JsonRecord): Promise<unknown> {
    if (this.closed) return Promise.reject(new Error("drop-v8: session closed"));
    // Input events jump ahead of queued pumpTasks/recordScene so movement stays responsive.
    const priority =
      method === "dispatchKeyEvent" ||
      method === "dispatchMouseEvent" ||
      method === "dispatchTouchEvent" ||
      method === "setPointerLock";
    return this.withLock(() => this.dispatch(method, params || {}), priority).then((result) => {
      const deferred =
        result && typeof result === "object"
          ? (result as { __ksDeferred?: unknown }).__ksDeferred
          : null;
      if (typeof deferred === "function") {
        return (deferred as () => Promise<unknown>)();
      }
      return result;
    });
  }

  private dispatch(method: string, params: JsonRecord): unknown {
    switch (method) {
      case "navigate":
        return this.navigate(
          params.html as string | { utf8?: Uint8Array },
          params.url as string | undefined,
          params.opts as JsonRecord | undefined,
        );
      case "awaitLoad":
        return this.awaitLoad();
      case "unload":
        return this.unload();
      case "drainConsole":
        return this.drainConsole();
      case "syncCookies":
        return this.syncCookies(params.cookies);
      case "webStorage":
        return this.webStorage(params);
      case "installBindings":
        return this.installBindings(params.names);
      case "installIframeContent":
        return this.installIframeContent(params);
      case "iframeInstallsSettled":
        return this.iframeInstallsSettled();
      case "setFrameBitmap":
        return { ok: false, rc: -1, error: "drop-v8: unsupported" };
      case "clearFrameBitmap":
        return { ok: true };
      case "deliverMessage":
        return { ok: false, error: "drop-v8: unsupported" };
      case "deliverWorkerEvent":
        return this.deliverWorkerEvent(params);
      case "evaluate":
        return evaluate(this, String(params.expression ?? ""), params.opts as JsonRecord | undefined);
      case "callFunctionOn":
        return callFunctionOn(
          this,
          String(params.functionDeclaration ?? ""),
          params.argSpecs as JsonRecord[] | undefined,
          params.opts as JsonRecord | undefined,
        );
      case "releaseObject":
        return releaseObject(this, String(params.objectId ?? ""));
      case "getProperties":
        return getProperties(this, String(params.objectId ?? ""), params.opts as JsonRecord | undefined);
      case "compileScript":
        return compileScript(
          this,
          String(params.expression ?? ""),
          params.sourceURL as string | undefined,
          params.persistScript as boolean | undefined,
        );
      case "runScript":
        return runScript(this, String(params.scriptId ?? ""), params.opts as JsonRecord | undefined);
      case "queryDom":
        return queryDom(this, String(params.method ?? ""), params.args as JsonRecord | undefined);
      case "dispatchMouseEvent":
        return dispatchMouseEvent(this, String(params.type ?? ""), params.init as JsonRecord | undefined);
      case "dispatchKeyEvent":
        return dispatchKeyEvent(this, String(params.type ?? ""), params.init as JsonRecord | undefined);
      case "insertText":
        return insertText(this, String(params.text ?? ""));
      default:
        throw new Error("drop-v8: unsupported PageScript method " + method);
    }
  }

  toWireObjectId(raw: string): string {
    if (typeof raw === "string" && raw.startsWith("obj:")) {
      return this.stamp ? `ps:${this.stamp}:${raw.slice(4)}` : raw;
    }
    return raw;
  }

  fromWireObjectId(id: string): string {
    const prefix = this.stamp ? `ps:${this.stamp}:` : "";
    if (prefix && typeof id === "string" && id.startsWith(prefix)) {
      return `obj:${id.slice(prefix.length)}`;
    }
    return id;
  }

  hydrateCdpMutation(mutation: JsonRecord): JsonRecord | null {
    if (!mutation || typeof mutation !== "object") return null;
    if (mutation.kind !== "childNodeInserted" && mutation.kind !== "childNodeRemoved") {
      return mutation;
    }
    let parentChildNodeCount = 0;
    try {
      const parent = this.cdpResult("DOM.describeNode", {
        nodeId: mutation.parentNodeId,
        depth: 0,
      });
      const nodeObj = parent?.node as JsonRecord | undefined;
      parentChildNodeCount = Number(nodeObj?.childNodeCount) || 0;
    } catch {}
    if (mutation.kind === "childNodeInserted") {
      let node: unknown = null;
      try {
        const described = this.cdpResult("DOM.describeNode", {
          nodeId: mutation.nodeId,
          depth: 0,
        });
        node = described?.node ?? null;
      } catch {}
      if (!node) return null;
      return {
        kind: "childNodeInserted",
        parentNodeId: mutation.parentNodeId,
        previousNodeId: mutation.previousNodeId ?? 0,
        node,
        parentChildNodeCount,
      };
    }
    return {
      kind: "childNodeRemoved",
      parentNodeId: mutation.parentNodeId,
      nodeId: mutation.nodeId,
      parentChildNodeCount,
    };
  }

  drainReply(): DrainFields {
    const documentReopened = this.pendingDocumentReopened;
    this.pendingDocumentReopened = false;
    const cookieWrites = this.pendingCookieWrites.splice(0);
    return {
      console: this.pendingConsole.splice(0),
      cookieWrites: this.sandbox.sameOrigin ? cookieWrites : [],
      cdpMutations: this.pendingMutations.splice(0),
      documentReopened,
    };
  }

  ksCall(method: string, params?: JsonRecord): JsonRecord | null {
    let p = params || {};
    if (method === "__ks.installIframeContent") p = this.sandboxInstall(p);
    if (!this.sandbox.sameOrigin && method === "__ks.webStorage") {
      return p.op === "entries" ? { seq: 0, entries: [] } : { seq: 0 };
    }
    const resp = this.wasm.cdp(method, p);
    if (!resp || resp.error) return null;
    if (Object.prototype.hasOwnProperty.call(resp, "result")) {
      return resp.result ?? null;
    }
    return { ...resp };
  }

  cdpResult(method: string, params?: JsonRecord): JsonRecord {
    const resp = this.wasm.cdp(method, params || {});
    if (resp?.error) throw new Error(resp.error.message || method);
    return resp?.result || {};
  }

  initWasm(vw: number, vh: number): void {
    this.wasm.init(vw, vh);
    this.inited = true;
    this.ksCall("__ks.enableAsyncFetch", { enabled: true });
    this.installReloadHook();
    this.installDateClock();
    this.installPerformanceClock();
  }

  seedRuntime(dateBaseMs?: number): void {
    let words: ArrayLike<number>;
    if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
      words = crypto.getRandomValues(new Uint32Array(2));
    } else {
      words = [
        Math.floor(Math.random() * 0xffffffff) >>> 0,
        Math.floor(Math.random() * 0xffffffff) >>> 0,
      ];
    }
    this.ksCall("__ks.seedRuntime", {
      seedHi: words[0],
      seedLo: words[1],
      dateBaseMs,
    });
  }

  installDateClock(): void {
    const base = Math.floor(Date.now());
    const expression =
      `(function(){var perf=globalThis.performance;` +
      `var nativeNow=perf&&typeof perf.now==="function"?perf.now.bind(perf):` +
      `function(){return 0;};` +
      `globalThis.__ksDateBase=${base};` +
      `var now=function(){return Math.floor((globalThis.__ksDateBase||0)+nativeNow());};` +
      `var DateCtor=globalThis.Date;` +
      `try{Object.defineProperty(DateCtor,"now",{value:now,writable:true,configurable:true});}` +
      `catch(e){try{DateCtor.now=now;}catch(e2){}}` +
      `})()`;
    this.wasm.cdp("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: false });
    this.seedRuntime(base);
  }

  resetDateClock(): void {
    const base = Math.floor(Date.now());
    this.wasm.cdp("Runtime.evaluate", {
      expression: `globalThis.__ksDateBase=${base};`,
      returnByValue: true,
      awaitPromise: false,
    });
    this.ksCall("__ks.seedRuntime", { dateBaseMs: base });
  }

  installReloadHook(): void {
    this.ksCall("__ks.installBindings", {
      names: [RELOAD_HOOK_BINDING, FORM_SUBMIT_BINDING],
    });
    this.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(){try{var loc=globalThis.location;` +
        `if(!loc||typeof loc.reload!=="function")return;` +
        `var hook=globalThis[${JSON.stringify(RELOAD_HOOK_BINDING)}];` +
        `if(typeof hook!=="function")return;var orig=loc.reload;` +
        `loc.reload=function(){try{hook();}catch(e){}` +
        `try{return orig.apply(loc,arguments);}catch(e){}};` +
        `}catch(e){}})()`,
      returnByValue: true,
      awaitPromise: false,
    });
  }

  private calibratePerfBurn(): number {
    const probe = (iters: number): string =>
      `(function(){var x=0;for(var i=0;i<${iters};i++){x=(x*31+i)|0;}return x;})()`;
    let iters = 50000;
    let ms = 0;
    for (let round = 0; round < 4; round++) {
      const t0 = Date.now();
      this.wasm.cdp("Runtime.evaluate", {
        expression: probe(iters),
        returnByValue: true,
        awaitPromise: false,
      });
      ms = Date.now() - t0;
      if (ms >= 4) break;
      iters *= 4;
    }
    const perMs = iters / Math.max(ms, 1);
    return Math.max(500, Math.round(perMs * 2));
  }

  installPerformanceClock(): void {
    const burn = this.calibratePerfBurn();
    const expression =
      `(function(){var perf=globalThis.performance;` +
      `if(!perf||typeof perf.now!=="function")return;` +
      `var nativeNow=perf.now.bind(perf);var lastBase=nativeNow();` +
      `var ticks=0;var streak=0;var burn=${burn};` +
      `var now=function(){var cur=nativeNow();` +
      `if(cur!==lastBase){lastBase=cur;ticks=0;streak=0;}` +
      `streak+=1;if(streak>32){var x=streak|0;` +
      `for(var i=0;i<burn;i++){x=(x*31+i)|0;}ticks+=1;}` +
      `return cur+ticks;};` +
      `now.__ksReset=function(){ticks=0;streak=0;lastBase=nativeNow();};` +
      `try{Object.defineProperty(perf,"now",{value:now,writable:true,configurable:true});}` +
      `catch(e){perf.now=now;}})()`;
    this.wasm.cdp("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: false,
    });
  }

  resetPerformanceClock(): void {
    this.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(){var p=globalThis.performance;` +
        `if(p&&typeof p.now==="function"&&typeof p.now.__ksReset==="function"){` +
        `p.now.__ksReset();}})()`,
      returnByValue: true,
      awaitPromise: false,
    });
  }

  emitUpstream(event: string, params: unknown): void {
    if (!this.sandbox.sameOrigin) {
      if (event === "kitesurf.localStorage" || event === "kitesurf.sessionStorage") return;
      if (params && typeof params === "object" && "cookieWrites" in params) {
        const copy: JsonRecord = { ...(params as JsonRecord) };
        delete copy.cookieWrites;
        this.pendingUpstream.push({ event, params: copy });
        return;
      }
    }
    if (event === "kitesurf.formSubmitNavigate" && !this.sandbox.forms) return;
    if (event === "kitesurf.traverseHistory" && !this.sandbox.topNavigation) return;
    this.pendingUpstream.push({ event, params });
  }

  markPaintDirty(): void {
    this.seq += 1;
    if (this.upstream) {
      try {
        void this.upstream({ event: "kitesurf.paintDirty", params: {} });
      } catch {}
    }
  }

  async sendUpstreamQueue(): Promise<void> {
    if (this.pendingUpstream.length === 0) return;
    const items = this.pendingUpstream.splice(0);
    if (!this.upstream) return;
    for (const msg of items) {
      try {
        await this.upstream(msg);
      } catch {}
    }
  }

  scheduleHostFlush(): void {
    scheduleHostFlush(this);
  }

  absorbHostEvents(events: JsonRecord | null | undefined): boolean {
    return absorbHostEvents(this, events);
  }

  flushHostEvents(opts?: FlushHostOptions): Promise<FlushHostResult> {
    return flushHostEvents(this, opts);
  }

  closePageSockets(): void {
    closePageSockets(this);
  }

  raceClosed<T>(promise: Promise<T>, fallback?: T): Promise<T | null> {
    return raceClosed(this, promise, fallback);
  }

  readResponseBytes(response: Response): Promise<Uint8Array | null> {
    return readResponseBytes(this, response);
  }

  readResponseText(response: Response): Promise<string | null> {
    return readResponseText(this, response);
  }

  fetchOutboundResource(
    url: string,
    headers?: HeaderPair[],
    redirectMode?: string,
  ): Promise<FollowRedirectsResult | null> {
    return fetchOutboundResource(this, url, headers, redirectMode);
  }

  preloadSubresource(sub: SubresourceSpec): Promise<unknown> {
    return preloadSubresource(this, sub);
  }

  fetchFontBytes(url: string): Promise<{ bytes: Uint8Array; contentType: string } | null> {
    return fetchFontBytes(this, url);
  }

  prepareModuleScripts(html: string, docUrl: string): Promise<string> {
    return prepareModuleScripts(this, html, docUrl);
  }

  loadPendingImages(opts?: { skipLazy?: boolean }): Promise<boolean> {
    return loadPendingImages(this, opts);
  }

  ensureUaFonts(): Promise<void> {
    return ensureUaFonts(this);
  }

  installIframeContent(params: JsonRecord): Promise<JsonRecord> {
    return installIframeContent(this, params);
  }

  iframeInstallsSettled(): Promise<JsonRecord> {
    return iframeInstallsSettled(this);
  }

  releaseDeferredLoadInner(): Promise<boolean> {
    return releaseDeferredLoadInner(this);
  }

  fetchFrameDocument(
    url: string,
  ): Promise<{ html: string; finalUrl: string; status: number } | null> {
    return fetchFrameDocument(this, url);
  }

  installAttachedFrame(frame: JsonRecord): Promise<void> {
    return installAttachedFrame(this, frame);
  }

  trackBackgroundPreload(promise: Promise<unknown>): void {
    trackBackgroundPreload(this, promise);
  }

  trackBackgroundScriptLoad(item: JsonRecord): boolean {
    return trackBackgroundScriptLoad(this, item);
  }

  isCrossOriginRequestUrl(url: string): boolean {
    return isCrossOriginUrl(url, this.url);
  }

  beginSettleWait(): void {
    this.settleWaiters += 1;
  }

  endSettleWait(): void {
    if (this.settleWaiters > 0) this.settleWaiters -= 1;
  }

  frameAlive(frameId: string | undefined): boolean {
    if (!frameId) return true;
    return !this.detachedFrames.has(frameId);
  }

  destroyedReply(message: string): JsonRecord {
    return {
      ...this.drainReply(),
      exceptionDetails: { text: message },
      result: { type: "undefined" },
    };
  }

  rootNodeId(): number {
    const doc = this.cdpResult("DOM.getDocument", { depth: 0 });
    const root = doc?.root as JsonRecord | undefined;
    return Number(root?.nodeId) || 0;
  }

  outerHtmlFor(nodeId: number): string {
    const out = this.cdpResult("DOM.getOuterHTML", { nodeId });
    return typeof out?.outerHTML === "string" ? out.outerHTML : "";
  }

  targetParams(args: JsonRecord | undefined): JsonRecord {
    const a = args || {};
    if (typeof a.objectId === "string" && a.objectId) {
      return { objectId: this.fromWireObjectId(a.objectId) };
    }
    return { nodeId: Number(a.nodeId) || 0 };
  }

  updateScrollFromLayout(): void {
    updateScrollFromLayout(this);
  }

  layoutMetrics(): JsonRecord {
    return layoutMetrics(this);
  }

  recordScene(args?: JsonRecord): JsonRecord {
    return recordScene(this, args);
  }

  dispatchWindowResize(): void {
    dispatchWindowResize(this);
  }

  setViewport(args?: JsonRecord): JsonRecord {
    return setViewport(this, args);
  }

  setMediaType(args?: JsonRecord): JsonRecord {
    return setMediaType(this, args);
  }

  getRectFor(args?: JsonRecord): JsonRecord {
    return getRectFor(this, args);
  }

  getOuterHTMLStream(args?: JsonRecord): JsonRecord {
    return getOuterHTMLStream(this, args);
  }

  readLocationHref(): string {
    return readLocationHref(this);
  }

  accessibilityTree(args?: JsonRecord): JsonRecord {
    return accessibilityTree(this, args);
  }

  dispatchLoadEventForNode(nodeId: number, eventType = "load"): void {
    if (typeof nodeId !== "number" || nodeId <= 0) return;
    try {
      const resolved = this.wasm.cdp("DOM.resolveNode", { nodeId });
      const obj = resolved?.result?.object as JsonRecord | undefined;
      const objectId = obj?.objectId;
      if (typeof objectId !== "string" || !objectId) return;
      const type = eventType === "error" ? "error" : "load";
      this.wasm.cdp("Runtime.callFunctionOn", {
        functionDeclaration: `function () { this.dispatchEvent(new Event('${type}')); }`,
        objectId,
        returnByValue: true,
        awaitPromise: false,
      });
    } catch {}
  }

  flushDeferredDynamicScripts(): void {
    try {
      this.wasm.cdp("Runtime.evaluate", {
        expression:
          `(function(){var a=globalThis.__ksSetScriptDeferral;` +
          `if(typeof a==='function')a(false);` +
          `var f=globalThis.__ksFlushDeferredScripts;` +
          `if(typeof f==='function')return f();return 0;})()`,
        returnByValue: true,
        awaitPromise: false,
      });
    } catch {}
  }

  private sandboxInstall(params: JsonRecord): JsonRecord {
    const raw = typeof params.sandbox === "string" ? params.sandbox : null;
    const child = intersectSandboxFlags(this.sandbox, parseSandboxAttributeFull(raw));
    return child.sameOrigin || params.crossOrigin === true
      ? params
      : { ...params, crossOrigin: true };
  }

  private configureNavigateOptions(o: JsonRecord): void {
    this.sandbox = sandboxFromOption(o.sandbox);
    const flags = this.sandbox;
    const rawGate = o.documentGate;
    if (rawGate && typeof rawGate === "object") {
      const gate = rawGate as JsonRecord;
      this.wasm.setDocumentGate({
        ...gate,
        sandboxScripts: gate.sandboxScripts === true && flags.scripts,
      });
    } else {
      this.wasm.setDocumentGate(rawGate);
    }
    this.scriptExecutionDisabled =
      o.scriptExecutionDisabled === true || this.scriptExecutionDisabled;
    this.cookies = flags.sameOrigin
      ? typeof o.cookies === "string"
        ? o.cookies
        : this.cookies
      : "";
    this.ksCall("__ks.syncCookies", { cookies: this.cookies });
    const initScripts = this.initScripts.slice();
    if (o.expectIframeInstalls === true) {
      initScripts.push("globalThis.__ksDeferLoadGate = true;");
    }
    initScripts.push(PAGE_SHIM_SCRIPT);
    const initParams: JsonRecord = { scripts: initScripts };
    if (this.userAgent) initParams.userAgent = this.userAgent;
    if (this.referrer) initParams.referrer = this.referrer;
    if (o.history && typeof o.history === "object") initParams.history = o.history;
    this.ksCall("__ks.setInitScripts", initParams);
    if (Array.isArray(o.localStorage) && flags.sameOrigin) {
      this.ksCall("__ks.webStorage", { op: "seed", area: "local", entries: o.localStorage });
    }
    if (Array.isArray(o.sessionStorage) && flags.sameOrigin) {
      this.ksCall("__ks.webStorage", { op: "seed", area: "session", entries: o.sessionStorage });
    }
    if (Array.isArray(o.bindingNames) && o.bindingNames.length > 0) {
      const names = o.bindingNames.filter((name): name is string => typeof name === "string" && !!name);
      if (names.length > 0) this.ksCall("__ks.installBindings", { names });
    }
    if (typeof o.darkColorScheme === "boolean") {
      try {
        this.cdpResult("Emulation.setEmulatedMedia", {
          media: "screen",
          features: [
            { name: "prefers-color-scheme", value: o.darkColorScheme ? "dark" : "light" },
          ],
        });
      } catch {}
    }
  }

  private async preloadDocumentSubresources(effectiveHtml: string, docUrl: string): Promise<void> {
    const subs = scanSubresources(effectiveHtml, docUrl);
    const criticalScripts: Promise<unknown>[] = [];
    const criticalStyles: Promise<unknown>[] = [];
    const deferred: Promise<unknown>[] = [];
    for (const sub of subs) {
      const task = this.preloadSubresource(sub);
      if (sub.kind === "Script") criticalScripts.push(task);
      else if (sub.kind === "Stylesheet") criticalStyles.push(task);
      else deferred.push(task);
    }
    await Promise.all(criticalScripts);
    if (criticalStyles.length > 0) {
      await Promise.race([
        Promise.allSettled(criticalStyles),
        new Promise((resolve) => setTimeout(resolve, 2500)),
      ]);
    }
    if (deferred.length > 0) {
      await Promise.race([
        Promise.allSettled(deferred),
        new Promise((resolve) => setTimeout(resolve, 500)),
      ]);
    }
    this.pendingPreloads = criticalStyles.concat(deferred);
  }

  async navigate(
    html: string | { utf8?: Uint8Array },
    url?: string,
    opts?: JsonRecord,
  ): Promise<JsonRecord> {
    const o = opts || {};
    let htmlText =
      typeof html === "string" ? html : textDecoder.decode(html?.utf8 ?? new Uint8Array(0));
    htmlText = stripXhtmlStyleCdata(htmlText);
    const docUrl = typeof url === "string" && url ? url : "about:blank";
    const vw = typeof o.viewportWidth === "number" ? o.viewportWidth : this.viewportWidth;
    const vh = typeof o.viewportHeight === "number" ? o.viewportHeight : this.viewportHeight;
    if (this.inited) {
      await this.flushHostEvents({ pumpAsync: false });
    }
    this.closePageSockets();
    this.pageEpoch += 1;
    this.cryptoKeys.clear();
    this.wasm.resetWasmHostBridge();
    if (!this.inited) {
      this.initWasm(vw, vh);
    } else if (vw !== this.viewportWidth || vh !== this.viewportHeight) {
      this.wasm.cdp("Emulation.setDeviceMetricsOverride", {
        width: vw,
        height: vh,
        deviceScaleFactor: 1,
        mobile: o.viewportMobile === true,
      });
    }
    await this.ensureUaFonts();
    this.viewportWidth = vw;
    this.viewportHeight = vh;
    this.configureNavigateOptions(o);
    this.preloaded.clear();
    this.preloadTasks.clear();
    this.pendingPreloads = [];
    this.backgroundScriptLoadIds.clear();
    this.imageStates.clear();
    this.reopenedScripts.clear();
    this.scriptLoadUrls.clear();
    this.reopenedNeedsLoad = false;
    this.pageLoaded = false;
    this.loadGatePending = o.expectIframeInstalls === true;
    const gateSerial = (this.loadGateSerial = (this.loadGateSerial || 0) + 1);
    this.url = docUrl;
    const docContentType =
      typeof o.charset === "string" && o.charset.trim()
        ? `text/html; charset=${o.charset.trim()}`
        : "text/html";
    if (/^https?:/i.test(docUrl) && htmlText.length <= STREAM_PARSE_THRESHOLD) {
      this.wasm.preload(docUrl, 200, docContentType, textEncoder.encode(htmlText));
    }
    const effectiveHtml = await this.prepareModuleScripts(htmlText, docUrl);
    await this.preloadDocumentSubresources(effectiveHtml, docUrl);
    this.bufferingNavs = true;
    this.bufferedSameDocNavs = [];
    this.detachedFrames.clear();
    this.pendingDocumentReopened = false;
    const metrics = this.wasm.loadPage(
      docUrl,
      effectiveHtml,
      !this.scriptExecutionDisabled && this.sandbox.scripts,
      false,
      sandboxBits(this.sandbox),
    );
    this.pageLoaded = true;
    if (this.loadGatePending) {
      setTimeout(() => {
        if (this.closed || !this.loadGatePending || this.loadGateSerial !== gateSerial) return;
        void this.withLock(() => this.releaseDeferredLoadInner()).catch(() => {});
      }, 4000);
    }
    this.timerClockAt = Date.now();
    this.lastFiredHostMs = 0;
    this.ticksSinceClockMove = 0;
    this.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(){try{var ev;try{ev=new PageTransitionEvent("pageshow",{persisted:false});}` +
        `catch(e){ev=new Event("pageshow");}window.dispatchEvent(ev);}catch(e){}})()`,
      returnByValue: true,
      awaitPromise: false,
    });
    this.flushDeferredDynamicScripts();
    this.initialNavigateFlush = true;
    try {
      // DCL budget: cross-origin dynamic scripts and slow third-party requests finish in awaitLoad.
      await this.flushHostEvents({ pumpAsync: false, deadlineMs: Date.now() + 120 });
    } finally {
      this.initialNavigateFlush = false;
    }
    this.resetDateClock();
    this.resetPerformanceClock();
    this.url = docUrl;
    if (await this.loadPendingImages({ skipLazy: true })) {
      await this.flushHostEvents({ pumpAsync: false });
    }
    this.bufferingNavs = false;
    const sameDocumentNavigations = this.bufferedSameDocNavs.splice(0);
    this.title = metrics.title || "";
    this.scrollX = 0;
    this.scrollY = 0;
    this.seq += 1;
    const doc = this.wasm.cdp("DOM.getDocument", { depth: 0 });
    const root = doc?.result?.root as JsonRecord | undefined;
    const documentNodeId = Number(root?.nodeId) || 0;
    const errorList = Array.isArray(metrics.errorList) ? metrics.errorList : [];
    const drainedExceptions = this.pendingExceptions.splice(0);
    const exceptions =
      drainedExceptions.length > 0
        ? drainedExceptions
        : errorList.slice(0, 10).map((msg) => ({
            timestamp: Date.now(),
            text: "Uncaught",
            scriptId: "",
            url: docUrl,
            className: "Error",
            message: String(msg),
            stack: "",
          }));
    return {
      ...this.drainReply(),
      readyState: "interactive",
      title: this.title,
      nodeCount: typeof metrics.domNodes === "number" ? metrics.domNodes : 0,
      documentNodeId,
      url: docUrl,
      scriptCount: typeof metrics.scripts === "number" ? metrics.scripts : 0,
      exceptions,
      sameDocumentNavigations,
      phases: {},
    };
  }

  async awaitLoad(): Promise<JsonRecord> {
    const pending = this.pendingPreloads || [];
    let updated = false;
    if (pending.length > 0) {
      await Promise.race([
        Promise.allSettled(pending),
        new Promise((resolve) => setTimeout(resolve, 10_000)),
      ]);
      this.pendingPreloads = [];
      updated = true;
    }
    if (await this.loadPendingImages()) updated = true;
    if (updated) this.markPaintDirty();
    await this.flushHostEvents({ pumpAsync: false });
    return { ...this.drainReply(), exceptions: this.pendingExceptions.splice(0), phases: {} };
  }

  async unload(): Promise<JsonRecord> {
    await this.flushHostEvents({ pumpAsync: false });
    return {
      ok: true,
      ...this.drainReply(),
      exceptions: this.pendingExceptions.splice(0),
      history: [],
    };
  }

  async drainConsole(): Promise<JsonRecord> {
    await this.flushHostEvents({ pumpAsync: false });
    return { ...this.drainReply(), exceptions: this.pendingExceptions.splice(0) };
  }

  syncCookies(cookies: unknown): JsonRecord {
    this.cookies = this.sandbox.sameOrigin && typeof cookies === "string" ? cookies : "";
    this.ksCall("__ks.syncCookies", { cookies: this.cookies });
    return { ok: true };
  }

  installBindings(names: unknown): JsonRecord {
    const list = Array.isArray(names)
      ? names.filter((name): name is string => typeof name === "string" && !!name)
      : [];
    if (list.length > 0) this.ksCall("__ks.installBindings", { names: list });
    return { ok: true };
  }

  async deliverWorkerEvent(params?: JsonRecord): Promise<JsonRecord> {
    const p = params || {};
    const workerId = Number(p.workerId) || 0;
    const kind =
      typeof p.type === "string" ? p.type : typeof p.kind === "string" ? p.kind : "";
    const payload: JsonRecord = { workerId, kind };
    if (kind === "message") {
      let dataJson = "null";
      try {
        const json = JSON.stringify(p.data);
        if (typeof json === "string") dataJson = json;
      } catch {}
      payload.dataJson = dataJson;
    } else if (kind === "error") {
      payload.message = typeof p.message === "string" ? p.message : "";
      payload.filename = typeof p.filename === "string" ? p.filename : "";
      payload.lineno = Number(p.lineno) || 0;
      payload.colno = Number(p.colno) || 0;
    }
    this.ksCall("__ks.deliverWorkerEvent", payload);
    await this.flushHostEvents({ pumpAsync: false });
    return { ok: true };
  }

  async webStorage(params?: JsonRecord): Promise<JsonRecord> {
    const p = params || {};
    if (!this.sandbox.sameOrigin) {
      if (p.op === "entries") return { seq: 0, entries: [] };
      return { seq: 0 };
    }
    if (p.op === "flush") {
      await this.flushHostEvents({ pumpAsync: false });
    }
    const out = this.ksCall("__ks.webStorage", p);
    if (!out || typeof out !== "object") {
      if (p.op === "entries") return { seq: 0, entries: [] };
      return { seq: 0 };
    }
    const seq = typeof out.seq === "number" ? out.seq : 0;
    if (p.op === "entries") {
      return { seq, entries: Array.isArray(out.entries) ? out.entries : [] };
    }
    return { seq };
  }

  makeRenderPort(): RpcTarget {
    return new RenderPort(this);
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    try {
      this.closedResolve?.();
    } catch {}
    this.closePageSockets();
    this.cryptoKeys.clear();
    for (const stub of [this.upstream, this.outbound]) {
      try {
        stub?.[Symbol.dispose]?.();
      } catch {}
    }
  }

  [Symbol.dispose](): void {
    this.close();
  }
}

export type { KeyReply };
