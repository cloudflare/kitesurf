// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-V8 page isolate: wraps wave-wind's zero-import wasm behind the PageScript RPC surface.

import { RpcTarget, WorkerEntrypoint, abortIsolate } from "cloudflare:workers";
import wasmModule from "./wave_wind.wasm";

const enc = new TextEncoder();
const dec = new TextDecoder();

function dupStub(raw) {
  return raw && typeof raw.dup === "function" ? raw.dup() : raw;
}

function emptyDrain() {
  return { console: [], cookieWrites: [], cdpMutations: [] };
}

function emptyKeyReply() {
  return {
    ...emptyDrain(),
    defaultPrevented: false,
    navigateTo: null,
    navigatePost: null,
  };
}

function errorMessage(err) {
  return err instanceof Error ? err.message : String(err);
}

function buttonName(button) {
  switch (Number(button) || 0) {
    case 1:
      return "middle";
    case 2:
      return "right";
    case 3:
      return "back";
    case 4:
      return "forward";
    default:
      return "left";
  }
}

function modifiersFromInit(init) {
  return (
    (init.altKey ? 1 : 0) |
    (init.ctrlKey ? 2 : 0) |
    (init.metaKey ? 4 : 0) |
    (init.shiftKey ? 8 : 0)
  );
}

function tagAttrs(tag) {
  const attrs = new Map();
  const body = tag.replace(/^<\s*[a-z0-9-]+/i, "").replace(/\/?>$/, "");
  const re = /([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;
  let m;
  while ((m = re.exec(body)) !== null) {
    const name = m[1].toLowerCase();
    if (!attrs.has(name)) attrs.set(name, m[2] ?? m[3] ?? m[4] ?? "");
  }
  return attrs;
}

function scanSubresources(html, baseUrl) {
  const out = [];
  const seen = new Set();
  const push = (raw, kind, cors) => {
    if (!raw) return;
    let url;
    try {
      url = new URL(raw, baseUrl).href;
    } catch {
      return;
    }
    if (!/^https?:/i.test(url)) return;
    const key = `${kind}:${url}:${cors}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ url, kind, cors });
  };
  for (const m of html.matchAll(/<script\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    if (!attrs.has("src")) continue;
    push(attrs.get("src"), "Script", attrs.has("crossorigin") ? "cors" : "no-cors");
  }
  for (const m of html.matchAll(/<link\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    const rel = (attrs.get("rel") || "").toLowerCase().split(/\s+/);
    if (!rel.includes("stylesheet") || !attrs.has("href")) continue;
    push(attrs.get("href"), "Stylesheet", attrs.has("crossorigin") ? "cors" : "no-cors");
  }
  return out;
}

function createWasm() {
  const instance = new WebAssembly.Instance(wasmModule, {});
  const ex = instance.exports;
  const mem = ex.memory;
  const writeBytes = (bytes) => {
    const ptr = ex.ww_alloc(bytes.length);
    if (bytes.length > 0) new Uint8Array(mem.buffer, ptr, bytes.length).set(bytes);
    return ptr;
  };
  const readResult = (len) => {
    if (!len) return new Uint8Array(0);
    return new Uint8Array(mem.buffer, ex.ww_result_ptr(), len).slice();
  };
  const cdp = (method, params = {}) => {
    const m = enc.encode(method);
    const p = enc.encode(JSON.stringify(params ?? {}));
    const mp = writeBytes(m);
    const pp = writeBytes(p);
    const len = ex.ww_cdp(mp, m.length, pp, p.length);
    ex.ww_dealloc(mp, m.length);
    ex.ww_dealloc(pp, p.length);
    const text = dec.decode(readResult(len));
    try {
      return JSON.parse(text);
    } catch {
      return { error: { code: -32000, message: "drop-v8: bad CDP JSON: " + text.slice(0, 200) } };
    }
  };
  return {
    init(width, height) {
      return ex.ww_init(width, height) === 0;
    },
    preload(url, status, contentType, body) {
      const u = enc.encode(url);
      const c = enc.encode(contentType || "text/plain");
      const b = body instanceof Uint8Array ? body : enc.encode(String(body ?? ""));
      const up = writeBytes(u);
      const cp = writeBytes(c);
      const bp = writeBytes(b);
      ex.ww_preload(up, u.length, cp, c.length, bp, b.length, status);
      ex.ww_dealloc(up, u.length);
      ex.ww_dealloc(cp, c.length);
      ex.ww_dealloc(bp, b.length);
    },
    loadPage(url, html, runScripts, paint) {
      const u = enc.encode(url);
      const h = enc.encode(html);
      const up = writeBytes(u);
      const hp = writeBytes(h);
      const len = ex.ww_load_page(up, u.length, hp, h.length, runScripts ? 1 : 0, paint ? 1 : 0);
      ex.ww_dealloc(up, u.length);
      ex.ww_dealloc(hp, h.length);
      const text = dec.decode(readResult(len));
      if (!text) {
        return {
          title: "",
          domNodes: 0,
          scripts: 0,
          errors: 1,
          errorList: ["ww_load_page failed"],
        };
      }
      return JSON.parse(text);
    },
    renderKsc0() {
      return readResult(ex.ww_render_ksc0());
    },
    cdp,
    memoryBytes() {
      return mem.buffer.byteLength;
    },
  };
}

class RenderPort extends RpcTarget {
  constructor(host) {
    super();
    this.host = host;
  }

  recordScene(args) {
    return this.host.call("queryDom", { method: "recordScene", args: args || {} }, { t: Date.now() });
  }

  getPaintResources(args) {
    return this.host.call(
      "queryDom",
      { method: "getPaintResources", args: args || {} },
      { t: Date.now() },
    );
  }

  getFontUrlData(args) {
    return this.host.call(
      "queryDom",
      { method: "getFontUrlData", args: args || {} },
      { t: Date.now() },
    );
  }

  refetchImage(args) {
    return this.host.call("queryDom", { method: "refetchImage", args: args || {} }, { t: Date.now() });
  }

  recordPdfScenes(args) {
    return this.host.call(
      "queryDom",
      { method: "recordPdfScenes", args: args || {} },
      { t: Date.now() },
    );
  }
}

class RetainedPageScriptSession extends RpcTarget {
  constructor(init, stamp) {
    super();
    const open = init || {};
    this.upstream = dupStub(open.upstream);
    this.outbound = dupStub(open.outbound);
    this.stamp = stamp || "";
    this.queue = Promise.resolve();
    this.wasm = createWasm();
    this.inited = false;
    this.viewportWidth = 1280;
    this.viewportHeight = 720;
    this.url = "about:blank";
    this.title = "";
    this.seq = 0;
    this.scrollX = 0;
    this.scrollY = 0;
    this.scriptExecutionDisabled = false;
    this.layoutMode = "full";
    this.preloaded = new Set();
    this.scripts = new Map();
    this.scriptSeq = 0;
    this.cookies = "";
    this.closed = false;
  }

  call(method, params) {
    if (this.closed) return Promise.reject(new Error("drop-v8: session closed"));
    const run = this.queue.then(() => this.dispatch(method, params || {}));
    this.queue = run.then(
      () => {},
      () => {},
    );
    return run;
  }

  dispatch(method, params) {
    switch (method) {
      case "navigate":
        return this.navigate(params.html, params.url, params.opts);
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
        return { ok: false };
      case "iframeInstallsSettled":
        return { ok: true };
      case "setFrameBitmap":
        return { ok: false, rc: -1, error: "drop-v8: unsupported" };
      case "clearFrameBitmap":
        return { ok: true };
      case "deliverMessage":
        return { ok: false, error: "drop-v8: unsupported" };
      case "deliverWorkerEvent":
        return { ok: true };
      case "evaluate":
        return this.evaluate(params.expression, params.opts);
      case "callFunctionOn":
        return this.callFunctionOn(params.functionDeclaration, params.argSpecs, params.opts);
      case "releaseObject":
        return this.releaseObject(params.objectId);
      case "getProperties":
        return this.getProperties(params.objectId, params.opts);
      case "compileScript":
        return this.compileScript(params.expression, params.sourceURL, params.persistScript);
      case "runScript":
        return this.runScript(params.scriptId, params.opts);
      case "queryDom":
        return this.queryDom(params.method, params.args);
      case "dispatchMouseEvent":
        return this.dispatchMouseEvent(params.type, params.init);
      case "dispatchKeyEvent":
        return this.dispatchKeyEvent(params.type, params.init);
      case "insertText":
        return this.insertText(params.text);
      default:
        throw new Error("drop-v8: unsupported PageScript method " + method);
    }
  }

  toWireObjectId(raw) {
    if (typeof raw === "string" && raw.startsWith("obj:")) {
      return this.stamp ? `ps:${this.stamp}:${raw.slice(4)}` : raw;
    }
    return raw;
  }

  fromWireObjectId(id) {
    const prefix = this.stamp ? `ps:${this.stamp}:` : "";
    if (prefix && typeof id === "string" && id.startsWith(prefix)) {
      return `obj:${id.slice(prefix.length)}`;
    }
    return id;
  }

  drainReply() {
    return { ...emptyDrain(), documentReopened: false };
  }

  adaptEval(response) {
    if (!response || response.error) {
      const message = response?.error?.message || "drop-v8: CDP call failed";
      return {
        ...this.drainReply(),
        ok: false,
        exception: { text: "Uncaught", message, stack: null, className: "Error" },
      };
    }
    const payload = response.result || {};
    if (payload.exceptionDetails) {
      const details = payload.exceptionDetails;
      const ex = details.exception || {};
      return {
        ...this.drainReply(),
        ok: false,
        exception: {
          text: "Uncaught",
          message: ex.description || details.text || "Uncaught",
          stack: ex.description || null,
          className: ex.className || "Error",
        },
      };
    }
    return {
      ...this.drainReply(),
      ...this.remoteToPacked(payload.result || { type: "undefined" }),
    };
  }

  remoteToPacked(remote) {
    const source = remote || {};
    const out = { ok: true, type: source.type || "undefined", serializationError: null };
    if (source.subtype) out.subtype = source.subtype;
    if (source.className) out.className = source.className;
    if (typeof source.description === "string") out.description = source.description;
    if (Object.prototype.hasOwnProperty.call(source, "value")) {
      try {
        const json = JSON.stringify(source.value);
        if (json !== undefined) out.valueJson = json;
      } catch {}
    }
    if (source.objectId) out.objectId = this.toWireObjectId(source.objectId);
    if (source.unserializableValue && !out.description) {
      out.description = source.unserializableValue;
    }
    return out;
  }

  cdpResult(method, params) {
    const resp = this.wasm.cdp(method, params || {});
    if (resp?.error) throw new Error(resp.error.message || `drop-v8: ${method} failed`);
    return resp?.result ?? {};
  }

  async preloadSubresource(sub) {
    if (this.preloaded.has(sub.url)) return;
    this.preloaded.add(sub.url);
    try {
      const headers = [
        ["x-kitesurf-resource-type", sub.kind],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-credentials", "same-origin"],
        [
          sub.kind === "Stylesheet" ? "x-kitesurf-stylesheet-cors" : "x-kitesurf-script-cors",
          sub.cors,
        ],
      ];
      const response = this.outbound
        ? await this.outbound({ url: sub.url, method: "GET", headers, body: null })
        : await fetch(sub.url, { headers });
      if (!response) return;
      if (!response.ok) {
        try {
          await response.body?.cancel();
        } catch {}
        return;
      }
      const fallbackType = sub.kind === "Stylesheet" ? "text/css" : "text/javascript";
      const contentType = response.headers?.get?.("content-type") || fallbackType;
      const body = new Uint8Array(await response.arrayBuffer());
      this.wasm.preload(sub.url, response.status || 200, contentType, body);
    } catch {}
  }

  async navigate(html, url, opts) {
    const o = opts || {};
    const htmlText = typeof html === "string" ? html : dec.decode(html?.utf8 ?? new Uint8Array(0));
    const docUrl = typeof url === "string" && url ? url : "about:blank";
    const vw = typeof o.viewportWidth === "number" ? o.viewportWidth : this.viewportWidth;
    const vh = typeof o.viewportHeight === "number" ? o.viewportHeight : this.viewportHeight;
    if (!this.inited) {
      this.wasm.init(vw, vh);
      this.inited = true;
    } else if (vw !== this.viewportWidth || vh !== this.viewportHeight) {
      this.wasm.cdp("Emulation.setDeviceMetricsOverride", {
        width: vw,
        height: vh,
        deviceScaleFactor: 1,
        mobile: o.viewportMobile === true,
      });
    }
    this.viewportWidth = vw;
    this.viewportHeight = vh;
    this.scriptExecutionDisabled = o.scriptExecutionDisabled === true || this.scriptExecutionDisabled;
    this.preloaded.clear();
    if (/^https?:/i.test(docUrl)) {
      this.wasm.preload(docUrl, 200, "text/html; charset=utf-8", enc.encode(htmlText));
    }
    const subs = scanSubresources(htmlText, docUrl);
    await Promise.all(subs.map((sub) => this.preloadSubresource(sub)));
    const metrics = this.wasm.loadPage(docUrl, htmlText, !this.scriptExecutionDisabled, true);
    this.url = docUrl;
    this.title = metrics.title || "";
    this.scrollX = 0;
    this.scrollY = 0;
    this.seq += 1;
    const doc = this.wasm.cdp("DOM.getDocument", { depth: 0 });
    const documentNodeId = doc?.result?.root?.nodeId ?? 0;
    const errorList = Array.isArray(metrics.errorList) ? metrics.errorList : [];
    const exceptions = errorList.slice(0, 10).map((msg) => ({
      timestamp: Date.now(),
      text: "Uncaught",
      scriptId: "",
      url: docUrl,
      className: "Error",
      message: String(msg),
      stack: "",
    }));
    return {
      readyState: "interactive",
      title: this.title,
      nodeCount: typeof metrics.domNodes === "number" ? metrics.domNodes : 0,
      documentNodeId,
      url: docUrl,
      scriptCount: typeof metrics.scripts === "number" ? metrics.scripts : 0,
      exceptions,
      phases: {},
    };
  }

  awaitLoad() {
    return { ...emptyDrain(), exceptions: [], phases: {} };
  }

  unload() {
    return { ok: true, console: [], cookieWrites: [], history: [] };
  }

  drainConsole() {
    return { ...emptyDrain(), exceptions: [] };
  }

  syncCookies(cookies) {
    this.cookies = typeof cookies === "string" ? cookies : "";
    return { ok: true };
  }

  installBindings() {
    return { ok: true };
  }

  webStorage(params) {
    if (params?.op === "entries") return { seq: 0, entries: [] };
    return { seq: 0 };
  }

  evaluate(expression, opts) {
    const o = opts || {};
    const response = this.wasm.cdp("Runtime.evaluate", {
      expression: String(expression ?? ""),
      returnByValue: o.returnByValue === true,
      awaitPromise: o.awaitPromise === true,
    });
    return this.adaptEval(response);
  }

  callFunctionOn(functionDeclaration, argSpecs, opts) {
    const o = opts || {};
    const specs = Array.isArray(argSpecs) ? argSpecs : [];
    const args = specs.map((spec) => {
      if (spec && typeof spec.objectId === "string") {
        return { objectId: this.fromWireObjectId(spec.objectId) };
      }
      if (spec && typeof spec.json === "string") {
        try {
          return { value: JSON.parse(spec.json) };
        } catch {
          return { value: null };
        }
      }
      return {};
    });
    const params = {
      functionDeclaration: String(functionDeclaration ?? ""),
      arguments: args,
      returnByValue: o.returnByValue === true,
      awaitPromise: o.awaitPromise === true,
    };
    if (o.thisObjectId) params.objectId = this.fromWireObjectId(o.thisObjectId);
    return this.adaptEval(this.wasm.cdp("Runtime.callFunctionOn", params));
  }

  getProperties(objectId, opts) {
    const o = opts || {};
    const response = this.wasm.cdp("Runtime.getProperties", {
      objectId: this.fromWireObjectId(objectId),
      ownProperties: o.ownProperties !== false,
    });
    if (!response || response.error) return { result: [] };
    const list = Array.isArray(response.result?.result) ? response.result.result : [];
    const result = list.map((d) => {
      const out = {
        name: String(d.name ?? ""),
        configurable: Boolean(d.configurable),
        enumerable: Boolean(d.enumerable),
        isOwn: Boolean(d.isOwn),
      };
      if (typeof d.writable === "boolean") out.writable = d.writable;
      if (d.value) out.value = this.remoteToPacked(d.value);
      if (d.get) out.get = this.remoteToPacked(d.get);
      if (d.set) out.set = this.remoteToPacked(d.set);
      return out;
    });
    return { result };
  }

  releaseObject(objectId) {
    this.wasm.cdp("Runtime.releaseObject", { objectId: this.fromWireObjectId(objectId) });
    return { ok: true };
  }

  compileScript(expression, sourceURL, persistScript) {
    if (persistScript === false) return { ok: true, scriptId: null };
    const seq = ++this.scriptSeq;
    const scriptId = "cs:" + this.stamp + ":" + seq;
    const source = String(expression ?? "");
    this.scripts.set(scriptId, source);
    this.scripts.set(String(seq), source);
    return { ok: true, scriptId };
  }

  runScript(scriptId, opts) {
    let expression = this.scripts.get(scriptId);
    if (expression === undefined && typeof scriptId === "string") {
      const m = /^cs:[^:]*:(\d+)$/.exec(scriptId);
      if (m) expression = this.scripts.get(m[1]);
    }
    if (expression === undefined) {
      return {
        ...this.drainReply(),
        ok: false,
        exception: {
          text: "Uncaught",
          message: "drop-v8: unknown scriptId",
          stack: null,
          className: "Error",
        },
      };
    }
    return this.evaluate(expression, opts);
  }

  dispatchMouseEvent(type, init) {
    const i = init || {};
    const map = { mousedown: "mousePressed", mouseup: "mouseReleased", mousemove: "mouseMoved" };
    const cdpType = map[type];
    if (cdpType) {
      const params = {
        type: cdpType,
        x: Number(i.clientX) || 0,
        y: Number(i.clientY) || 0,
        button: buttonName(i.button),
        clickCount: Number(i.detail) || 1,
        modifiers: modifiersFromInit(i),
      };
      if (typeof i.buttons === "number") params.buttons = i.buttons;
      this.wasm.cdp("Input.dispatchMouseEvent", params);
    }
    return { ...emptyKeyReply(), hashNavigateTo: null };
  }

  dispatchKeyEvent(type, init) {
    const i = init || {};
    const map = { keydown: "keyDown", keyup: "keyUp", keypress: "char" };
    const cdpType = map[type];
    if (cdpType) {
      const params = {
        type: cdpType,
        key: i.key ?? "",
        code: i.code ?? "",
        text: i.text ?? "",
        modifiers: modifiersFromInit(i),
      };
      if (typeof i.keyCode === "number") params.windowsVirtualKeyCode = i.keyCode;
      this.wasm.cdp("Input.dispatchKeyEvent", params);
    }
    return { ...emptyKeyReply() };
  }

  insertText(text) {
    this.wasm.cdp("Input.insertText", { text: String(text ?? "") });
    return { ...emptyKeyReply() };
  }

  rootNodeId() {
    const doc = this.cdpResult("DOM.getDocument", { depth: 0 });
    return doc?.root?.nodeId ?? 0;
  }

  outerHtmlFor(nodeId) {
    const id = typeof nodeId === "number" && nodeId > 0 ? nodeId : this.rootNodeId();
    const result = this.cdpResult("DOM.getOuterHTML", { nodeId: id });
    return typeof result.outerHTML === "string" ? result.outerHTML : "";
  }

  targetParams(args) {
    const params = {};
    if (args?.objectId) params.objectId = this.fromWireObjectId(args.objectId);
    if (args?.nodeId) params.nodeId = args.nodeId;
    return params;
  }

  updateScrollFromLayout() {
    try {
      const metrics = this.cdpResult("Page.getLayoutMetrics", {});
      const lv = metrics.layoutViewport || {};
      if (typeof lv.pageX === "number") this.scrollX = lv.pageX;
      if (typeof lv.pageY === "number") this.scrollY = lv.pageY;
    } catch {}
  }

  layoutMetrics() {
    let result = null;
    try {
      result = this.cdpResult("Page.getLayoutMetrics", {});
    } catch {}
    const lv = result?.layoutViewport || {};
    const cs = result?.contentSize || {};
    const scrollX = typeof lv.pageX === "number" ? lv.pageX : this.scrollX;
    const scrollY = typeof lv.pageY === "number" ? lv.pageY : this.scrollY;
    const viewportWidth = typeof lv.clientWidth === "number" ? lv.clientWidth : this.viewportWidth;
    const viewportHeight =
      typeof lv.clientHeight === "number" ? lv.clientHeight : this.viewportHeight;
    this.scrollX = scrollX;
    this.scrollY = scrollY;
    return {
      viewportWidth,
      viewportHeight,
      scrollX,
      scrollY,
      contentWidth: typeof cs.width === "number" ? cs.width : viewportWidth,
      contentHeight: typeof cs.height === "number" ? cs.height : viewportHeight,
    };
  }

  recordScene(args) {
    const scene = this.wasm.renderKsc0();
    if (scene.length === 0) {
      return {
        scene: null,
        error: "drop-v8: empty KSC0",
        seq: this.seq,
        scrollX: this.scrollX,
        scrollY: this.scrollY,
      };
    }
    this.updateScrollFromLayout();
    this.seq += 1;
    return {
      scene,
      seq: this.seq,
      scrollX: this.scrollX,
      scrollY: this.scrollY,
      unchanged: false,
      idle: true,
      clip: args?.clip ?? null,
      partial: false,
    };
  }

  setViewport(args) {
    const width = typeof args?.width === "number" ? args.width : this.viewportWidth;
    const height = typeof args?.height === "number" ? args.height : this.viewportHeight;
    this.viewportWidth = width;
    this.viewportHeight = height;
    try {
      this.cdpResult("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: args?.mobile === true,
      });
    } catch (err) {
      return {
        ok: false,
        width,
        height,
        scrollX: this.scrollX,
        scrollY: this.scrollY,
        error: errorMessage(err),
      };
    }
    return { ok: true, width, height, scrollX: this.scrollX, scrollY: this.scrollY };
  }

  setMediaType(args) {
    const media = args?.media === "print" ? "print" : "screen";
    const params = { media };
    if (typeof args?.darkColorScheme === "boolean") {
      params.features = [
        { name: "prefers-color-scheme", value: args.darkColorScheme ? "dark" : "light" },
      ];
    }
    try {
      this.cdpResult("Emulation.setEmulatedMedia", params);
    } catch (err) {
      return { ok: false, media, changed: false, error: errorMessage(err) };
    }
    return { ok: true, media, changed: true };
  }

  getRectFor(args) {
    const result = this.cdpResult("DOM.getBoxModel", this.targetParams(args));
    const model = result.model || {};
    const content = Array.isArray(model.content) ? model.content : [];
    const rect = {
      x: Number(content[0]) || 0,
      y: Number(content[1]) || 0,
      width: Number(model.width) || 0,
      height: Number(model.height) || 0,
    };
    return { rect, rects: [rect] };
  }

  getOuterHTMLStream(args) {
    const html = this.outerHtmlFor(args?.nodeId);
    const bytes = enc.encode(html);
    const stream = new ReadableStream({
      start(controller) {
        if (bytes.byteLength > 0) controller.enqueue(bytes);
        controller.close();
      },
    });
    return { byteLength: bytes.byteLength, outerHTMLUtf8: stream };
  }

  queryDom(method, args) {
    const a = args || {};
    switch (method) {
      case "getDocument": {
        const result = this.cdpResult("DOM.getDocument", {
          depth: a.depth ?? 1,
          pierce: a.pierce === true,
        });
        return { root: result.root };
      }
      case "nodeSubtree": {
        const result = this.cdpResult("DOM.describeNode", {
          nodeId: a.nodeId,
          depth: a.depth ?? -1,
        });
        return { node: result.node ?? null };
      }
      case "nodeAncestors":
        return { ancestorIds: [] };
      case "childNodeLists":
        return { lists: [] };
      case "querySelector": {
        try {
          const result = this.cdpResult("DOM.querySelector", { selector: a.selector });
          return { nodeId: result.nodeId ?? 0 };
        } catch (err) {
          return { nodeId: 0, error: errorMessage(err) };
        }
      }
      case "querySelectorAll": {
        try {
          const result = this.cdpResult("DOM.querySelectorAll", { selector: a.selector });
          return { nodeIds: result.nodeIds ?? [] };
        } catch (err) {
          return { nodeIds: [], error: errorMessage(err) };
        }
      }
      case "getOuterHTML":
        return this.getOuterHTMLStream(a);
      case "getOuterHTMLAndSeq":
        return {
          outerHTML: this.outerHtmlFor(0),
          seq: this.seq,
          scrollX: this.scrollX,
          scrollY: this.scrollY,
        };
      case "describeNode": {
        const params = this.targetParams(a);
        params.depth = a.depth ?? 0;
        const result = this.cdpResult("DOM.describeNode", params);
        return { node: result.node ?? null };
      }
      case "resolveNode": {
        const result = this.cdpResult("DOM.resolveNode", { nodeId: a.nodeId });
        if (!result.object) return {};
        const object = { ...result.object };
        if (object.objectId) object.objectId = this.toWireObjectId(object.objectId);
        return { object };
      }
      case "getAttributes": {
        const result = this.cdpResult("DOM.getAttributes", { nodeId: a.nodeId });
        return { attributes: result.attributes ?? [] };
      }
      case "setAttributeValue": {
        this.cdpResult("DOM.setAttributeValue", {
          nodeId: a.nodeId,
          name: a.name,
          value: a.value ?? "",
        });
        return {};
      }
      case "removeAttribute": {
        this.cdpResult("DOM.removeAttribute", { nodeId: a.nodeId, name: a.name });
        return {};
      }
      case "removeNode": {
        this.cdpResult("DOM.removeNode", { nodeId: a.nodeId });
        return {};
      }
      case "focus": {
        this.cdpResult("DOM.focus", this.targetParams(a));
        return {};
      }
      case "scrollIntoViewIfNeeded": {
        const params = this.targetParams(a);
        if (a.rect) params.rect = a.rect;
        try {
          this.cdpResult("DOM.scrollIntoViewIfNeeded", params);
          return { found: true, scrolled: false };
        } catch {
          return { found: false };
        }
      }
      case "getRect":
        return this.getRectFor(a);
      case "getBoxModel": {
        const result = this.cdpResult("DOM.getBoxModel", this.targetParams(a));
        return { model: result.model ?? null };
      }
      case "getContentQuads": {
        const result = this.cdpResult("DOM.getContentQuads", this.targetParams(a));
        return { quads: result.quads ?? [] };
      }
      case "elementFromPoint": {
        const result = this.cdpResult("DOM.getNodeForLocation", {
          x: Number(a.x) || 0,
          y: Number(a.y) || 0,
        });
        return { nodeId: result.nodeId ?? 0 };
      }
      case "getComputedStyle": {
        const result = this.cdpResult("CSS.getComputedStyleForNode", { nodeId: a.nodeId });
        return { computedStyle: result.computedStyle ?? [] };
      }
      case "getInlineStylesForNode": {
        const result = this.cdpResult("CSS.getInlineStylesForNode", this.targetParams(a));
        return { inlineStyle: result.inlineStyle ?? null };
      }
      case "layoutMetrics":
        return this.layoutMetrics();
      case "setViewport":
        return this.setViewport(a);
      case "setMediaType":
        return this.setMediaType(a);
      case "setScriptExecutionDisabled":
        this.scriptExecutionDisabled = a.disabled === true;
        return { ok: true, disabled: this.scriptExecutionDisabled };
      case "setLayoutMode":
        this.layoutMode = String(a.mode || "full");
        return { ok: true, mode: this.layoutMode };
      case "getLayoutMode":
        return { mode: this.layoutMode };
      case "setCdpDomActive":
        return { ok: true };
      case "setSuppressBackgrounds":
        return { ok: true, changed: false };
      case "awaitPendingResources":
        return { ok: true, waited: false, timedOut: false };
      case "hasPendingCriticalResources":
        return { pending: false };
      case "pumpTasks":
        return { seq: this.seq, animating: false, pumped: -1, idle: true };
      case "recordScene":
        return this.recordScene(a);
      case "getPaintResources":
        return { batch: new Uint8Array(0) };
      case "getFontUrlData":
        return { bytes: null };
      case "refetchImage":
        return { key: null };
      case "recordPdfScenes":
        return { pageCount: 0, error: "drop-v8: PDF unsupported" };
      case "enumerateStyleSheets":
        return { sheets: [] };
      case "parseStyleSheet":
        return { sheet: { rules: [] } };
      case "matchSelectorList":
        return { matches: [] };
      case "getPageState":
        return {
          seq: this.seq,
          scrollX: this.scrollX,
          scrollY: this.scrollY,
          href: this.url,
          title: this.title,
        };
      case "getSceneStats":
        return {
          seq: this.seq,
          scrollX: this.scrollX,
          scrollY: this.scrollY,
          statsJson: "{}",
        };
      case "getMemoryStats":
        return { bytes: this.wasm.memoryBytes(), initialBytes: 0, deltaBytes: 0 };
      case "markPaintDamage":
        return { ok: true };
      case "paintDamageSince":
        return { ids: [] };
      case "pageBoxJson":
        return { ok: false, error: "drop-v8: PDF unsupported" };
      case "traverseHistory":
        return { moved: false };
      case "setHistoryLength":
        return { ok: true };
      default:
        return {};
    }
  }

  makeRenderPort() {
    return new RenderPort(this);
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    for (const stub of [this.upstream, this.outbound]) {
      try {
        stub?.[Symbol.dispose]?.();
      } catch {}
    }
  }

  [Symbol.dispose]() {
    this.close();
  }
}

export class PageScript extends WorkerEntrypoint {
  constructor(ctx, env) {
    super(ctx, env);
    this.stamp =
      (env && env.KS_ISOLATE_STAMP) ||
      (ctx && ctx.props && ctx.props.KS_ISOLATE_STAMP) ||
      "";
  }

  openSession(init) {
    return new RetainedPageScriptSession(init, this.stamp);
  }

  killIsolate(reason) {
    try {
      abortIsolate(`kitesurf: ${reason || "generation retired"}`);
    } catch {}
  }
}

export default PageScript;
