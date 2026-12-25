// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-V8 page isolate: wraps wave-wind's zero-import wasm behind the PageScript RPC surface.

import { RpcTarget, WorkerEntrypoint, abortIsolate } from "cloudflare:workers";
import wasmModule from "./wave_wind.wasm";

const enc = new TextEncoder();
const dec = new TextDecoder();
const RELOAD_HOOK_BINDING = "__kitesurf_internal_reload__";
const CONTEXT_DESTROYED_MESSAGE = "Execution context was destroyed.";
const NAVIGATION_DESTROYED_MESSAGE =
  "Execution context was destroyed, most likely because of a navigation.";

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

const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const MAX_REDIRECTS = 20;

function getHeader(headers, name) {
  const lower = String(name).toLowerCase();
  for (const pair of headers) {
    if (String(pair[0]).toLowerCase() === lower) return String(pair[1]);
  }
  return null;
}

function setHeader(headers, name, value) {
  const lower = String(name).toLowerCase();
  for (let i = 0; i < headers.length; i++) {
    if (String(headers[i][0]).toLowerCase() === lower) {
      if (value === null) {
        headers.splice(i, 1);
        i--;
      } else {
        headers[i] = [headers[i][0], String(value)];
      }
      return;
    }
  }
  if (value !== null) headers.push([name, String(value)]);
}

function bodyBuffer(bytes) {
  if (!bytes || bytes.byteLength === 0) return null;
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
}

function blockedReason(response) {
  if (!response || Number(response.status) !== 403) return null;
  const headers = response.headers;
  if (!headers || typeof headers.get !== "function") return null;
  return headers.get("x-kitesurf-blocked");
}

async function throwIfBlocked(response) {
  const reason = blockedReason(response);
  if (!reason) return;
  if (reason === "cors") {
    try {
      await response.body?.cancel?.();
    } catch {}
    throw new TypeError("Failed to fetch");
  }
  let text = "";
  try {
    text = await response.text();
  } catch {}
  throw new TypeError(text || "Failed to fetch");
}

async function sendOutbound(session, url, method, headers, body) {
  if (session.outbound) return session.outbound({ url, method, headers, body });
  return fetch(url, { method, headers, body, redirect: "manual" });
}

async function followRedirects(session, first, url, method, headers, bodyBytes, redirectMode) {
  let response = first;
  let currentUrl = url;
  let currentMethod = method;
  let currentHeaders = headers.map((pair) => [String(pair[0]), String(pair[1])]);
  let currentBody = bodyBytes && currentMethod !== "GET" && currentMethod !== "HEAD" ? bodyBytes : null;
  let hops = 0;
  for (;;) {
    await throwIfBlocked(response);
    const status = Number(response.status) || 0;
    if (!REDIRECT_STATUSES.has(status)) break;
    const location = response.headers?.get?.("location");
    if (location === null || location === undefined) break;
    if (redirectMode === "error") {
      try {
        await response.body?.cancel?.();
      } catch {}
      throw new TypeError("Failed to fetch");
    }
    if (redirectMode === "manual") break;
    try {
      await response.body?.cancel?.();
    } catch {}
    if (location === "") throw new TypeError("Failed to fetch");
    let target;
    try {
      target = new URL(location, currentUrl);
    } catch {
      throw new TypeError("Failed to fetch");
    }
    if (target.protocol !== "http:" && target.protocol !== "https:") {
      throw new TypeError("Failed to fetch");
    }
    if (hops >= MAX_REDIRECTS) throw new TypeError("Failed to fetch");
    let currentOrigin = "";
    try {
      currentOrigin = new URL(currentUrl).origin;
    } catch {}
    if (target.origin !== currentOrigin) setHeader(currentHeaders, "authorization", null);
    const rewriteToGet =
      status === 303 || ((status === 301 || status === 302) && currentMethod === "POST");
    if (rewriteToGet) {
      currentMethod = status === 303 && currentMethod === "HEAD" ? "HEAD" : "GET";
      currentBody = null;
      for (const name of [
        "content-encoding",
        "content-language",
        "content-length",
        "content-location",
        "content-type",
      ]) {
        setHeader(currentHeaders, name, null);
      }
    }
    currentUrl = target.toString();
    hops += 1;
    response = await sendOutbound(
      session,
      currentUrl,
      currentMethod,
      currentHeaders,
      bodyBuffer(currentBody),
    );
    if (!response) throw new TypeError("Failed to fetch");
  }
  return { response, url: currentUrl, redirected: hops > 0 };
}

function isCrossOriginUrl(target, base) {
  try {
    const targetUrl = new URL(target, base || undefined);
    const baseUrl = new URL(base || "about:blank");
    return targetUrl.origin !== baseUrl.origin;
  } catch {
    return false;
  }
}

function parseWaveWindException(raw) {
  const text = String(raw ?? "");
  let message = text;
  const messageMatch = /(?:^|[{\s,])message:\s*("(?:[^"\\]|\\.)*")/.exec(text);
  if (messageMatch) {
    try {
      message = JSON.parse(messageMatch[1]);
    } catch {
      message = messageMatch[1].slice(1, -1);
    }
  }
  let stack = "";
  const stackMatch = /stack:\s*Some\(("(?:[^"\\]|\\.)*")\)/.exec(text);
  if (stackMatch) {
    try {
      stack = JSON.parse(stackMatch[1]);
    } catch {
      stack = stackMatch[1].slice(1, -1);
    }
  }
  const kindMatch = /kind:\s*([A-Za-z]+)/.exec(text);
  return { message, stack, className: kindMatch ? kindMatch[1] : "" };
}

function bytesToBase64(u8) {
  const bytes = u8 instanceof Uint8Array ? u8 : new Uint8Array(u8 || []);
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

function base64ToBytes(str) {
  if (!str) return new Uint8Array(0);
  const binary = atob(String(str));
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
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

function decodeHtmlAttr(raw) {
  if (!raw || !raw.includes("&")) return raw;
  return raw.replace(/&(#x[0-9a-f]+|#[0-9]+|amp|lt|gt|quot|apos);/gi, (match, ent) => {
    const lower = ent.toLowerCase();
    if (lower === "amp") return "&";
    if (lower === "lt") return "<";
    if (lower === "gt") return ">";
    if (lower === "quot") return "\"";
    if (lower === "apos") return "'";
    if (lower.startsWith("#x")) {
      const code = Number.parseInt(lower.slice(2), 16);
      return Number.isFinite(code) ? String.fromCodePoint(code) : match;
    }
    if (lower.startsWith("#")) {
      const code = Number.parseInt(lower.slice(1), 10);
      return Number.isFinite(code) ? String.fromCodePoint(code) : match;
    }
    return match;
  });
}

function tagAttrs(tag) {
  const attrs = new Map();
  const body = tag.replace(/^<\s*[a-z0-9-]+/i, "").replace(/\/?>$/, "");
  const re = /([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;
  let m;
  while ((m = re.exec(body)) !== null) {
    const name = m[1].toLowerCase();
    if (!attrs.has(name)) attrs.set(name, decodeHtmlAttr(m[2] ?? m[3] ?? m[4] ?? ""));
  }
  return attrs;
}

const MODULE_IMPORT_SOURCE =
  "\\bimport\\s+(?:(?:([A-Za-z_$][\\w$]*)\\s*,?\\s*)?" +
  "(?:\\*\\s*as\\s*([A-Za-z_$][\\w$]*))?" +
  "(?:\\{([^}]*)\\})?\\s*from\\s*)?" +
  "(['\"])([^'\"]+)\\4\\s*;?";

function resolveModuleSpecifier(spec, base) {
  try {
    return new URL(spec, base).href;
  } catch {
    return spec;
  }
}

function extractModuleScripts(html) {
  const scripts = [];
  const re = /<script\b([^>]*)>([\s\S]*?)<\/script\s*>/gi;
  let out = "";
  let last = 0;
  let match;
  while ((match = re.exec(html)) !== null) {
    const attrs = tagAttrs("<script" + match[1] + ">");
    const type = (attrs.get("type") || "").trim().toLowerCase();
    if (type !== "module") continue;
    out += html.slice(last, match.index);
    last = match.index + match[0].length;
    scripts.push({ src: attrs.get("src") || "", inline: match[2] || "" });
  }
  if (scripts.length === 0) return null;
  out += html.slice(last);
  return { html: out, scripts };
}

function transformModuleSource(source, moduleUrl) {
  let code = String(source || "");
  const exportedDecls = [];
  code = code.replace(
    /export\s*\{([^}]*)\}\s*from\s*(['"])([^'"]+)\2\s*;?/g,
    (full, list, quote, spec) => {
      const resolved = resolveModuleSpecifier(spec, moduleUrl);
      const req = `__ksReq(${JSON.stringify(resolved)})`;
      let out = "";
      for (const part of String(list).split(",").map((s) => s.trim()).filter(Boolean)) {
        const m = /^([A-Za-z_$][\w$]*)(?:\s+as\s+([A-Za-z_$][\w$]*))?$/.exec(part);
        if (!m) continue;
        const imported = m[1];
        const exported = m[2] || m[1];
        out += `__exports[${JSON.stringify(exported)}] = ${req}[${JSON.stringify(imported)}];\n`;
      }
      return out;
    },
  );
  code = code.replace(/export\s*\*\s*from\s*(['"])([^'"]+)\1\s*;?/g, (full, quote, spec) => {
    const resolved = resolveModuleSpecifier(spec, moduleUrl);
    const req = `__ksReq(${JSON.stringify(resolved)})`;
    return (
      `(function(){var m=${req};Object.keys(m).forEach(function(k){` +
      `if(k!=="default")__exports[k]=m[k];});})();\n`
    );
  });
  code = code.replace(/export\s+default\s+/g, "__exports.default = ");
  code = code.replace(/export\s*\{([^}]*)\}\s*;?/g, (full, list) => {
    let out = "";
    for (const part of String(list).split(",").map((s) => s.trim()).filter(Boolean)) {
      const m = /^([A-Za-z_$][\w$]*)(?:\s+as\s+([A-Za-z_$][\w$]*))?$/.exec(part);
      if (!m) continue;
      const local = m[1];
      const exported = m[2] || m[1];
      out += `__exports[${JSON.stringify(exported)}] = ${local};\n`;
    }
    return out;
  });
  code = code.replace(
    /\bexport\s+((?:async\s+)?function\s+([A-Za-z_$][\w$]*)|class\s+([A-Za-z_$][\w$]*)|(?:const|let|var)\s+([A-Za-z_$][\w$]*))/g,
    (full, decl, fnName, className, varName) => {
      const name = fnName || className || varName;
      if (name) exportedDecls.push(name);
      return decl;
    },
  );
  const importRe = new RegExp(MODULE_IMPORT_SOURCE, "g");
  code = code.replace(importRe, (full, def, ns, named, quote, spec) => {
    if (!spec) return full;
    const resolved = resolveModuleSpecifier(spec, moduleUrl);
    const req = `__ksReq(${JSON.stringify(resolved)})`;
    let out = "";
    if (def) out += `var ${def} = ${req}.default;\n`;
    if (ns) out += `var ${ns} = ${req};\n`;
    if (named !== undefined) {
      for (const part of String(named).split(",").map((s) => s.trim()).filter(Boolean)) {
        const m = /^([A-Za-z_$][\w$]*)(?:\s+as\s+([A-Za-z_$][\w$]*))?$/.exec(part);
        if (!m) continue;
        const imported = m[1];
        const local = m[2] || m[1];
        out += `var ${local} = ${req}[${JSON.stringify(imported)}];\n`;
      }
    }
    if (!out) out = `${req};\n`;
    return out;
  });
  for (const name of exportedDecls) {
    code += `\n__exports[${JSON.stringify(name)}] = ${name};`;
  }
  return code;
}

function moduleImportSpecifiers(source) {
  const specs = [];
  const re = new RegExp(MODULE_IMPORT_SOURCE, "g");
  let m;
  while ((m = re.exec(source)) !== null) {
    if (m[5]) specs.push(m[5]);
  }
  return specs;
}

function buildModuleBundle(entries, defs) {
  const lines = ["(function(){", "var __ksM = {};", "var __ksDefs = {};"];
  lines.push(
    "function __ksReq(u){if(__ksM[u])return __ksM[u];var e={};__ksM[u]=e;" +
      "var d=__ksDefs[u];if(d){try{d(e,__ksReq);}catch(err){setTimeout(function(){throw err;},0);}}" +
      "return e;}",
  );
  for (const [url, source] of defs) {
    const body = transformModuleSource(source, url);
    lines.push(
      `__ksDefs[${JSON.stringify(url)}] = function(__exports, __ksReq) {\n${body}\n};`,
    );
  }
  for (const entry of entries) {
    lines.push(`__ksReq(${JSON.stringify(entry.url)});`);
  }
  lines.push("})();");
  return lines.join("\n");
}

function insertScriptBeforeBodyClose(html, scriptTag) {
  const lower = html.toLowerCase();
  const bodyAt = lower.lastIndexOf("</body");
  if (bodyAt >= 0) return html.slice(0, bodyAt) + scriptTag + html.slice(bodyAt);
  const htmlAt = lower.lastIndexOf("</html");
  if (htmlAt >= 0) return html.slice(0, htmlAt) + scriptTag + html.slice(htmlAt);
  return html + scriptTag;
}

const CSS_URL_RE = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]+))\s*\)/gi;
const CSS_IMPORT_RE =
  /@import\s+(?:url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]+))\s*\)|"([^"]*)"|'([^']*)')/gi;
const FONT_EXT_RE = /\.(?:woff2?|ttf|otf|eot)$/i;

function fontFaceRanges(css) {
  const ranges = [];
  for (const m of css.matchAll(/@font-face\s*\{/gi)) {
    const start = m.index ?? 0;
    const open = css.indexOf("{", start);
    let depth = 0;
    let end = css.length;
    for (let i = open; i < css.length; i++) {
      const ch = css[i];
      if (ch === "{") depth++;
      else if (ch === "}") {
        depth--;
        if (depth === 0) {
          end = i;
          break;
        }
      }
    }
    ranges.push([start, end]);
  }
  return ranges;
}

function cssUrlKind(raw, inFontFace) {
  if (inFontFace) return "Font";
  if (/^data:font\//i.test(raw)) return "Font";
  try {
    if (FONT_EXT_RE.test(new URL(raw, "http://kitesurf.local/").pathname)) return "Font";
  } catch {}
  return "Image";
}

function scanCssUrls(css, push) {
  const fontRanges = fontFaceRanges(css);
  const inFontFace = (index) => fontRanges.some(([s, e]) => index >= s && index <= e);
  const importSpans = [];
  for (const m of css.matchAll(CSS_IMPORT_RE)) {
    const index = m.index ?? 0;
    importSpans.push([index, index + m[0].length]);
    push(m[1] ?? m[2] ?? m[3] ?? m[4] ?? m[5] ?? "", "Stylesheet", "no-cors");
  }
  const inImport = (index) => importSpans.some(([s, e]) => index >= s && index <= e);
  for (const m of css.matchAll(CSS_URL_RE)) {
    const index = m.index ?? 0;
    if (inImport(index)) continue;
    const raw = m[1] ?? m[2] ?? m[3] ?? "";
    push(raw, cssUrlKind(raw, inFontFace(index)), "no-cors");
  }
}

function packEngineImageRef(headers) {
  const keyStr = headers?.get?.("x-kitesurf-resource-key");
  if (!keyStr) return null;
  const w = Number(headers.get("x-kitesurf-image-width")) || 0;
  const h = Number(headers.get("x-kitesurf-image-height")) || 0;
  if (w <= 0 || h <= 0) return null;
  try {
    const key = BigInt(keyStr);
    if (key === 0n) return null;
    const buf = new ArrayBuffer(16);
    const dv = new DataView(buf);
    dv.setBigUint64(0, key, true);
    dv.setUint32(8, w >>> 0, true);
    dv.setUint32(12, h >>> 0, true);
    return new Uint8Array(buf);
  } catch {
    return null;
  }
}

function decodeDataUrl(url) {
  if (!/^data:/i.test(url)) return null;
  const comma = url.indexOf(",");
  if (comma < 0) return null;
  const meta = url.slice(5, comma);
  const data = url.slice(comma + 1);
  const contentType = meta.split(";")[0].trim() || "application/octet-stream";
  try {
    const bytes = /;base64(?:;|$)/i.test(meta)
      ? base64ToBytes(data)
      : enc.encode(decodeURIComponent(data));
    return { contentType, bytes };
  } catch {
    return null;
  }
}

function scanSubresources(html, baseUrl) {
  const out = [];
  const seen = new Set();
  const push = (raw, kind, cors) => {
    const value = String(raw ?? "").trim();
    if (!value) return;
    let url;
    if (/^data:/i.test(value)) {
      url = value;
    } else {
      try {
        url = new URL(value, baseUrl).href;
      } catch {
        return;
      }
    }
    if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return;
    const key = `${kind}:${url}:${cors}`;
    if (seen.has(key)) return;
    seen.add(key);
    out.push({ url, kind, cors });
  };
  for (const m of html.matchAll(/<script\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    if (!attrs.has("src")) continue;
    const type = (attrs.get("type") || "").trim().toLowerCase();
    if (type === "module") continue;
    push(attrs.get("src"), "Script", attrs.has("crossorigin") ? "cors" : "no-cors");
  }
  for (const m of html.matchAll(/<link\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    const rel = (attrs.get("rel") || "").toLowerCase().split(/\s+/);
    if (!attrs.has("href")) continue;
    if (rel.includes("stylesheet")) {
      push(attrs.get("href"), "Stylesheet", attrs.has("crossorigin") ? "cors" : "no-cors");
      continue;
    }
    if (!rel.includes("preload")) continue;
    const as = (attrs.get("as") || "").toLowerCase();
    const cors = attrs.has("crossorigin") ? "cors" : "no-cors";
    if (as === "font") push(attrs.get("href"), "Font", cors);
    else if (as === "image") push(attrs.get("href"), "Image", cors);
  }
  for (const m of html.matchAll(/<img\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    if (!attrs.has("src")) continue;
    push(attrs.get("src"), "Image", attrs.has("crossorigin") ? "cors" : "no-cors");
  }
  for (const m of html.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/gi)) {
    scanCssUrls(m[1] || "", push);
  }
  for (const m of html.matchAll(/\bstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) {
    scanCssUrls(m[1] ?? m[2] ?? "", push);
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
  constructor(init, stamp, boot) {
    super();
    const open = init || {};
    const b = boot || {};
    this.upstream = dupStub(open.upstream);
    this.outbound = dupStub(open.outbound);
    this.stamp = stamp || "";
    this.initScripts = Array.isArray(b.initScripts) ? b.initScripts.slice() : [];
    this.userAgent = typeof b.userAgent === "string" ? b.userAgent : "";
    this.referrer = typeof b.referrer === "string" ? b.referrer : "";
    this.pendingConsole = [];
    this.pendingCookieWrites = [];
    this.pendingExceptions = [];
    this.pendingMutations = [];
    this.pendingUpstream = [];
    this.pendingDocumentReopened = false;
    this.pendingPreloads = [];
    this.initialNavigateFlush = false;
    this.imageStates = new Map();
    this.awaitSeq = 0;
    this.settleWaiters = 0;
    this.timerClockAt = Date.now();
    this.cdpDomActive = false;
    this.bufferedSameDocNavs = [];
    this.bufferingNavs = false;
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
    this.uaFontsLoaded = false;
    this.detachedFrames = new Set();
    this.scripts = new Map();
    this.scriptSeq = 0;
    this.cookies = "";
    this.reloadSerial = 0;
    this.closed = false;
  }

  withLock(fn) {
    const run = this.queue.then(fn);
    this.queue = run.then(
      () => {},
      () => {},
    );
    return run;
  }

  call(method, params) {
    if (this.closed) return Promise.reject(new Error("drop-v8: session closed"));
    return this.withLock(() => this.dispatch(method, params || {})).then((result) => {
      if (result && typeof result.__ksDeferred === "function") {
        return result.__ksDeferred();
      }
      return result;
    });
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
        return this.installIframeContent(params);
      case "iframeInstallsSettled":
        return { ok: true };
      case "setFrameBitmap":
        return { ok: false, rc: -1, error: "drop-v8: unsupported" };
      case "clearFrameBitmap":
        return { ok: true };
      case "deliverMessage":
        return { ok: false, error: "drop-v8: unsupported" };
      case "deliverWorkerEvent":
        return this.deliverWorkerEvent(params);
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

  hydrateCdpMutation(mutation) {
    if (!mutation || typeof mutation !== "object") return null;
    if (mutation.kind === "childNodeInserted" || mutation.kind === "childNodeRemoved") {
      let parentChildNodeCount = 0;
      try {
        const parent = this.cdpResult("DOM.describeNode", {
          nodeId: mutation.parentNodeId,
          depth: 0,
        });
        parentChildNodeCount = Number(parent?.node?.childNodeCount) || 0;
      } catch {}
      if (mutation.kind === "childNodeInserted") {
        let node = null;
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
    return mutation;
  }

  drainReply() {
    const documentReopened = this.pendingDocumentReopened;
    this.pendingDocumentReopened = false;
    return {
      console: this.pendingConsole.splice(0),
      cookieWrites: this.pendingCookieWrites.splice(0),
      cdpMutations: this.pendingMutations.splice(0),
      documentReopened,
    };
  }

  ksCall(method, params) {
    const resp = this.wasm.cdp(method, params || {});
    if (!resp || resp.error) return null;
    if (Object.prototype.hasOwnProperty.call(resp, "result")) return resp.result;
    return resp;
  }

  initWasm(vw, vh) {
    this.wasm.init(vw, vh);
    this.inited = true;
    this.ksCall("__ks.enableAsyncFetch", { enabled: true });
    this.installReloadHook();
    this.installDateClock();
    this.installPerformanceClock();
  }

  installDateClock() {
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
  }

  resetDateClock() {
    this.wasm.cdp("Runtime.evaluate", {
      expression: `globalThis.__ksDateBase=${Math.floor(Date.now())};`,
      returnByValue: true,
      awaitPromise: false,
    });
  }

  installReloadHook() {
    this.ksCall("__ks.installBindings", { names: [RELOAD_HOOK_BINDING] });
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

  calibratePerfBurn() {
    const probe = (iters) =>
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

  installPerformanceClock() {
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

  resetPerformanceClock() {
    this.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(){var p=globalThis.performance;` +
        `if(p&&typeof p.now==="function"&&typeof p.now.__ksReset==="function"){` +
        `p.now.__ksReset();}})()`,
      returnByValue: true,
      awaitPromise: false,
    });
  }

  emitUpstream(event, params) {
    this.pendingUpstream.push({ event, params });
  }

  markPaintDirty() {
    this.seq += 1;
    if (this.upstream) {
      try {
        void this.upstream({ event: "kitesurf.paintDirty", params: {} });
      } catch {}
    }
  }

  async sendUpstreamQueue() {
    if (this.pendingUpstream.length === 0) return;
    const items = this.pendingUpstream.splice(0);
    if (!this.upstream) return;
    for (const msg of items) {
      try {
        await this.upstream(msg);
      } catch {}
    }
  }

  absorbHostEvents(events) {
    let count = 0;
    const attachedFrames = [];
    if (events.documentReopened === true) {
      this.pendingDocumentReopened = true;
      this.imageStates.clear();
      count += 1;
    }
    const frameEvents = Array.isArray(events.frameEvents) ? events.frameEvents : [];
    for (const frameEvent of frameEvents) {
      if (!frameEvent || typeof frameEvent !== "object") continue;
      const frameId = typeof frameEvent.frameId === "string" ? frameEvent.frameId : "";
      if (!frameId) continue;
      if (frameEvent.kind === "detached") {
        this.detachedFrames.add(frameId);
        this.emitUpstream("kitesurf.frameDetached", { frameId });
        count += 1;
        continue;
      }
      if (frameEvent.kind !== "attached") continue;
      if (this.initialNavigateFlush && frameEvent.fromDocument === true) {
        count += 1;
        continue;
      }
      const url =
        typeof frameEvent.url === "string" && frameEvent.url ? frameEvent.url : "about:blank";
      const ownerBackendNodeId =
        typeof frameEvent.ownerBackendNodeId === "number" ? frameEvent.ownerBackendNodeId : -1;
      const params = {
        frameId,
        ownerBackendNodeId,
        url,
        name: typeof frameEvent.name === "string" ? frameEvent.name : "",
        id: typeof frameEvent.id === "string" ? frameEvent.id : "",
        sandbox: typeof frameEvent.sandbox === "string" ? frameEvent.sandbox : null,
      };
      if (typeof frameEvent.loading === "string") params.loading = frameEvent.loading;
      this.emitUpstream("kitesurf.frameAttached", params);
      attachedFrames.push(frameEvent);
      count += 1;
    }
    const consoleList = Array.isArray(events.console) ? events.console : [];
    for (const entry of consoleList) {
      const text = String(entry?.text ?? "");
      const rawLevel = typeof entry?.level === "string" && entry.level ? entry.level : "log";
      const level = rawLevel === "warn" ? "warning" : rawLevel;
      this.pendingConsole.push({
        level,
        args: [
          {
            ok: true,
            type: "string",
            valueJson: JSON.stringify(text),
            description: text,
            serializationError: null,
          },
        ],
        timestamp: Date.now(),
      });
      count += 1;
    }
    const writes = Array.isArray(events.cookieWrites) ? events.cookieWrites : [];
    for (const write of writes) {
      if (typeof write !== "string") continue;
      this.pendingCookieWrites.push(write);
      count += 1;
    }
    const storageEvents = Array.isArray(events.storageEvents) ? events.storageEvents : [];
    for (const storageEvent of storageEvents) {
      if (!storageEvent || typeof storageEvent !== "object") continue;
      const ops = Array.isArray(storageEvent.ops) ? storageEvent.ops : [];
      const seq = typeof storageEvent.seq === "number" ? storageEvent.seq : 0;
      const event =
        storageEvent.area === "session" ? "kitesurf.sessionStorage" : "kitesurf.localStorage";
      this.emitUpstream(event, { ops, seq });
      count += 1;
    }
    const rawBindings = Array.isArray(events.bindings) ? events.bindings : [];
    const bindings = [];
    let reload = false;
    for (const item of rawBindings) {
      if (item?.name === RELOAD_HOOK_BINDING) {
        reload = true;
        count += 1;
        continue;
      }
      bindings.push(item);
      count += 1;
    }
    const navs = Array.isArray(events.sameDocumentNavigations)
      ? events.sameDocumentNavigations
      : [];
    for (const nav of navs) {
      if (!nav || typeof nav !== "object") continue;
      if (this.bufferingNavs) {
        this.bufferedSameDocNavs.push(nav);
      } else {
        this.emitUpstream("kitesurf.navigatedWithinDocument", nav);
      }
      count += 1;
    }
    const traversals = Array.isArray(events.historyTraversals) ? events.historyTraversals : [];
    for (const delta of traversals) {
      if (typeof delta !== "number") continue;
      this.emitUpstream("kitesurf.traverseHistory", { delta });
      count += 1;
    }
    const exceptions = Array.isArray(events.exceptions) ? events.exceptions : [];
    for (const ex of exceptions) {
      const rawMessage = String(ex?.message ?? "Uncaught");
      const parsed = parseWaveWindException(rawMessage);
      const explicitStack = typeof ex?.stack === "string" ? ex.stack : "";
      const explicitClass = typeof ex?.className === "string" ? ex.className : "";
      const entry = {
        timestamp: Date.now(),
        text: "Uncaught",
        scriptId: "",
        url: typeof ex?.url === "string" && ex.url ? ex.url : this.url,
        className: parsed.className || explicitClass || "Error",
        message: parsed.message || rawMessage || "Uncaught",
        stack: explicitStack || parsed.stack || "",
      };
      this.pendingExceptions.push(entry);
      count += 1;
    }
    if (exceptions.length > 0 && !this.bufferingNavs) {
      this.emitUpstream("kitesurf.exceptionsPending", {});
    }
    return { bindings, count, reload, attachedFrames };
  }

  async deliverPendingFetch(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    const method = typeof item?.method === "string" && item.method ? item.method : "GET";
    const reqHeaders = [];
    const rawHeaders = Array.isArray(item?.headers) ? item.headers : [];
    for (const pair of rawHeaders) {
      if (Array.isArray(pair) && pair.length >= 2) {
        reqHeaders.push([String(pair[0]), String(pair[1])]);
      }
    }
    const redirectMode = (getHeader(reqHeaders, "x-kitesurf-redirect") || "follow").toLowerCase();
    setHeader(reqHeaders, "x-kitesurf-redirect", null);
    if (!reqHeaders.some(([name]) => name.toLowerCase() === "x-kitesurf-resource-type")) {
      reqHeaders.push(["x-kitesurf-resource-type", "Fetch"]);
    }
    let bodyBytes = null;
    if (item?.bodyBase64 && method !== "GET" && method !== "HEAD") {
      const decoded = base64ToBytes(String(item.bodyBase64));
      if (decoded.byteLength > 0) bodyBytes = decoded;
    }
    try {
      const initial = await sendOutbound(this, url, method, reqHeaders, bodyBuffer(bodyBytes));
      if (!initial) throw new TypeError("Failed to fetch");
      const followed = await followRedirects(
        this,
        initial,
        url,
        method,
        reqHeaders,
        bodyBytes,
        redirectMode,
      );
      const response = followed.response;
      const respHeaders = [];
      if (response?.headers && typeof response.headers.forEach === "function") {
        response.headers.forEach((value, key) => {
          const name = String(key);
          if (name.toLowerCase().startsWith("x-kitesurf-")) return;
          respHeaders.push([name, String(value)]);
        });
      }
      const buffer = await response.arrayBuffer();
      this.ksCall("__ks.deliverFetch", {
        id,
        ok: true,
        status: Number(response.status) || 0,
        statusText: String(response.statusText || ""),
        url: followed.url,
        headers: respHeaders,
        bodyBase64: bytesToBase64(new Uint8Array(buffer)),
        error: null,
      });
    } catch (err) {
      this.ksCall("__ks.deliverFetch", {
        id,
        ok: false,
        status: 0,
        statusText: "",
        url,
        headers: [],
        bodyBase64: "",
        error: errorMessage(err),
      });
    }
  }

  async deliverPendingXhr(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    const method = typeof item?.method === "string" && item.method ? item.method : "GET";
    const reqHeaders = [];
    const rawHeaders = Array.isArray(item?.headers) ? item.headers : [];
    for (const pair of rawHeaders) {
      if (Array.isArray(pair) && pair.length >= 2) {
        reqHeaders.push([String(pair[0]), String(pair[1])]);
      }
    }
    setHeader(reqHeaders, "x-kitesurf-redirect", null);
    if (!reqHeaders.some(([name]) => name.toLowerCase() === "x-kitesurf-resource-type")) {
      reqHeaders.push(["x-kitesurf-resource-type", "XHR"]);
    }
    let bodyBytes = null;
    if (item?.bodyBase64 && method !== "GET" && method !== "HEAD") {
      const decoded = base64ToBytes(String(item.bodyBase64));
      if (decoded.byteLength > 0) bodyBytes = decoded;
    }
    try {
      const initial = await sendOutbound(this, url, method, reqHeaders, bodyBuffer(bodyBytes));
      if (!initial) throw new TypeError("Failed to fetch");
      const followed = await followRedirects(
        this,
        initial,
        url,
        method,
        reqHeaders,
        bodyBytes,
        "follow",
      );
      const response = followed.response;
      const respHeaders = [];
      if (response?.headers && typeof response.headers.forEach === "function") {
        response.headers.forEach((value, key) => {
          const name = String(key);
          if (name.toLowerCase().startsWith("x-kitesurf-")) return;
          respHeaders.push([name, String(value)]);
        });
      }
      const buffer = await response.arrayBuffer();
      respHeaders.push(["x-kitesurf-final-url", followed.url]);
      this.ksCall("__ks.deliverXhr", {
        id,
        ok: true,
        status: Number(response.status) || 0,
        statusText: String(response.statusText || ""),
        url: followed.url,
        headers: respHeaders,
        bodyBase64: bytesToBase64(new Uint8Array(buffer)),
        error: null,
      });
    } catch (err) {
      this.ksCall("__ks.deliverXhr", {
        id,
        ok: false,
        status: 0,
        statusText: "",
        url,
        headers: [],
        bodyBase64: "",
        error: errorMessage(err),
      });
    }
  }

  async deliverPendingScriptLoad(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    const headers = [
      ["x-kitesurf-resource-type", "Script"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["x-kitesurf-script-cors", "no-cors"],
    ];
    try {
      const response = this.outbound
        ? await this.outbound({ url, method: "GET", headers, body: null })
        : await fetch(url, { headers });
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        this.ksCall("__ks.deliverScriptLoad", {
          id,
          ok: false,
          source: "",
          error: `Failed to load script at ${url}`,
        });
        return;
      }
      const text = await response.text();
      this.ksCall("__ks.deliverScriptLoad", {
        id,
        ok: true,
        source: typeof text === "string" ? text : "",
        error: null,
      });
    } catch (err) {
      this.ksCall("__ks.deliverScriptLoad", {
        id,
        ok: false,
        source: "",
        error: errorMessage(err),
      });
    }
  }

  async deliverPendingStyleLoad(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    const headers = [
      ["x-kitesurf-resource-type", "Stylesheet"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["x-kitesurf-stylesheet-cors", "no-cors"],
      ["x-kitesurf-credentials", "same-origin"],
    ];
    try {
      const response = this.outbound
        ? await this.outbound({ url, method: "GET", headers, body: null })
        : await fetch(url, { headers });
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        this.ksCall("__ks.deliverStyleLoad", {
          id,
          ok: false,
          css: "",
          url,
          error: `Failed to load style at ${url}`,
        });
        return;
      }
      const text = await response.text();
      this.ksCall("__ks.deliverStyleLoad", {
        id,
        ok: true,
        css: typeof text === "string" ? text : "",
        url,
        error: null,
      });
    } catch (err) {
      this.ksCall("__ks.deliverStyleLoad", {
        id,
        ok: false,
        css: "",
        url,
        error: errorMessage(err),
      });
    }
  }

  async deliverWorkerEvents(events) {
    for (const ev of events) {
      if (!ev || typeof ev !== "object") continue;
      const workerId = Number(ev.workerId) || 0;
      if (!workerId) continue;
      if (ev.kind === "create") {
        const url = typeof ev.url === "string" ? ev.url : "";
        let source = "";
        try {
          const headers = [["x-kitesurf-resource-type", "Script"]];
          const response = this.outbound
            ? await this.outbound({ url, method: "GET", headers, body: null })
            : await fetch(url, { headers });
          if (response?.ok !== false) source = await response.text();
        } catch {}
        try {
          await this.upstream?.({
            event: "kitesurf.workerCreate",
            params: {
              workerId,
              url,
              name: "",
              source,
              importBase: url,
              imports: [],
              navigator: {
                userAgent: this.userAgent || "",
                language: "en-US",
                languages: ["en-US"],
                platform: "",
              },
            },
          });
        } catch {}
      } else if (ev.kind === "postMessage") {
        let data = null;
        if (typeof ev.dataJson === "string") {
          try {
            data = JSON.parse(ev.dataJson);
          } catch {
            data = null;
          }
        }
        try {
          await this.upstream?.({
            event: "kitesurf.workerPostMessage",
            params: { workerId, data },
          });
        } catch {}
      } else if (ev.kind === "terminate") {
        try {
          await this.upstream?.({
            event: "kitesurf.workerTerminate",
            params: { workerId },
          });
        } catch {}
      }
    }
  }

  async flushHostEvents({ pumpAsync = false, maxTimerWaitMs = 2000 } = {}) {
    let busy = false;
    let firedTotal = 0;
    let remainingMs = maxTimerWaitMs;
    let nextTimerMs = null;
    for (let round = 0; round < 32; round++) {
      const events = this.ksCall("__ks.drainHostEvents", {});
      if (!events || typeof events !== "object") break;
      const absorbed = this.absorbHostEvents(events);
      if (absorbed.count > 0) busy = true;
      await this.sendUpstreamQueue();
      for (const item of absorbed.bindings) {
        const name = typeof item?.name === "string" ? item.name : "";
        if (!name) continue;
        const payload =
          typeof item?.payload === "string" ? item.payload : String(item?.payload ?? "");
        try {
          void Promise.resolve(
            this.upstream?.({ event: "kitesurf.bindingCalled", params: { name, payload } }),
          ).catch(() => {});
        } catch {}
      }
      if (absorbed.reload) {
        this.reloadSerial += 1;
        this.emitUpstream("kitesurf.navigatedWithinDocument", {
          url: this.url,
          previousUrl: this.url,
          navigationType: "other",
          kind: "navigate",
          historyHandling: "reload",
        });
        await this.sendUpstreamQueue();
      }
      if (absorbed.attachedFrames.length > 0) {
        busy = true;
        for (const frame of absorbed.attachedFrames) {
          await this.installAttachedFrame(frame);
        }
        await this.sendUpstreamQueue();
      }
      const pending = Array.isArray(events.pendingFetches) ? events.pendingFetches : [];
      if (pending.length > 0) {
        busy = true;
        await Promise.all(pending.map((item) => this.deliverPendingFetch(item)));
        continue;
      }
      const pendingXhrs = Array.isArray(events.pendingXhrs) ? events.pendingXhrs : [];
      if (pendingXhrs.length > 0) {
        busy = true;
        await Promise.all(pendingXhrs.map((item) => this.deliverPendingXhr(item)));
        continue;
      }
      const pendingScriptLoads = Array.isArray(events.pendingScriptLoads)
        ? events.pendingScriptLoads
        : [];
      const pendingStyleLoads = Array.isArray(events.pendingStyleLoads)
        ? events.pendingStyleLoads
        : [];
      if (pendingScriptLoads.length > 0 || pendingStyleLoads.length > 0) {
        busy = true;
        await Promise.all([
          ...pendingScriptLoads.map((item) => this.deliverPendingScriptLoad(item)),
          ...pendingStyleLoads.map((item) => this.deliverPendingStyleLoad(item)),
        ]);
        continue;
      }
      const workerEvents = Array.isArray(events.workerEvents) ? events.workerEvents : [];
      if (workerEvents.length > 0) {
        busy = true;
        await this.deliverWorkerEvents(workerEvents);
        continue;
      }
      if (this.cdpDomActive) {
        const drained = this.ksCall("__ks.drainMutations", {});
        const mutations = Array.isArray(drained?.mutations) ? drained.mutations : [];
        if (mutations.length > 0) {
          for (const mutation of mutations) {
            const hydrated = this.hydrateCdpMutation(mutation);
            if (hydrated) this.pendingMutations.push(hydrated);
          }
          busy = true;
          continue;
        }
      }
      nextTimerMs = typeof events.nextTimerMs === "number" ? events.nextTimerMs : null;
      if (!pumpAsync || nextTimerMs === null || nextTimerMs > maxTimerWaitMs) break;
      const waitMs = Math.max(nextTimerMs, 0);
      if (waitMs > remainingMs) break;
      const delay = Math.min(waitMs, 50);
      await new Promise((resolve) => setTimeout(resolve, delay));
      const pumped = this.ksCall("__ks.pumpTimers", { advanceMs: waitMs }) || {};
      remainingMs -= waitMs;
      const fired = typeof pumped.fired === "number" ? pumped.fired : 0;
      if (fired <= 0) break;
      firedTotal += fired;
      busy = true;
    }
    return { busy, fired: firedTotal, nextTimerMs };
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
    if (typeof source.unserializableValue === "string") {
      out.unserializableValue = source.unserializableValue;
    }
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
    if (!sub || !sub.url) return;
    if (this.preloaded.has(sub.url)) return;
    this.preloaded.add(sub.url);
    if (/^data:/i.test(sub.url)) {
      const decoded = decodeDataUrl(sub.url);
      if (decoded && decoded.bytes.byteLength > 0) {
        this.wasm.preload(sub.url, 200, decoded.contentType, decoded.bytes);
      }
      return;
    }
    try {
      const headers = [
        ["x-kitesurf-resource-type", sub.kind],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-credentials", "same-origin"],
      ];
      if (sub.kind === "Stylesheet") {
        headers.push(["x-kitesurf-stylesheet-cors", sub.cors || "no-cors"]);
      } else if (sub.kind === "Script") {
        headers.push(["x-kitesurf-script-cors", sub.cors || "no-cors"]);
      } else {
        headers.push(["x-kitesurf-allow-cross-origin", "1"]);
        headers.push([
          sub.kind === "Font" ? "x-kitesurf-font-cors" : "x-kitesurf-image-cors",
          sub.cors || "no-cors",
        ]);
      }
      const response = this.outbound
        ? await this.outbound({ url: sub.url, method: "GET", headers, body: null })
        : await fetch(sub.url, { headers });
      if (!response) return;
      if (response.ok === false) {
        try {
          await response.body?.cancel();
        } catch {}
        return;
      }
      const fallbackTypes = {
        Stylesheet: "text/css",
        Script: "text/javascript",
        Image: "application/octet-stream",
        Font: "font/woff2",
      };
      const fallbackType = fallbackTypes[sub.kind] || "application/octet-stream";
      const engineRef = sub.kind === "Image" ? packEngineImageRef(response.headers) : null;
      if (engineRef) {
        try {
          await response.body?.cancel?.();
        } catch {}
        this.wasm.preload(sub.url, 200, "application/x-kitesurf-engine-image", engineRef);
        if (this.pageLoaded) this.markPaintDirty();
        return;
      }
      const contentType = response.headers?.get?.("content-type") || fallbackType;
      let body = new Uint8Array(await response.arrayBuffer());
      if (
        sub.kind === "Stylesheet" &&
        body.byteLength >= 2 &&
        body[0] === 0x1f &&
        body[1] === 0x8b &&
        typeof DecompressionStream === "function"
      ) {
        try {
          const ds = new DecompressionStream("gzip");
          const stream = new Blob([body]).stream().pipeThrough(ds);
          body = new Uint8Array(await new Response(stream).arrayBuffer());
        } catch {}
      }
      this.wasm.preload(sub.url, response.status || 200, contentType, body);
      if (this.pageLoaded && body.byteLength > 0 && sub.kind !== "Stylesheet") {
        this.markPaintDirty();
      }
      if (sub.kind === "Stylesheet" && body.byteLength > 0) {
        const cssText = dec.decode(body);
        if (this.pageLoaded) {
          try {
            this.ksCall("__ks.addStyleSheet", { css: cssText, href: sub.url });
          } catch {
            try {
              this.wasm.cdp("Runtime.evaluate", {
                expression: `(function(c){var s=document.createElement('style');s.textContent=c;(document.head||document.documentElement).appendChild(s);})(${JSON.stringify(cssText)})`,
                returnByValue: true,
                awaitPromise: false,
              });
            } catch {}
          }
          this.markPaintDirty();
        }
        const extra = [];
        const seenExtra = new Set();
        scanCssUrls(cssText, (raw, kind, cors) => {
          const value = String(raw ?? "").trim();
          if (!value) return;
          let url;
          if (/^data:/i.test(value)) {
            url = value;
          } else {
            try {
              url = new URL(value, sub.url).href;
            } catch {
              return;
            }
          }
          if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return;
          const key = `${kind}:${url}:${cors}`;
          if (seenExtra.has(key)) return;
          seenExtra.add(key);
          extra.push({ url, kind, cors });
        });
        if (extra.length > 0) {
          await Promise.all(extra.map((child) => this.preloadSubresource(child)));
        }
      }
    } catch {}
  }

  async fetchFontBytes(url) {
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Font"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
      ];
      const response = this.outbound
        ? await this.outbound({ url, method: "GET", headers, body: null })
        : await fetch(url, { headers });
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return null;
      }
      const contentType = response.headers?.get?.("content-type") || "font/woff2";
      const bytes = new Uint8Array(await response.arrayBuffer());
      if (bytes.byteLength === 0) return null;
      this.wasm.preload(url, response.status || 200, contentType, bytes);
      return bytes;
    } catch {
      return null;
    }
  }

  async fetchModuleSource(url) {
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Script"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
        ["x-kitesurf-script-cors", "no-cors"],
      ];
      const response = this.outbound
        ? await this.outbound({ url, method: "GET", headers, body: null })
        : await fetch(url, { headers });
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return null;
      }
      const text = await response.text();
      return typeof text === "string" ? text : "";
    } catch {
      return null;
    }
  }

  async prepareModuleScripts(html, docUrl) {
    const extracted = extractModuleScripts(html);
    if (!extracted || extracted.scripts.length === 0) return html;
    const entries = [];
    for (let i = 0; i < extracted.scripts.length; i++) {
      const script = extracted.scripts[i];
      let url;
      let source;
      if (script.src) {
        try {
          url = new URL(script.src, docUrl).href;
        } catch {
          continue;
        }
        source = await this.fetchModuleSource(url);
        if (source === null) continue;
      } else {
        url = String(docUrl).split("#")[0] + "#ks-module-" + i;
        source = script.inline;
      }
      entries.push({ url, source });
    }
    if (entries.length === 0) return extracted.html;
    const defs = new Map();
    const collect = async (url, source) => {
      if (defs.has(url)) return;
      defs.set(url, source);
      for (const spec of moduleImportSpecifiers(source)) {
        const dep = resolveModuleSpecifier(spec, url);
        if (defs.has(dep)) continue;
        const depSource = await this.fetchModuleSource(dep);
        if (depSource === null) {
          defs.set(dep, "");
          continue;
        }
        await collect(dep, depSource);
      }
    };
    for (const entry of entries) await collect(entry.url, entry.source);
    const bundle = buildModuleBundle(entries, defs);
    const safe = bundle.replace(/<\/script/gi, "<\\/script");
    return insertScriptBeforeBodyClose(extracted.html, `<script>${safe}</script>`);
  }

  async loadPendingImages() {
    let rootId = 0;
    try {
      const doc = this.wasm.cdp("DOM.getDocument", { depth: 0 });
      rootId = doc?.result?.root?.nodeId ?? 0;
    } catch {}
    if (!rootId) return false;
    let ids = [];
    try {
      const found = this.wasm.cdp("DOM.querySelectorAll", {
        nodeId: rootId,
        selector: "img",
      });
      ids = Array.isArray(found?.result?.nodeIds) ? found.result.nodeIds : [];
    } catch {
      return false;
    }
    let changed = false;
    const loaded = [];
    for (const nodeId of ids) {
      let attrs = [];
      try {
        const result = this.wasm.cdp("DOM.getAttributes", { nodeId });
        attrs = Array.isArray(result?.result?.attributes) ? result.result.attributes : [];
      } catch {
        continue;
      }
      let src = "";
      let loading = "";
      for (let i = 0; i + 1 < attrs.length; i += 2) {
        const name = String(attrs[i]).toLowerCase();
        if (name === "src") src = String(attrs[i + 1]);
        else if (name === "loading") loading = String(attrs[i + 1]);
      }
      if (!src.trim()) continue;
      if (loading.trim().toLowerCase() === "lazy") continue;
      let url;
      try {
        url = new URL(src.trim(), this.url).href;
      } catch {
        continue;
      }
      if (!/^(https?|data):/i.test(url)) continue;
      if (this.imageStates.get(nodeId) === url) continue;
      this.imageStates.set(nodeId, url);
      if (this.preloaded.has(url)) {
        loaded.push(nodeId);
        changed = true;
        continue;
      }
      if (/^data:/i.test(url)) {
        const decoded = decodeDataUrl(url);
        if (decoded) this.wasm.preload(url, 200, decoded.contentType, decoded.bytes);
        this.preloaded.add(url);
        loaded.push(nodeId);
        changed = true;
        continue;
      }
      try {
        const headers = [
          ["x-kitesurf-resource-type", "Image"],
          ["x-kitesurf-initiator", "parser"],
          ["x-kitesurf-allow-cross-origin", "1"],
          ["x-kitesurf-image-cors", "no-cors"],
        ];
        const response = this.outbound
          ? await this.outbound({ url, method: "GET", headers, body: null })
          : await fetch(url, { headers });
        if (!response || response.ok === false) {
          try {
            await response?.body?.cancel?.();
          } catch {}
          this.dispatchLoadEventForNode(nodeId, "error");
          changed = true;
          continue;
        }
        const engineRef = packEngineImageRef(response.headers);
        if (engineRef) {
          try {
            await response.body?.cancel?.();
          } catch {}
          this.wasm.preload(url, 200, "application/x-kitesurf-engine-image", engineRef);
        } else {
          const contentType = response.headers?.get?.("content-type") || "application/octet-stream";
          const bytes = new Uint8Array(await response.arrayBuffer());
          this.wasm.preload(url, response.status || 200, contentType, bytes);
        }
        this.preloaded.add(url);
        loaded.push(nodeId);
        changed = true;
      } catch {
        this.dispatchLoadEventForNode(nodeId, "error");
        changed = true;
      }
    }
    if (changed) {
      try {
        this.ksCall("__ks.recordScene", {});
      } catch {}
      for (const nodeId of loaded) this.dispatchLoadEventForNode(nodeId, "load");
    }
    return changed;
  }

  async ensureUaFonts() {
    if (this.uaFontsLoaded) return;
    this.uaFontsLoaded = true;
    const faces = [
      ["/fonts/NotoSans.shaping.otf", "/fonts/NotoSans.ttf"],
      ["/fonts/NotoSans-Italic.shaping.otf", "/fonts/NotoSans-Italic.ttf"],
      ["/fonts/NotoSerif.shaping.otf", "/fonts/NotoSerif.ttf"],
      ["/fonts/NotoSansMono.shaping.otf", "/fonts/NotoSansMono.ttf"],
      ["/fonts/NotoSansSymbols.shaping.otf", "/fonts/NotoSansSymbols.ttf"],
      ["/fonts/NotoSansSymbols2.shaping.otf", "/fonts/NotoSansSymbols2.ttf"],
    ];
    await Promise.all(
      faces.map(async ([shapingPath, rasterPath]) => {
        try {
          const resp = await fetch(`http://kitesurf-fonts${shapingPath}`);
          if (!resp || resp.ok === false) {
            try {
              await resp?.body?.cancel?.();
            } catch {}
            return;
          }
          const bytes = new Uint8Array(await resp.arrayBuffer());
          if (bytes.byteLength > 0) {
            this.wasm.preload(`https://kitesurf-fonts${rasterPath}`, 200, "font/otf", bytes);
          }
        } catch {}
      }),
    );
  }

  async navigate(html, url, opts) {
    const o = opts || {};
    const htmlText = typeof html === "string" ? html : dec.decode(html?.utf8 ?? new Uint8Array(0));
    const docUrl = typeof url === "string" && url ? url : "about:blank";
    const vw = typeof o.viewportWidth === "number" ? o.viewportWidth : this.viewportWidth;
    const vh = typeof o.viewportHeight === "number" ? o.viewportHeight : this.viewportHeight;
    if (this.inited) {
      await this.flushHostEvents({ pumpAsync: false });
    }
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
    this.scriptExecutionDisabled = o.scriptExecutionDisabled === true || this.scriptExecutionDisabled;
    this.cookies = typeof o.cookies === "string" ? o.cookies : this.cookies;
    this.ksCall("__ks.syncCookies", { cookies: this.cookies });
    const initParams = { scripts: this.initScripts.slice() };
    if (this.userAgent) initParams.userAgent = this.userAgent;
    if (this.referrer) initParams.referrer = this.referrer;
    if (o.history && typeof o.history === "object") initParams.history = o.history;
    this.ksCall("__ks.setInitScripts", initParams);
    if (Array.isArray(o.localStorage)) {
      this.ksCall("__ks.webStorage", { op: "seed", area: "local", entries: o.localStorage });
    }
    if (Array.isArray(o.sessionStorage)) {
      this.ksCall("__ks.webStorage", { op: "seed", area: "session", entries: o.sessionStorage });
    }
    if (Array.isArray(o.bindingNames) && o.bindingNames.length > 0) {
      const names = o.bindingNames.filter((name) => typeof name === "string" && name);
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
    this.preloaded.clear();
    this.pendingPreloads = [];
    this.imageStates.clear();
    this.pageLoaded = false;
    if (/^https?:/i.test(docUrl)) {
      this.wasm.preload(docUrl, 200, "text/html; charset=utf-8", enc.encode(htmlText));
    }
    const effectiveHtml = await this.prepareModuleScripts(htmlText, docUrl);
    const subs = scanSubresources(effectiveHtml, docUrl);
    const critical = [];
    const deferred = [];
    for (const sub of subs) {
      const task = this.preloadSubresource(sub);
      if (sub.kind === "Script") critical.push(task);
      else deferred.push(task);
    }
    await Promise.all(critical);
    if (deferred.length > 0) {
      await Promise.race([
        Promise.allSettled(deferred),
        new Promise((resolve) => setTimeout(resolve, 500)),
      ]);
    }
    this.pendingPreloads = deferred;
    this.bufferingNavs = true;
    this.bufferedSameDocNavs = [];
    this.detachedFrames.clear();
    this.pendingDocumentReopened = false;
    const metrics = this.wasm.loadPage(
      docUrl,
      effectiveHtml,
      !this.scriptExecutionDisabled,
      true,
    );
    this.pageLoaded = true;
    this.wasm.cdp("Runtime.evaluate", {
      expression:
        `(function(){try{var ev;try{ev=new PageTransitionEvent("pageshow",{persisted:false});}` +
        `catch(e){ev=new Event("pageshow");}window.dispatchEvent(ev);}catch(e){}})()`,
      returnByValue: true,
      awaitPromise: false,
    });
    this.initialNavigateFlush = true;
    try {
      await this.flushHostEvents({ pumpAsync: false });
    } finally {
      this.initialNavigateFlush = false;
    }
    this.resetDateClock();
    this.resetPerformanceClock();
    this.bufferingNavs = false;
    const sameDocumentNavigations = this.bufferedSameDocNavs.splice(0);
    this.url = docUrl;
    this.title = metrics.title || "";
    this.scrollX = 0;
    this.scrollY = 0;
    this.seq += 1;
    const doc = this.wasm.cdp("DOM.getDocument", { depth: 0 });
    const documentNodeId = doc?.result?.root?.nodeId ?? 0;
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

  async awaitLoad() {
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

  async unload() {
    await this.flushHostEvents({ pumpAsync: false });
    return {
      ok: true,
      ...this.drainReply(),
      exceptions: this.pendingExceptions.splice(0),
      history: [],
    };
  }

  async drainConsole() {
    await this.flushHostEvents({ pumpAsync: false });
    return { ...this.drainReply(), exceptions: this.pendingExceptions.splice(0) };
  }

  syncCookies(cookies) {
    this.cookies = typeof cookies === "string" ? cookies : "";
    this.ksCall("__ks.syncCookies", { cookies: this.cookies });
    return { ok: true };
  }

  installBindings(names) {
    const list = Array.isArray(names)
      ? names.filter((name) => typeof name === "string" && name)
      : [];
    if (list.length > 0) this.ksCall("__ks.installBindings", { names: list });
    return { ok: true };
  }

  dispatchLoadEventForNode(nodeId, eventType = "load") {
    if (typeof nodeId !== "number" || nodeId <= 0) return;
    try {
      const resolved = this.wasm.cdp("DOM.resolveNode", { nodeId });
      const objectId = resolved?.result?.object?.objectId;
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

  async installIframeContent(params) {
    const p = params || {};
    const out = this.ksCall("__ks.installIframeContent", p);
    if (out && out.ok !== false) this.dispatchLoadEventForNode(p.ownerBackendNodeId);
    await this.flushHostEvents({ pumpAsync: false });
    return { ok: Boolean(out && out.ok !== false) };
  }

  async fetchFrameDocument(url) {
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Document"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
        ["sec-fetch-dest", "iframe"],
        ["sec-fetch-mode", "navigate"],
        ["sec-fetch-site", "same-origin"],
      ];
      const response = this.outbound
        ? await this.outbound({ url, method: "GET", headers, body: null })
        : await fetch(url, { headers });
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return { url, html: "" };
      }
      const finalUrl = typeof response.url === "string" && response.url ? response.url : url;
      const html = await response.text();
      return { url: finalUrl, html: typeof html === "string" ? html : "" };
    } catch {
      return { url, html: "" };
    }
  }

  async installAttachedFrame(frame) {
    const frameId = typeof frame.frameId === "string" ? frame.frameId : "";
    const ownerBackendNodeId =
      typeof frame.ownerBackendNodeId === "number" ? frame.ownerBackendNodeId : -1;
    if (!frameId || ownerBackendNodeId <= 0) return;
    if (this.closed || this.detachedFrames.has(frameId)) return;
    const initialUrl =
      typeof frame.url === "string" && frame.url ? frame.url : "about:blank";
    const srcdoc = typeof frame.srcdoc === "string" ? frame.srcdoc : null;
    const documentUrl =
      typeof frame.documentUrl === "string" && frame.documentUrl ? frame.documentUrl : this.url;
    const sandbox = typeof frame.sandbox === "string" ? frame.sandbox : null;
    let html = "";
    let finalUrl = initialUrl;
    let crossOrigin = false;
    try {
      if (srcdoc !== null || initialUrl === "about:srcdoc") {
        html = srcdoc ?? "";
        finalUrl = "about:srcdoc";
      } else if (initialUrl && initialUrl !== "about:blank") {
        crossOrigin = isCrossOriginUrl(initialUrl, documentUrl);
        if (!crossOrigin) {
          const fetched = await this.fetchFrameDocument(initialUrl);
          finalUrl = fetched.url;
          html = fetched.html;
        }
      }
    } catch {}
    if (this.closed || this.detachedFrames.has(frameId)) return;
    const baseUrl = finalUrl === "about:srcdoc" ? documentUrl : finalUrl;
    const out = this.ksCall("__ks.installIframeContent", {
      frameId,
      ownerBackendNodeId,
      html,
      url: finalUrl,
      baseUrl,
      crossOrigin,
      failed: false,
      sandbox,
    });
    if (!out || out.ok === false) return;
    if (this.closed || this.detachedFrames.has(frameId)) return;
    this.emitUpstream("kitesurf.frameNavigated", { frameId, url: finalUrl, sandbox });
    this.emitUpstream("kitesurf.frameLifecycle", { frameId, name: "DOMContentLoaded" });
    this.emitUpstream("kitesurf.frameLifecycle", { frameId, name: "load" });
    this.emitUpstream("kitesurf.frameStoppedLoading", { frameId });
    await this.sendUpstreamQueue();
    if (this.closed || this.detachedFrames.has(frameId)) return;
    this.dispatchLoadEventForNode(ownerBackendNodeId);
  }

  async deliverWorkerEvent(params) {
    const p = params || {};
    const workerId = Number(p.workerId) || 0;
    const kind =
      typeof p.type === "string" ? p.type : typeof p.kind === "string" ? p.kind : "";
    const payload = { workerId, kind };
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

  async webStorage(params) {
    const p = params || {};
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

  async evaluate(expression, opts) {
    const o = opts || {};
    const params = { expression: String(expression ?? "") };
    if (typeof o.frameId === "string" && o.frameId) params.frameId = o.frameId;
    return this.runRuntimeCall("Runtime.evaluate", params, opts);
  }

  async callFunctionOn(functionDeclaration, argSpecs, opts) {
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
    };
    if (o.thisObjectId) params.objectId = this.fromWireObjectId(o.thisObjectId);
    if (typeof o.frameId === "string" && o.frameId) params.frameId = o.frameId;
    return this.runRuntimeCall("Runtime.callFunctionOn", params, o);
  }

  async runRuntimeCall(method, baseParams, opts) {
    const o = opts || {};
    const wantValue = o.returnByValue === true;
    const reloadMark = this.reloadSerial;
    const frameId = typeof o.frameId === "string" && o.frameId ? o.frameId : "";
    if (o.awaitPromise !== true) {
      const response = this.wasm.cdp(method, {
        ...baseParams,
        returnByValue: wantValue,
        awaitPromise: false,
      });
      await this.flushHostEvents({ pumpAsync: false });
      return this.adaptEval(response);
    }
    const response = this.wasm.cdp(method, {
      ...baseParams,
      returnByValue: false,
      awaitPromise: false,
    });
    await this.flushHostEvents({ pumpAsync: false });
    if (!response || response.error || response.result?.exceptionDetails) {
      return this.adaptEval(response);
    }
    const remote = response.result?.result || {};
    if (remote.subtype === "promise" && typeof remote.objectId === "string") {
      const objectId = remote.objectId;
      return {
        __ksDeferred: () => this.settlePromise(objectId, wantValue, reloadMark, frameId),
      };
    }
    if (!wantValue || !remote.objectId) return this.adaptEval(response);
    const converted = this.wasm.cdp("Runtime.callFunctionOn", {
      functionDeclaration: "function () { return this; }",
      objectId: remote.objectId,
      returnByValue: true,
      awaitPromise: false,
    });
    await this.flushHostEvents({ pumpAsync: false });
    return this.adaptEval(converted);
  }

  beginSettleWait() {
    if (this.settleWaiters === 0) this.timerClockAt = Date.now();
    this.settleWaiters += 1;
  }

  endSettleWait() {
    this.settleWaiters = Math.max(0, this.settleWaiters - 1);
  }

  frameAlive(frameId) {
    if (!frameId) return true;
    if (this.detachedFrames.has(frameId)) return false;
    const tree = this.wasm.cdp("Page.getFrameTree", {});
    const children = tree?.result?.frameTree?.childFrames;
    if (!Array.isArray(children)) return false;
    return children.some((entry) => entry?.frame?.id === frameId);
  }

  destroyedReply(message) {
    return {
      ...this.drainReply(),
      ok: false,
      exception: {
        text: "Uncaught",
        message,
        stack: null,
        className: "Error",
      },
    };
  }

  async settlePromise(rawObjectId, wantValue, reloadMark, frameId) {
    const token = "__ksAwaitSettled_" + (this.awaitSeq += 1);
    const tokenJson = JSON.stringify(token);
    const attach = `function () {
      var state = { state: "pending" };
      globalThis[${tokenJson}] = state;
      this.then(
        function (value) { state.state = "fulfilled"; state.value = value; },
        function (reason) { state.state = "rejected"; state.reason = reason; }
      );
    }`;
    const readState =
      `(function () { var s = globalThis[${tokenJson}]; return s ? s.state : 'pending'; })()`;
    const cleanup = `delete globalThis[${tokenJson}];`;
    const destroyed = (message) => this.destroyedReply(message);
    const checkGone = () => {
      if (this.closed) return destroyed(CONTEXT_DESTROYED_MESSAGE);
      if (this.reloadSerial !== reloadMark) return destroyed(NAVIGATION_DESTROYED_MESSAGE);
      if (frameId && this.detachedFrames.has(frameId)) {
        return destroyed(CONTEXT_DESTROYED_MESSAGE);
      }
      return null;
    };
    const initial = checkGone();
    if (initial) return initial;
    this.beginSettleWait();
    try {
      const attached = await this.withLock(() => {
        const gone = checkGone();
        if (gone) return { gone };
        if (!this.frameAlive(frameId)) {
          return { gone: destroyed(CONTEXT_DESTROYED_MESSAGE) };
        }
        const resp = this.wasm.cdp("Runtime.callFunctionOn", {
          functionDeclaration: attach,
          objectId: rawObjectId,
          returnByValue: true,
          awaitPromise: false,
        });
        return { resp };
      });
      if (attached.gone) return attached.gone;
      if (attached.resp?.error) {
        return destroyed(attached.resp.error.message || CONTEXT_DESTROYED_MESSAGE);
      }
      const deadline = Date.now() + 25_000;
      let state = "pending";
      while (true) {
        const tick = await this.withLock(async () => {
          const gone = checkGone();
          if (gone) return { gone };
          if (!this.frameAlive(frameId)) {
            return { gone: destroyed(CONTEXT_DESTROYED_MESSAGE) };
          }
          await this.loadPendingImages();
          const resp = this.wasm.cdp("Runtime.evaluate", {
            expression: readState,
            returnByValue: true,
            awaitPromise: false,
          });
          if (resp?.error) {
            return { gone: destroyed(resp.error.message || CONTEXT_DESTROYED_MESSAGE) };
          }
          return { state: resp?.result?.result?.value };
        });
        if (tick.gone) return tick.gone;
        state = tick.state;
        if (state === "fulfilled" || state === "rejected") break;
        if (Date.now() >= deadline) break;
        const drained = await this.withLock(() => {
          const gone = checkGone();
          if (gone) return { gone };
          return this.flushHostEvents({ pumpAsync: false });
        });
        if (drained.gone) return drained.gone;
        if (frameId && this.detachedFrames.has(frameId)) {
          return destroyed(CONTEXT_DESTROYED_MESSAGE);
        }
        const nextTimerMs =
          typeof drained.nextTimerMs === "number" ? drained.nextTimerMs : null;
        const sleepMs = nextTimerMs === null ? 16 : Math.min(Math.max(nextTimerMs, 4), 50);
        const remaining = deadline - Date.now();
        if (remaining <= 0) break;
        await new Promise((resolve) => setTimeout(resolve, Math.min(sleepMs, remaining)));
        const tickNow = Date.now();
        const elapsed = tickNow - this.timerClockAt;
        if (elapsed > 0) {
          this.timerClockAt = tickNow;
          const pumped = await this.withLock(() => {
            const gone = checkGone();
            if (gone) return { gone };
            this.ksCall("__ks.pumpTimers", { advanceMs: elapsed });
            return {};
          });
          if (pumped.gone) return pumped.gone;
        }
      }
      if (state === "fulfilled") {
        const response = await this.withLock(() =>
          this.wasm.cdp("Runtime.evaluate", {
            expression:
              `(function () { var s = globalThis[${tokenJson}]; ${cleanup} ` +
              `return s ? s.value : undefined; })()`,
            returnByValue: wantValue,
            awaitPromise: false,
          }),
        );
        await this.withLock(() => this.flushHostEvents({ pumpAsync: false }));
        return this.adaptEval(response);
      }
      if (state === "rejected") {
        const response = await this.withLock(() =>
          this.wasm.cdp("Runtime.evaluate", {
            expression:
              `(function () { var s = globalThis[${tokenJson}]; ${cleanup} ` +
              `throw s ? s.reason : new Error('rejected'); })()`,
            returnByValue: false,
            awaitPromise: false,
          }),
        );
        await this.withLock(() => this.flushHostEvents({ pumpAsync: false }));
        return this.adaptEval(response);
      }
      await this.withLock(() => {
        this.wasm.cdp("Runtime.evaluate", {
          expression: cleanup,
          returnByValue: true,
          awaitPromise: false,
        });
      });
      await this.withLock(() => this.flushHostEvents({ pumpAsync: false }));
      return destroyed("drop-v8: awaitPromise did not settle");
    } finally {
      this.endSettleWait();
    }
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

  async dispatchMouseEvent(type, init) {
    const i = init || {};
    const map = {
      mousedown: "mousePressed",
      mouseup: "mouseReleased",
      mousemove: "mouseMoved",
      click: "click",
      dblclick: "dblclick",
      auxclick: "auxclick",
      contextmenu: "contextmenu",
      wheel: "mouseWheel",
      mouseWheel: "mouseWheel",
    };
    const cdpType = map[type];
    let nav = {};
    if (cdpType) {
      const params = {
        type: cdpType,
        x: Number(i.clientX) || 0,
        y: Number(i.clientY) || 0,
        button: buttonName(i.button),
        clickCount: Number(i.detail) || 1,
        modifiers: modifiersFromInit(i),
      };
      if (cdpType === "mouseReleased") params.suppressClick = true;
      if (typeof i.buttons === "number") params.buttons = i.buttons;
      if (cdpType === "mouseWheel") {
        params.deltaX = Number(i.deltaX) || 0;
        params.deltaY = Number(i.deltaY) || 0;
        params.deltaZ = Number(i.deltaZ) || 0;
        params.deltaMode = Number(i.deltaMode) || 0;
      }
      nav = this.ksCall("Input.dispatchMouseEvent", params) || {};
      this.markPaintDirty();
    }
    await this.flushHostEvents({ pumpAsync: false });
    const reply = { ...emptyKeyReply(), ...this.drainReply(), hashNavigateTo: null };
    if (nav && typeof nav === "object") Object.assign(reply, nav);
    return reply;
  }

  async dispatchKeyEvent(type, init) {
    const i = init || {};
    const map = { keydown: "keyDown", keyup: "keyUp", keypress: "char" };
    const cdpType = map[type];
    let nav = {};
    if (cdpType) {
      const params = {
        type: cdpType,
        key: i.key ?? "",
        code: i.code ?? "",
        text: i.text ?? "",
        modifiers: modifiersFromInit(i),
      };
      if (typeof i.keyCode === "number") params.windowsVirtualKeyCode = i.keyCode;
      nav = this.ksCall("Input.dispatchKeyEvent", params) || {};
      this.markPaintDirty();
    }
    await this.flushHostEvents({ pumpAsync: false });
    const reply = { ...emptyKeyReply(), ...this.drainReply() };
    if (nav && typeof nav === "object") Object.assign(reply, nav);
    return reply;
  }

  async insertText(text) {
    this.wasm.cdp("Input.insertText", { text: String(text ?? "") });
    this.markPaintDirty();
    await this.flushHostEvents({ pumpAsync: false });
    return { ...emptyKeyReply(), ...this.drainReply() };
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
    const a = args || {};
    if (
      typeof a.sinceSeq === "number" &&
      a.sinceSeq === this.seq &&
      a.clip === undefined &&
      !a.omitBackground
    ) {
      return {
        scene: null,
        seq: this.seq,
        scrollX: this.scrollX,
        scrollY: this.scrollY,
        unchanged: true,
        idle: this.pendingPreloads.length === 0,
        clip: null,
        partial: false,
      };
    }
    const params = {};
    if (a.clip !== undefined) params.clip = a.clip;
    if (typeof a.omitBackground === "boolean") params.omitBackground = a.omitBackground;
    if (typeof a.documentCrop === "boolean") params.documentCrop = a.documentCrop;
    let out = null;
    try {
      out = this.ksCall("__ks.recordScene", params);
    } catch {}
    let scene =
      out && typeof out.sceneBase64 === "string"
        ? base64ToBytes(out.sceneBase64)
        : new Uint8Array(0);
    if (scene.length === 0) scene = this.wasm.renderKsc0();
    if (scene.length === 0) {
      return {
        scene: null,
        error: "drop-v8: empty KSC0",
        seq: this.seq,
        scrollX: this.scrollX,
        scrollY: this.scrollY,
      };
    }
    if (typeof out?.scrollX === "number") this.scrollX = out.scrollX;
    if (typeof out?.scrollY === "number") this.scrollY = out.scrollY;
    if (!out || typeof out.scrollX !== "number" || typeof out.scrollY !== "number") {
      this.updateScrollFromLayout();
    }
    return {
      scene,
      seq: this.seq,
      scrollX: this.scrollX,
      scrollY: this.scrollY,
      unchanged: false,
      idle: this.pendingPreloads.length === 0,
      clip: a.clip ?? null,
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
    this.markPaintDirty();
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

  async queryDom(method, args) {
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
        return this.cdpResult("__ks.nodeAncestors", a);
      case "childNodeLists":
        return this.cdpResult("__ks.childNodeLists", a);
      case "getAncestorElementIds":
        return this.cdpResult("__ks.getAncestorElementIds", a);
      case "notRenderedNodeIds":
        return this.cdpResult("__ks.notRenderedNodeIds", a);
      case "formStateSnapshot":
        return this.cdpResult("__ks.formStateSnapshot", a);
      case "setControlValueAsUser":
        return this.cdpResult("__ks.setControlValueAsUser", a);
      case "accessibilityTree":
        return this.accessibilityTree(a);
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
          const result = this.cdpResult("DOM.scrollIntoViewIfNeeded", params);
          return { found: true, scrolled: Boolean(result?.scrolled) };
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
      case "setCdpDomActive": {
        this.cdpDomActive = a.active === true;
        this.ksCall("__ks.setCdpDomActive", { active: a.active === true });
        return { ok: true };
      }
      case "setSuppressBackgrounds": {
        const out = this.ksCall("__ks.setSuppressBackgrounds", {
          suppress: a.enabled === true,
        });
        return { ok: out?.ok !== false, changed: out?.changed === true };
      }
      case "awaitPendingResources":
        return { ok: true, waited: false, timedOut: false };
      case "hasPendingCriticalResources":
        return { pending: false };
      case "pumpTasks": {
        const flushed = await this.flushHostEvents({ pumpAsync: true, maxTimerWaitMs: 16 });
        const fired = typeof flushed.fired === "number" ? flushed.fired : 0;
        if (fired > 0) this.seq += 1;
        return { seq: this.seq, animating: fired > 0, pumped: fired, idle: fired === 0 };
      }
      case "recordScene":
        return this.recordScene(a);
      case "getPaintResources": {
        const params = {};
        const toU8 = (value) => {
          if (value instanceof Uint8Array) return value;
          if (Array.isArray(value)) return new Uint8Array(value);
          return new Uint8Array(0);
        };
        if (a.imageHashes !== undefined) {
          const bytes = toU8(a.imageHashes);
          params.imageHashes = Array.from(bytes);
          params.imageHashesBase64 = bytesToBase64(bytes);
        }
        if (a.fontDataHashes !== undefined) {
          const bytes = toU8(a.fontDataHashes);
          params.fontDataHashes = Array.from(bytes);
          params.fontDataHashesBase64 = bytesToBase64(bytes);
        }
        try {
          const out = this.cdpResult("__ks.getPaintResources", params);
          const batch =
            out && typeof out.batchBase64 === "string"
              ? base64ToBytes(out.batchBase64)
              : new Uint8Array(0);
          return { batch };
        } catch (err) {
          return { batch: new Uint8Array(0), error: errorMessage(err) };
        }
      }
      case "getFontUrlData": {
        const req = {};
        if (typeof a.url === "string" && a.url) req.url = a.url;
        if (typeof a.key === "string" && a.key) req.key = a.key;
        let out = null;
        try {
          out = this.cdpResult("__ks.getFontUrlData", req);
        } catch {}
        if (out && typeof out.bytesBase64 === "string" && out.bytesBase64) {
          return { bytes: base64ToBytes(out.bytesBase64) };
        }
        if (req.url && /^https?:/i.test(req.url)) {
          const bytes = await this.fetchFontBytes(req.url);
          if (bytes) return { bytes };
        }
        const error =
          typeof out?.error === "string" && out.error
            ? out.error
            : "drop-v8: font data not found";
        return { bytes: null, error };
      }
      case "refetchImage":
        return { key: null };
      case "recordPdfScenes": {
        const params = {
          width: a.width,
          height: a.height,
          marginTop: a.marginTop,
          marginRight: a.marginRight,
          marginBottom: a.marginBottom,
          marginLeft: a.marginLeft,
        };
        if (Array.isArray(a.laterPages)) params.laterPages = a.laterPages;
        const out = this.ksCall("__ks.recordPdfScenes", params);
        if (!out || out.error) {
          return { pageCount: 0, error: out?.error || "recordPdfScenes failed" };
        }
        const pagesBase64 = Array.isArray(out.pagesBase64) ? out.pagesBase64 : [];
        const pageCount = Number(out.pageCount) || pagesBase64.length;
        if (!pageCount || pageCount > 200) {
          return { pageCount: 0, error: "invalid pdf page count" };
        }
        const pages = new ReadableStream({
          start(controller) {
            for (const b64 of pagesBase64) {
              let page;
              try {
                page = base64ToBytes(b64);
              } catch (err) {
                controller.error(err);
                return;
              }
              if (page.byteLength === 0) {
                controller.error(new Error("empty PDF scene page"));
                return;
              }
              const len = new Uint8Array(4);
              new DataView(len.buffer).setUint32(0, page.byteLength, true);
              controller.enqueue(len);
              controller.enqueue(page);
            }
            controller.close();
          },
        });
        return { pages, pageCount };
      }
      case "enumerateStyleSheets":
        return this.cdpResult("__ks.enumerateStyleSheets", a);
      case "parseStyleSheet":
        return this.cdpResult("__ks.parseStyleSheet", a);
      case "matchSelectorList":
        return this.cdpResult("__ks.matchSelectorList", a);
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
      case "pageBoxJson": {
        try {
          const out = this.cdpResult("__ks.pageBoxJson", a || {});
          if (!out || out.ok === false) {
            return { ok: false, error: String(out?.error || "pageBoxJson failed") };
          }
          return { ok: true, json: typeof out.json === "string" ? out.json : "" };
        } catch (err) {
          return { ok: false, error: errorMessage(err) };
        }
      }
      case "traverseHistory": {
        const delta = Number(a.delta) || 0;
        const url = typeof a.url === "string" ? a.url : "";
        const expression =
          `(function () { return typeof __ksTraverseHistory === "function"` +
          ` ? __ksTraverseHistory(${delta}, ${JSON.stringify(url)}) === true : false; })()`;
        const resp = this.wasm.cdp("Runtime.evaluate", {
          expression,
          returnByValue: true,
          awaitPromise: false,
        });
        const moved = resp?.result?.result?.value === true;
        const href = this.readLocationHref();
        if (href) this.url = href;
        await this.flushHostEvents({ pumpAsync: false });
        return { moved };
      }
      case "setHistoryLength": {
        const length = Math.max(0, Number(a.length) || 0);
        this.wasm.cdp("Runtime.evaluate", {
          expression:
            `if (typeof __ksSetHistoryLength === "function") __ksSetHistoryLength(${length});`,
          returnByValue: true,
          awaitPromise: false,
        });
        return { ok: true };
      }
      default:
        return {};
    }
  }

  readLocationHref() {
    const resp = this.wasm.cdp("Runtime.evaluate", {
      expression: "location.href",
      returnByValue: true,
      awaitPromise: false,
    });
    const value = resp?.result?.result?.value;
    return typeof value === "string" && value ? value : null;
  }

  accessibilityTree(args) {
    const result = this.cdpResult("__ks.accessibilityTree", args || {}) || {};
    if (result && typeof result === "object" && "budgetError" in result) return result;
    let bytes = null;
    if (typeof result.json === "string") bytes = enc.encode(result.json);
    else if (typeof result.jsonBase64 === "string") bytes = base64ToBytes(result.jsonBase64);
    else if (result.json instanceof Uint8Array) bytes = result.json;
    else bytes = enc.encode(JSON.stringify(result));
    const stream = new ReadableStream({
      start(controller) {
        if (bytes.byteLength > 0) controller.enqueue(bytes);
        controller.close();
      },
    });
    const out = { byteLength: bytes.byteLength, json: stream };
    if (result.readStamp) out.readStamp = result.readStamp;
    return out;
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
    this.initScripts = [];
    const rawInit = env && typeof env.KS_INIT_SCRIPTS === "string" ? env.KS_INIT_SCRIPTS : "";
    if (rawInit) {
      try {
        const parsed = JSON.parse(rawInit);
        if (Array.isArray(parsed)) {
          this.initScripts = parsed.filter((item) => typeof item === "string");
        }
      } catch {}
    }
    this.userAgent = env && typeof env.KS_USER_AGENT === "string" ? env.KS_USER_AGENT : "";
    this.referrer = env && typeof env.KS_REFERRER === "string" ? env.KS_REFERRER : "";
  }

  openSession(init) {
    return new RetainedPageScriptSession(init, this.stamp, {
      initScripts: this.initScripts,
      userAgent: this.userAgent,
      referrer: this.referrer,
    });
  }

  killIsolate(reason) {
    try {
      abortIsolate(`kitesurf: ${reason || "generation retired"}`);
    } catch {}
  }
}

export default PageScript;
