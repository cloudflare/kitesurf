// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-V8 page isolate: wraps wave-wind's zero-import wasm behind the PageScript RPC surface.

import { RpcTarget, WorkerEntrypoint, abortIsolate } from "cloudflare:workers";
import wasmModule from "./wave_wind.wasm";
import galeManifest from "./gale_manifest.js";
import galeJsManifest from "./gale_js_manifest.js";
import {
  bakedWasm,
  bakedWasmSnapMeta,
  hotswapWasm,
  hotswapNoStartWasm,
  manifest as wasmBakeManifest,
  emptyModule as emptyWasmModule,
} from "./__ks_wasm_registry.js";

const WASM_SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);
const WASM_SHA256_IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);
const EMPTY_WASM_BYTES = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
let bakedWasmFpIndex = null;

function wasmSha256HexSync(bytes) {
  const h = new Uint32Array(WASM_SHA256_IV);
  const w = new Uint32Array(64);
  const compress = (block, offset) => {
    for (let i = 0; i < 16; i++) {
      const j = offset + i * 4;
      w[i] = (block[j] << 24) | (block[j + 1] << 16) | (block[j + 2] << 8) | block[j + 3];
    }
    for (let i = 16; i < 64; i++) {
      const x = w[i - 15];
      const y = w[i - 2];
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) | 0;
    }
    let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + S1 + ch + WASM_SHA256_K[i] + w[i]) | 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) | 0;
      hh = g; g = f; f = e; e = (d + t1) | 0; d = c; c = b; b = a; a = (t1 + t2) | 0;
    }
    h[0] = (h[0] + a) | 0; h[1] = (h[1] + b) | 0; h[2] = (h[2] + c) | 0; h[3] = (h[3] + d) | 0;
    h[4] = (h[4] + e) | 0; h[5] = (h[5] + f) | 0; h[6] = (h[6] + g) | 0; h[7] = (h[7] + hh) | 0;
  };
  const full = bytes.length - (bytes.length % 64);
  for (let offset = 0; offset < full; offset += 64) compress(bytes, offset);
  const rest = bytes.length - full;
  const tail = new Uint8Array(rest < 56 ? 64 : 128);
  tail.set(bytes.subarray(full));
  tail[rest] = 0x80;
  const bits = bytes.length * 8;
  const hi = Math.floor(bits / 0x100000000);
  const lo = bits >>> 0;
  const end = tail.length - 8;
  tail[end] = hi >>> 24; tail[end + 1] = (hi >>> 16) & 0xff;
  tail[end + 2] = (hi >>> 8) & 0xff; tail[end + 3] = hi & 0xff;
  tail[end + 4] = lo >>> 24; tail[end + 5] = (lo >>> 16) & 0xff;
  tail[end + 6] = (lo >>> 8) & 0xff; tail[end + 7] = lo & 0xff;
  for (let offset = 0; offset < tail.length; offset += 64) compress(tail, offset);
  let hex = "";
  for (let i = 0; i < 8; i++) hex += (h[i] >>> 0).toString(16).padStart(8, "0");
  return hex;
}

function wasmBytesEqual(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function wasmEdgeB64(bytes) {
  let s = "";
  for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
  return btoa(s);
}

function wasmFastKey(u8) {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < u8.length; i++) {
    const b = u8[i];
    h1 = Math.imul(h1 ^ b, 0x01000193);
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) ^ (h1 >>> 13);
  }
  return `${u8.length}:${h1 >>> 0}:${h2 >>> 0}`;
}

function getBakedWasmIndex() {
  if (bakedWasmFpIndex) return bakedWasmFpIndex;
  bakedWasmFpIndex = new Map();
  if (!wasmBakeManifest || typeof wasmBakeManifest !== "object") return bakedWasmFpIndex;
  for (const [url, e] of Object.entries(wasmBakeManifest)) {
    let decoded = null;
    if (e.bytesB64) {
      const bin = atob(e.bytesB64);
      decoded = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) decoded[i] = bin.charCodeAt(i);
    }
    const key = decoded ? wasmFastKey(decoded) : `e:${e.size}:${e.head16}:${e.tail16}`;
    const entry = { url, sha256: e.sha256, bytes: decoded };
    const list = bakedWasmFpIndex.get(key);
    if (list) list.push(entry);
    else bakedWasmFpIndex.set(key, [entry]);
  }
  return bakedWasmFpIndex;
}

function matchBakedWasmEntryByBytes(u8) {
  if (u8.length === EMPTY_WASM_BYTES.length && wasmBytesEqual(u8, EMPTY_WASM_BYTES)) {
    return { mod: emptyWasmModule, bakeUrl: "__ks_empty__" };
  }
  const idx = getBakedWasmIndex();
  if (idx.size === 0) return null;
  // Fast O(1) exact-bytes bucket lookup first (zero SHA-256, zero edge collisions).
  const fastCandidates = idx.get(wasmFastKey(u8));
  if (fastCandidates) {
    for (const e of fastCandidates) {
      if (e.bytes && wasmBytesEqual(e.bytes, u8)) {
        const mod = bakedWasm[e.url] ?? null;
        return mod ? { mod, bakeUrl: e.url } : null;
      }
    }
  }
  // Fallback for large modules baked without inline bytesB64: edge key + SHA-256.
  const head = u8.subarray(0, Math.min(16, u8.length));
  const tail = u8.subarray(Math.max(0, u8.length - 16));
  const candidates = idx.get(`e:${u8.length}:${wasmEdgeB64(head)}:${wasmEdgeB64(tail)}`);
  if (!candidates || candidates.length === 0) return null;
  const digest = wasmSha256HexSync(u8);
  for (const e of candidates) {
    if (e.sha256 !== digest) continue;
    const mod = bakedWasm[e.url] ?? null;
    return mod ? { mod, bakeUrl: e.url } : null;
  }
  return null;
}

const WASM_SNAP_EXPORT_PREFIX = "__ks_snap_";
const MAX_HOT_SWAP_RAW_WASM_BYTES = 16 * 1024 * 1024;
const MAX_HOT_SWAP_WASM_MEM_BYTES = 128 * 1024 * 1024;
const JS_READABLE_WASM_GLOBAL_TYPES = new Set([0x7f, 0x7e, 0x7d, 0x7c, 0x70, 0x6f]);

// Inspects a non-baked dynamic Wasm module to verify its runtime state is fully observable.
function inspectDynamicWasmModule(bytes) {
  if (
    bytes.byteLength < 8 ||
    bytes[0] !== 0x00 ||
    bytes[1] !== 0x61 ||
    bytes[2] !== 0x73 ||
    bytes[3] !== 0x6d
  ) {
    return { hasUnexportedState: false, unsupportedReason: "not wasm" };
  }
  let pos = 8;
  const u8 = () => {
    if (pos >= bytes.byteLength) throw new Error("eof");
    return bytes[pos++];
  };
  const uleb = () => {
    let v = 0;
    let s = 0;
    for (;;) {
      const b = u8();
      v |= (b & 0x7f) << s;
      if ((b & 0x80) === 0) return v >>> 0;
      s += 7;
      if (s > 35) throw new Error("uleb");
    }
  };
  const skipLeb = () => {
    for (let i = 0; i < 10; i++) if ((u8() & 0x80) === 0) return;
    throw new Error("leb");
  };
  const skipStr = () => {
    const n = uleb();
    pos += n;
    if (pos > bytes.byteLength) throw new Error("str");
  };
  const readValType = () => {
    const t = u8();
    if (t === 0x63 || t === 0x64) {
      skipLeb();
      return -1;
    }
    return t;
  };
  const skipLimits = () => {
    const flags = u8();
    skipLeb();
    if (flags & 1) skipLeb();
    return (flags & 2) !== 0;
  };
  const skipInit = () => {
    for (;;) {
      const op = u8();
      if (op === 0x0b) return true;
      if (op === 0x41 || op === 0x42 || op === 0x23 || op === 0xd2 || op === 0xd0) skipLeb();
      else if (op === 0x43) pos += 4;
      else if (op === 0x44) pos += 8;
      else if (op === 0x6a || op === 0x6b || op === 0x6c || op === 0x7c || op === 0x7d || op === 0x7e) {
        // extended-const op without immediates
      } else if (op === 0xfd) {
        if (uleb() === 12) pos += 16;
        else return false;
      } else return false;
      if (pos > bytes.byteLength) throw new Error("init");
    }
  };
  try {
    let impT = 0;
    let impM = 0;
    let impG = 0;
    const defT = [];
    const defM = [];
    const defMG = [];
    const expT = new Set();
    const expM = new Set();
    const expG = new Set();
    let unsupportedReason = null;
    while (pos < bytes.byteLength) {
      const id = u8();
      const len = uleb();
      const end = pos + len;
      if (end > bytes.byteLength) throw new Error("sec");
      if (id === 2) {
        const n = uleb();
        for (let i = 0; i < n; i++) {
          skipStr();
          skipStr();
          const k = u8();
          if (k === 0) uleb();
          else if (k === 1) {
            readValType();
            skipLimits();
            impT++;
          } else if (k === 2) {
            if (skipLimits()) unsupportedReason ??= "shared memory";
            impM++;
          } else if (k === 3) {
            readValType();
            u8();
            impG++;
          } else if (k === 4) {
            u8();
            uleb();
          } else unsupportedReason ??= `import kind ${k}`;
        }
      } else if (id === 4) {
        const n = uleb();
        for (let i = 0; i < n; i++) {
          const t = readValType();
          if (t !== 0x70 && t !== 0x6f) unsupportedReason ??= "non-js table";
          skipLimits();
          defT.push(impT + i);
        }
      } else if (id === 5) {
        const n = uleb();
        for (let i = 0; i < n; i++) {
          if (skipLimits()) unsupportedReason ??= "shared memory";
          defM.push(impM + i);
        }
      } else if (id === 6) {
        const n = uleb();
        for (let i = 0; i < n; i++) {
          const vt = readValType();
          const mut = u8();
          if (!skipInit()) {
            unsupportedReason ??= "unsupported global init";
            break;
          }
          if (mut === 1) {
            if (!JS_READABLE_WASM_GLOBAL_TYPES.has(vt)) unsupportedReason ??= "non-js mutable global";
            else defMG.push(impG + i);
          }
        }
      } else if (id === 7) {
        const n = uleb();
        for (let i = 0; i < n; i++) {
          skipStr();
          const k = u8();
          const idx = uleb();
          if (k === 1) expT.add(idx);
          else if (k === 2) expM.add(idx);
          else if (k === 3) expG.add(idx);
        }
      }
      pos = end;
    }
    const hasUnexportedState =
      defM.some((i) => !expM.has(i)) ||
      defT.some((i) => !expT.has(i)) ||
      defMG.some((i) => !expG.has(i));
    return { hasUnexportedState, unsupportedReason };
  } catch {
    return { hasUnexportedState: false, unsupportedReason: "parse error" };
  }
}

const enc = new TextEncoder();
const dec = new TextDecoder();
const RELOAD_HOOK_BINDING = "__kitesurf_internal_reload__";
const CONTEXT_DESTROYED_MESSAGE = "Execution context was destroyed.";
const NAVIGATION_DESTROYED_MESSAGE =
  "Execution context was destroyed, most likely because of a navigation.";
const FORM_SUBMIT_BINDING = "__kitesurf_internal_form_submit__";
const MAX_WORKER_IMPORTS = 64;
const MAX_WORKER_IMPORT_ATTEMPTS = 256;
const MAX_WORKER_IMPORT_BYTES = 8 * 1024 * 1024;
const MAX_WORKER_IMPORT_TOTAL_BYTES = 32 * 1024 * 1024;
const MAX_IMPORT_SCAN_CHARS = 1024 * 1024;
const MAX_MODULE_SCRIPTS = 128;
const MAX_MODULE_DEPTH = 32;
const MAX_MODULE_BYTES = 16 * 1024 * 1024;
const IMAGE_FETCH_CONCURRENCY = 16;
const EVENT_STREAM_PREFIX_MS = 300;
const EVENT_STREAM_PREFIX_BYTES = 65536;
const STREAM_PARSE_THRESHOLD = 262144;
const STREAM_PARSE_CHUNK = 256 * 1024;

const PAGE_SHIM_SCRIPT = `(function () {
  try {
    var ksPendingCrypto = globalThis.__ks_crypto_pending;
    if (ksPendingCrypto && typeof ksPendingCrypto.clear === "function") {
      ksPendingCrypto.clear();
    }
  } catch (e) {}
  try {
    if (typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
      globalThis.__ksBlobText = globalThis.__ksBlobText || {};
      globalThis.__ksBlobRevoked = globalThis.__ksBlobRevoked || {};
      if (!URL.createObjectURL.__ksHook) {
        var origCreate = URL.createObjectURL;
        var hookedCreate = function (blob) {
          var url = origCreate.call(URL, blob);
          try {
            if (blob && typeof blob.text === "function") {
              blob.text().then(function (text) {
                if (!globalThis.__ksBlobRevoked[url]) {
                  globalThis.__ksBlobText[url] = String(text);
                }
              }, function () {});
            } else if (typeof blob === "string") {
              globalThis.__ksBlobText[url] = blob;
            }
          } catch (e) {}
          return url;
        };
        hookedCreate.__ksHook = true;
        try { URL.createObjectURL = hookedCreate; } catch (e) {}
      }
      if (typeof URL.revokeObjectURL === "function" && !URL.revokeObjectURL.__ksHook) {
        var origRevoke = URL.revokeObjectURL;
        var hookedRevoke = function (url) {
          var key = String(url);
          try {
            globalThis.__ksBlobRevoked[key] = true;
            delete globalThis.__ksBlobText[key];
          } catch (e) {}
          try { return origRevoke.call(URL, url); } catch (e) {}
          return undefined;
        };
        hookedRevoke.__ksHook = true;
        try { URL.revokeObjectURL = hookedRevoke; } catch (e) {}
      }
    }
  } catch (e) {}
  try {
    if (typeof HTMLFormElement !== "undefined" && HTMLFormElement.prototype &&
        !HTMLFormElement.prototype.__ksSubmitHook) {
      HTMLFormElement.prototype.__ksSubmitHook = true;
      var encodePart = function (text) {
        return encodeURIComponent(String(text)).replace(/%20/g, "+");
      };
      var collectEntries = function (form) {
        var out = [];
        var nodes = form.querySelectorAll("input, textarea, select");
        for (var i = 0; i < nodes.length; i++) {
          var el = nodes[i];
          if (el.disabled) continue;
          var name = el.getAttribute("name");
          if (!name) continue;
          var tag = String(el.tagName || "").toLowerCase();
          var value = null;
          if (tag === "input") {
            var type = String(el.getAttribute("type") || "text").toLowerCase();
            if (type === "submit" || type === "button" || type === "reset" ||
                type === "image" || type === "file") continue;
            if ((type === "checkbox" || type === "radio") && !el.checked) continue;
            value = el.value == null ? "" : String(el.value);
          } else if (tag === "textarea") {
            value = el.value == null ? "" : String(el.value);
          } else if (tag === "select") {
            var opts = el.options || [];
            var chosen = null;
            for (var j = 0; j < opts.length; j++) {
              if (opts[j].selected) { chosen = opts[j]; break; }
            }
            if (!chosen && opts.length > 0 && !el.multiple) chosen = opts[0];
            if (!chosen) continue;
            value = chosen.value != null ? String(chosen.value) : String(chosen.text || "");
          }
          if (value !== null) out.push([name, value]);
        }
        return out;
      };
      var origFormSubmit = HTMLFormElement.prototype.submit;
      var submitForm = function (form) {
        var targetName = String(form.getAttribute("target") || "").trim();
        if (targetName && targetName.charAt(0) !== "_" && typeof origFormSubmit === "function") {
          var frame = null;
          try { frame = document.getElementById(targetName); } catch (e) {}
          if (!frame || String(frame.tagName || "").toLowerCase() !== "iframe") {
            try {
              var frames = document.getElementsByTagName("iframe");
              for (var fi = 0; fi < frames.length; fi++) {
                var candidate = frames[fi];
                if (String(candidate.name || "") === targetName ||
                    String(candidate.id || "") === targetName ||
                    String(candidate.getAttribute("name") || "") === targetName) {
                  frame = candidate;
                  break;
                }
              }
            } catch (e) {}
          }
          if (frame && String(frame.tagName || "").toLowerCase() === "iframe") {
            origFormSubmit.call(form);
            return;
          }
        }
        var method = String(form.getAttribute("method") || "get").toLowerCase();
        if (method === "dialog") return;
        var action = form.getAttribute("action");
        var base = (globalThis.location && globalThis.location.href) || "";
        var url = base;
        try {
          url = new URL(action == null || action === "" ? base : action, base).href;
        } catch (e) { return; }
        var entries = collectEntries(form);
        var pairs = [];
        for (var i = 0; i < entries.length; i++) {
          pairs.push(encodePart(entries[i][0]) + "=" + encodePart(entries[i][1]));
        }
        var encoded = pairs.join("&");
        var payload = { url: url, postData: null, postContentType: "" };
        if (method === "post") {
          payload.postData = encoded;
          payload.postContentType = "application/x-www-form-urlencoded";
        } else if (encoded) {
          var hash = url.indexOf("#");
          var noHash = hash >= 0 ? url.slice(0, hash) : url;
          payload.url = noHash + (noHash.indexOf("?") >= 0 ? "&" : "?") + encoded;
        }
        var hook = globalThis.${FORM_SUBMIT_BINDING};
        if (typeof hook === "function") hook(JSON.stringify(payload));
      };
      var submitMethod = function () {
        try { submitForm(this); } catch (e) {}
      };
      try { HTMLFormElement.prototype.submit = submitMethod; } catch (e) {}
    }
  } catch (e) {}
  try {
    var ksPrev = globalThis.__ksScriptDeferral;
    if (!ksPrev || typeof ksPrev !== "object") {
      ksPrev = { active: false, queue: [], wrapped: false };
      globalThis.__ksScriptDeferral = ksPrev;
    }
    ksPrev.active = true;
    ksPrev.queue.length = 0;
    var ksQueue = ksPrev.queue;
    var ksIsExternalScript = function (node) {
      try {
        return !!(node && node.nodeType === 1 &&
          String(node.tagName || "").toUpperCase() === "SCRIPT" &&
          node.getAttribute && String(node.getAttribute("src") || "").trim());
      } catch (e) { return false; }
    };
    var ksDeferScript = function (node, parent, ref) {
      if (!ksPrev.active || !ksIsExternalScript(node)) return false;
      for (var i = 0; i < ksQueue.length; i++) {
        if (ksQueue[i].node === node) return true;
      }
      ksQueue.push({ node: node, parent: parent || null, ref: ref || null });
      return true;
    };
    if (!ksPrev.wrapped) {
      ksPrev.wrapped = true;
      var ksWrapChild = function (proto, name) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          try {
            if (ksDeferScript(arguments[0], this, null)) return arguments[0];
          } catch (e) {}
          return orig.apply(this, arguments);
        };
      };
      var ksWrapBefore = function (proto, name) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          try {
            if (ksDeferScript(arguments[0], this, arguments[1])) return arguments[0];
          } catch (e) {}
          return orig.apply(this, arguments);
        };
      };
      var ksWrapList = function (proto, name, mode) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          var rest = [];
          var parent = mode === "self" ? this : (this && this.parentNode) || null;
          var ref = mode === "before" ? this : null;
          try {
            for (var i = 0; i < arguments.length; i++) {
              if (ksDeferScript(arguments[i], parent, ref)) continue;
              rest.push(arguments[i]);
            }
          } catch (e) { rest = Array.prototype.slice.call(arguments); }
          if (rest.length !== arguments.length) {
            if (rest.length > 0) return orig.apply(this, rest);
            return undefined;
          }
          return orig.apply(this, arguments);
        };
      };
      if (typeof Node !== "undefined" && Node.prototype) {
        ksWrapChild(Node.prototype, "appendChild");
        ksWrapBefore(Node.prototype, "insertBefore");
      }
      if (typeof Element !== "undefined" && Element.prototype) {
        ksWrapList(Element.prototype, "append", "self");
        ksWrapList(Element.prototype, "prepend", "self");
        ksWrapList(Element.prototype, "replaceChildren", "self");
        ksWrapList(Element.prototype, "before", "before");
        ksWrapList(Element.prototype, "after", "after");
        ksWrapList(Element.prototype, "replaceWith", "before");
      }
    }
    globalThis.__ksFlushDeferredScripts = function () {
      var items = ksQueue.splice(0, ksQueue.length);
      var count = 0;
      for (var i = 0; i < items.length; i++) {
        var item = items[i];
        var parent = item.parent;
        try {
          if (!parent || parent.isConnected === false) {
            parent = document.body || document.head || document.documentElement;
          }
          if (!parent) continue;
          if (item.ref && item.ref.parentNode === parent) {
            parent.insertBefore(item.node, item.ref);
          } else {
            parent.appendChild(item.node);
          }
          count += 1;
        } catch (e) {}
      }
      return count;
    };
    globalThis.__ksSetScriptDeferral = function (active) {
      ksPrev.active = active === true;
      return ksQueue.length;
    };
  } catch (e) {}
  try {
    if (typeof HTMLIFrameElement !== "undefined" && HTMLIFrameElement.prototype &&
        !HTMLIFrameElement.prototype.__ksContentWindowHook) {
      HTMLIFrameElement.prototype.__ksContentWindowHook = true;
      var ksLocationIndex = function (href, marker) {
        var i = href.indexOf(marker);
        return i >= 0 ? i : -1;
      };
      var ksHookIframeWindow = function (win) {
        if (!win || typeof win !== "object") return win;
        try {
          var loc = win.location;
          if (!loc || typeof loc !== "object") return win;
          var proto = Object.getPrototypeOf(loc);
          if (proto && !Object.prototype.hasOwnProperty.call(proto, "search")) {
            Object.defineProperty(proto, "search", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var q = ksLocationIndex(href, "?");
                if (q < 0) return "";
                var hash = href.indexOf("#");
                return href.slice(q, hash < 0 ? href.length : hash);
              },
            });
            Object.defineProperty(proto, "hash", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var hash = ksLocationIndex(href, "#");
                return hash < 0 ? "" : href.slice(hash);
              },
            });
            Object.defineProperty(proto, "pathname", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var start = href.indexOf("://");
                start = start < 0 ? 0 : href.indexOf("/", start + 3);
                if (start < 0) return "/";
                var end = href.length;
                var q = href.indexOf("?", start);
                var h = href.indexOf("#", start);
                if (q >= 0 && q < end) end = q;
                if (h >= 0 && h < end) end = h;
                return href.slice(start, end) || "/";
              },
            });
          }
        } catch (e) {}
        return win;
      };
      var cwDesc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, "contentWindow");
      if (cwDesc && typeof cwDesc.get === "function") {
        Object.defineProperty(HTMLIFrameElement.prototype, "contentWindow", {
          configurable: true,
          enumerable: cwDesc.enumerable !== false,
          get: function () {
            return ksHookIframeWindow(cwDesc.get.call(this));
          },
        });
      }
    }
  } catch (e) {}
  try {
    if (globalThis.__ksDeferLoadGate === true) {
      var ksGate = { active: true, loadListeners: [], onload: null, bodyOnload: null };
      globalThis.__ksDeferLoadGate = ksGate;
      var ksOrigAdd = globalThis.addEventListener;
      if (typeof ksOrigAdd === "function") {
        globalThis.addEventListener = function (type, fn, opts) {
          if (ksGate.active && String(type) === "load") {
            ksGate.loadListeners.push([fn, opts]);
            return;
          }
          return ksOrigAdd.apply(globalThis, arguments);
        };
      }
      var ksOnloadDesc = null;
      try {
        ksOnloadDesc = Object.getOwnPropertyDescriptor(globalThis, "onload");
        if (ksOnloadDesc) {
          Object.defineProperty(globalThis, "onload", {
            configurable: true,
            enumerable: ksOnloadDesc.enumerable !== false,
            get: function () { return ksGate.onload; },
            set: function (fn) { ksGate.onload = fn; },
          });
        }
      } catch (e) {}
      try {
        if (typeof HTMLBodyElement !== "undefined" && HTMLBodyElement.prototype) {
          var bdDesc = Object.getOwnPropertyDescriptor(HTMLBodyElement.prototype, "onload");
          if (bdDesc && (bdDesc.get || bdDesc.set)) {
            Object.defineProperty(HTMLBodyElement.prototype, "onload", {
              configurable: true,
              enumerable: bdDesc.enumerable !== false,
              get: function () { return ksGate.bodyOnloadProp || null; },
              set: function (fn) { ksGate.bodyOnloadProp = fn; },
            });
          }
        }
      } catch (e) {}
      try {
        var ksBody = document && document.body;
        if (ksBody && typeof ksBody.getAttribute === "function") {
          var ksAttr = ksBody.getAttribute("onload");
          if (ksAttr) {
            ksGate.bodyOnload = ksAttr;
            if (typeof ksBody.removeAttribute === "function") ksBody.removeAttribute("onload");
          }
        }
      } catch (e) {}
      globalThis.__ksDeferredLoadFlush = function () {
        if (!ksGate.active) return false;
        ksGate.active = false;
        globalThis.__ksDeferLoadGate = null;
        try {
          if (ksOrigAdd) globalThis.addEventListener = ksOrigAdd;
        } catch (e) {}
        try {
          if (ksOnloadDesc) Object.defineProperty(globalThis, "onload", ksOnloadDesc);
          if (ksGate.onload) globalThis.onload = ksGate.onload;
        } catch (e) {}
        for (var i = 0; i < ksGate.loadListeners.length; i++) {
          try {
            var pair = ksGate.loadListeners[i];
            if (ksOrigAdd) ksOrigAdd.call(globalThis, "load", pair[0], pair[1]);
          } catch (e) {}
        }
        var bodyFn = null;
        if (ksGate.bodyOnload) {
          try { bodyFn = new Function("event", ksGate.bodyOnload); } catch (e) {}
        }
        var ev = null;
        try { ev = new Event("load"); } catch (e) {}
        try {
          if (ev) globalThis.dispatchEvent(ev);
        } catch (e) {}
        if (typeof ksGate.bodyOnloadProp === "function") {
          try { ksGate.bodyOnloadProp.call(globalThis, ev); } catch (e) {}
        }
        if (typeof bodyFn === "function") {
          try { bodyFn.call(globalThis, ev); } catch (e) {}
        }
        return true;
      };
    }
  } catch (e) {}
})();`;

function originOfUrl(href) {
  try {
    return new URL(href).origin;
  } catch {
    return "";
  }
}

function decodeJsStringLiteral(raw) {
  let out = "";
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (ch !== "\\") {
      out += ch;
      continue;
    }
    i += 1;
    if (i >= raw.length) break;
    const esc = raw[i];
    if (esc === "n") out += "\n";
    else if (esc === "r") out += "\r";
    else if (esc === "t") out += "\t";
    else if (esc === "b") out += "\b";
    else if (esc === "f") out += "\f";
    else if (esc === "v") out += "\v";
    else if (esc === "\n") {}
    else if (esc === "\r") {
      if (raw[i + 1] === "\n") i += 1;
    } else if (esc === "x") {
      const hex = raw.slice(i + 1, i + 3);
      if (/^[0-9a-fA-F]{2}$/.test(hex)) {
        out += String.fromCharCode(parseInt(hex, 16));
        i += 2;
      } else {
        out += "x";
      }
    } else if (esc === "u") {
      if (raw[i + 1] === "{") {
        const end = raw.indexOf("}", i + 2);
        const hex = end >= 0 ? raw.slice(i + 2, end) : "";
        if (/^[0-9a-fA-F]+$/.test(hex)) {
          out += String.fromCodePoint(parseInt(hex, 16));
          i = end;
        }
      } else {
        const hex = raw.slice(i + 1, i + 5);
        if (/^[0-9a-fA-F]{4}$/.test(hex)) {
          out += String.fromCharCode(parseInt(hex, 16));
          i += 4;
        }
      }
    } else {
      out += esc;
    }
  }
  return out;
}

const REGEX_KEYWORDS = new Set([
  "return",
  "typeof",
  "case",
  "delete",
  "void",
  "in",
  "new",
  "throw",
  "else",
  "do",
  "yield",
  "await",
  "instanceof",
]);

function importScriptsLiterals(source) {
  const out = [];
  if (
    typeof source !== "string" ||
    source.length > MAX_IMPORT_SCAN_CHARS ||
    !source.includes("importScripts")
  ) {
    return out;
  }
  const n = source.length;
  let i = 0;
  let lastSig = "";
  const isIdStart = (ch) =>
    (ch >= "a" && ch <= "z") ||
    (ch >= "A" && ch <= "Z") ||
    ch === "_" ||
    ch === "$";
  const isIdPart = (ch) => isIdStart(ch) || (ch >= "0" && ch <= "9");
  const skipComment = () => {
    if (source[i] !== "/") return false;
    if (source[i + 1] === "/") {
      i += 2;
      while (i < n && source[i] !== "\n" && source[i] !== "\r") i += 1;
      return true;
    }
    if (source[i + 1] === "*") {
      i += 2;
      while (i < n && !(source[i] === "*" && source[i + 1] === "/")) i += 1;
      i += 2;
      return true;
    }
    return false;
  };
  const skipTrivia = () => {
    while (i < n) {
      if (/\s/.test(source[i])) {
        i += 1;
        continue;
      }
      if (!skipComment()) break;
    }
  };
  const readString = (start) => {
    const quote = source[start];
    let j = start + 1;
    let raw = "";
    let interpolated = false;
    while (j < n) {
      const ch = source[j];
      if (ch === "\\") {
        raw += ch;
        if (j + 1 < n) {
          raw += source[j + 1];
          j += 2;
        } else {
          j += 1;
        }
        continue;
      }
      if (quote === "`" && ch === "$" && source[j + 1] === "{") {
        interpolated = true;
        j += 2;
        let depth = 1;
        while (j < n && depth > 0) {
          if (source[j] === "{") depth += 1;
          else if (source[j] === "}") depth -= 1;
          j += 1;
        }
        continue;
      }
      if (ch === quote) {
        j += 1;
        break;
      }
      if (quote !== "`" && (ch === "\n" || ch === "\r")) break;
      raw += ch;
      j += 1;
    }
    return {
      value: interpolated ? null : decodeJsStringLiteral(raw),
      end: j,
      interpolated,
    };
  };
  const skipRegex = (start) => {
    let j = start + 1;
    let inClass = false;
    while (j < n) {
      const ch = source[j];
      if (ch === "\\") {
        j += 2;
        continue;
      }
      if (ch === "[") inClass = true;
      else if (ch === "]") inClass = false;
      else if (ch === "/" && !inClass) {
        j += 1;
        break;
      } else if (ch === "\n" || ch === "\r") break;
      j += 1;
    }
    while (j < n && isIdPart(source[j])) j += 1;
    return j;
  };
  const skipExpression = () => {
    let depth = 0;
    while (i < n) {
      const ch = source[i];
      if (ch === "'" || ch === '"' || ch === "`") {
        i = readString(i).end;
        continue;
      }
      if (skipComment()) continue;
      if (ch === "(" || ch === "[" || ch === "{") {
        depth += 1;
        i += 1;
        continue;
      }
      if (ch === ")" || ch === "]" || ch === "}") {
        if (depth === 0) return;
        depth -= 1;
        i += 1;
        continue;
      }
      if (ch === "," && depth === 0) return;
      i += 1;
    }
  };
  const readArguments = () => {
    i += 1;
    while (i < n) {
      skipTrivia();
      if (i >= n) break;
      if (source[i] === ")") {
        i += 1;
        break;
      }
      if (source[i] === ",") {
        i += 1;
        continue;
      }
      let literal = null;
      if (source[i] === "'" || source[i] === '"' || source[i] === "`") {
        const lit = readString(i);
        if (!lit.interpolated && lit.value !== null) literal = lit.value;
        i = lit.end;
        skipTrivia();
        if (i < n && source[i] !== "," && source[i] !== ")") {
          literal = null;
          skipExpression();
        }
      } else {
        skipExpression();
      }
      if (literal !== null) out.push(literal);
      if (i < n && source[i] === ",") {
        i += 1;
        continue;
      }
      if (i < n && source[i] === ")") {
        i += 1;
        break;
      }
      if (i >= n) break;
      i += 1;
    }
  };
  while (i < n) {
    const ch = source[i];
    if (/\s/.test(ch)) {
      i += 1;
      continue;
    }
    if (skipComment()) continue;
    if (ch === "'" || ch === '"' || ch === "`") {
      i = readString(i).end;
      lastSig = "s";
      continue;
    }
    if (ch === "/" && (lastSig === "" || "([{=,:;!&|?+-*%^~<>".includes(lastSig))) {
      i = skipRegex(i);
      lastSig = "r";
      continue;
    }
    if (isIdStart(ch)) {
      let j = i + 1;
      while (j < n && isIdPart(source[j])) j += 1;
      const word = source.slice(i, j);
      i = j;
      lastSig = REGEX_KEYWORDS.has(word) ? "" : "a";
      if (word !== "importScripts") continue;
      skipTrivia();
      if (source[i] !== "(") continue;
      readArguments();
      continue;
    }
    lastSig = ch;
    i += 1;
  }
  return out;
}

function isEventStreamResponse(response) {
  const contentType = response?.headers?.get?.("content-type") || "";
  return /^\s*text\/event-stream/i.test(contentType);
}

function hasSseBoundary(bytes) {
  let newlines = 0;
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if (b === 10) {
      newlines += 1;
      if (newlines >= 2) return true;
    } else if (b === 13) {
      if (bytes[i + 1] === 10) i += 1;
      newlines += 1;
      if (newlines >= 2) return true;
    } else {
      newlines = 0;
    }
  }
  return false;
}

async function readEventStreamPrefix(response) {
  if (!response?.body || typeof response.body.getReader !== "function") {
    return new Uint8Array(0);
  }
  let reader;
  try {
    reader = response.body.getReader();
  } catch {
    return new Uint8Array(0);
  }
  const chunks = [];
  let total = 0;
  let boundary = false;
  const deadline = Date.now() + EVENT_STREAM_PREFIX_MS;
  try {
    while (total < EVENT_STREAM_PREFIX_BYTES && !boundary) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) break;
      let step;
      try {
        step = await Promise.race([
          reader.read(),
          new Promise((resolve) => setTimeout(() => resolve({ timedOut: true }), remaining)),
        ]);
      } catch {
        break;
      }
      if (!step || step.timedOut || step.done) break;
      const value = step.value;
      if (!value || value.byteLength === 0) continue;
      const bytes = value instanceof Uint8Array ? value : new Uint8Array(value);
      chunks.push(bytes);
      total += bytes.byteLength;
      const joined = new Uint8Array(total);
      let offset = 0;
      for (const chunk of chunks) {
        joined.set(chunk, offset);
        offset += chunk.byteLength;
      }
      boundary = hasSseBoundary(joined);
    }
  } finally {
    try {
      await reader.cancel();
    } catch {}
  }
  const joined = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return joined;
}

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

function cryptoKeyValue(value) {
  if (!value || typeof value !== "object") return false;
  if (typeof CryptoKey !== "undefined" && value instanceof CryptoKey) return true;
  return (
    typeof value.type === "string" &&
    typeof value.extractable === "boolean" &&
    value.algorithm !== null &&
    typeof value.algorithm === "object" &&
    Array.isArray(value.usages)
  );
}

function encodeCryptoMarker(value, depth) {
  const level = depth || 0;
  if (level > 16) return null;
  if (value === undefined) return { $undefined: true };
  if (value === null) return null;
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
    return value;
  }
  if (value instanceof ArrayBuffer) {
    return { $bytes: bytesToBase64(new Uint8Array(value)) };
  }
  if (ArrayBuffer.isView(value)) {
    return {
      $bytes: bytesToBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
    };
  }
  if (Array.isArray(value)) {
    return value.map((item) => encodeCryptoMarker(item, level + 1));
  }
  if (typeof value === "object") {
    const out = {};
    for (const key of Object.keys(value)) {
      out[key] = encodeCryptoMarker(value[key], level + 1);
    }
    for (const key of ["name", "length", "hash", "modulusLength", "publicExponent", "namedCurve"]) {
      if (!Object.prototype.hasOwnProperty.call(out, key) && value[key] !== undefined) {
        out[key] = encodeCryptoMarker(value[key], level + 1);
      }
    }
    return out;
  }
  return String(value);
}

function decodeCryptoArgs(value, keys) {
  if (Array.isArray(value)) return value.map((item) => decodeCryptoArgs(item, keys));
  if (value && typeof value === "object") {
    if (typeof value.$bytes === "string") return base64ToBytes(value.$bytes);
    if (typeof value.$key === "number") {
      const key = keys.get(value.$key);
      if (!key) throw new Error("Unknown CryptoKey handle");
      return key;
    }
    if (value.$undefined === true) return undefined;
    const out = {};
    for (const key of Object.keys(value)) {
      out[key] = decodeCryptoArgs(value[key], keys);
    }
    return out;
  }
  return value;
}

function encodeCryptoKeyRecord(key, session) {
  session.cryptoKeySeq += 1;
  const handle = session.cryptoKeySeq;
  session.cryptoKeys.set(handle, key);
  let algorithm = { name: "" };
  try {
    if (key.algorithm && typeof key.algorithm === "object") algorithm = key.algorithm;
  } catch {}
  return {
    handle,
    type: typeof key.type === "string" && key.type ? key.type : "secret",
    extractable: key.extractable === true,
    usages: Array.isArray(key.usages) ? key.usages.map(String) : [],
    algorithm: encodeCryptoMarker(algorithm, 0),
  };
}

function encodeCryptoResultValue(value, session) {
  if (value === undefined) return { kind: "undefined" };
  if (typeof value === "boolean") return { kind: "bool", value };
  if (typeof value === "string") return { kind: "string", value };
  if (value instanceof ArrayBuffer) {
    return { kind: "bytes", base64: bytesToBase64(new Uint8Array(value)) };
  }
  if (ArrayBuffer.isView(value)) {
    return {
      kind: "bytes",
      base64: bytesToBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
    };
  }
  if (cryptoKeyValue(value)) {
    return { kind: "key", key: encodeCryptoKeyRecord(value, session) };
  }
  if (
    value &&
    typeof value === "object" &&
    cryptoKeyValue(value.publicKey) &&
    cryptoKeyValue(value.privateKey)
  ) {
    return {
      kind: "keyPair",
      publicKey: encodeCryptoKeyRecord(value.publicKey, session),
      privateKey: encodeCryptoKeyRecord(value.privateKey, session),
    };
  }
  try {
    const json = JSON.stringify(value);
    if (typeof json === "string") return { kind: "json", value: JSON.parse(json) };
  } catch {}
  return { kind: "undefined" };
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

function firstSrcsetUrl(raw) {
  const text = String(raw ?? "").trim();
  if (!text) return "";
  if (!/^data:/i.test(text)) {
    let end = text.length;
    for (let i = 0; i < text.length; i += 1) {
      if (/[\s,]/.test(text[i])) {
        end = i;
        break;
      }
    }
    return text.slice(0, end);
  }
  let i = 0;
  while (i < text.length && !/\s/.test(text[i])) i += 1;
  return text.slice(0, i).replace(/,$/, "");
}

function looksLikeSvgBytes(bytes) {
  let i = 0;
  while (i < bytes.length && i < 512 && /\s/.test(String.fromCharCode(bytes[i]))) i += 1;
  if (bytes[i] === 0x3c) {
    const head = dec.decode(bytes.subarray(i, Math.min(bytes.length, i + 256))).toLowerCase();
    return head.startsWith("<?xml") || head.startsWith("<!--") || head.startsWith("<svg");
  }
  return false;
}

function imageUrlPathname(url) {
  const raw = String(url || "").trim();
  if (!raw) return "";
  try {
    return new URL(raw).pathname.toLowerCase();
  } catch {}
  return raw.split(/[?#]/, 1)[0].toLowerCase();
}

function sniffImageContentType(bytes) {
  if (!bytes || bytes.length < 4) return "";
  if (bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
    return "image/png";
  }
  if (bytes[0] === 0xff && bytes[1] === 0xd8) return "image/jpeg";
  if (bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46) return "image/gif";
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return "image/webp";
  }
  if (bytes[0] === 0x42 && bytes[1] === 0x4d) return "image/bmp";
  return "";
}

function normalizeImageContentType(url, contentType, bytes) {
  const raw = String(contentType || "").trim();
  const essence = raw.split(";")[0].trim().toLowerCase();
  if (essence.startsWith("image/")) return raw;
  const sniffed = sniffImageContentType(bytes);
  if (sniffed) return sniffed;
  if (imageUrlPathname(url).endsWith(".svg") || looksLikeSvgBytes(bytes)) {
    return "image/svg+xml";
  }
  return raw || "application/octet-stream";
}

function resolveModuleSpecifier(spec, base) {
  try {
    return new URL(spec, base).href;
  } catch {
    return spec;
  }
}

// Self-contained so buildModuleBundle can embed it for runtime dynamic import() chunks.
function transformModuleSource(source, moduleUrl, options) {
  const code = String(source ?? "");
  const n = code.length;
  const opts = options || {};
  const collectOnly = opts.collectOnly === true;
  const specOut = Array.isArray(opts.specs) ? opts.specs : null;
  const moduleBase = String(moduleUrl || "");
  const out = collectOnly ? null : [];
  const emit = (text) => {
    if (out) out.push(text);
  };
  const pushSpec = (spec, kind) => {
    if (specOut) specOut.push({ spec: String(spec), kind });
  };
  const resolveSpec = (spec) => {
    try {
      return new URL(String(spec), moduleBase).href;
    } catch {
      return String(spec);
    }
  };
  const regexKeywords = new Set([
    "return",
    "typeof",
    "case",
    "delete",
    "void",
    "in",
    "new",
    "throw",
    "else",
    "do",
    "yield",
    "await",
    "instanceof",
  ]);
  const isIdStart = (ch) =>
    (ch >= "a" && ch <= "z") ||
    (ch >= "A" && ch <= "Z") ||
    ch === "_" ||
    ch === "$";
  const isIdPart = (ch) => isIdStart(ch) || (ch >= "0" && ch <= "9");
  const skipLineComment = (pos) => {
    pos += 2;
    while (pos < n && code[pos] !== "\n" && code[pos] !== "\r") pos += 1;
    return pos;
  };
  const skipBlockComment = (pos) => {
    const end = code.indexOf("*/", pos + 2);
    return end < 0 ? n : end + 2;
  };
  const skipTriviaAt = (pos) => {
    let p = pos;
    while (p < n) {
      const ch = code[p];
      if (/\s/.test(ch)) {
        p += 1;
        continue;
      }
      if (ch === "/" && code[p + 1] === "/") {
        p = skipLineComment(p);
        continue;
      }
      if (ch === "/" && code[p + 1] === "*") {
        p = skipBlockComment(p);
        continue;
      }
      break;
    }
    return p;
  };
  const decodeRaw = (raw) => {
    let s = "";
    for (let p = 0; p < raw.length; p += 1) {
      const ch = raw[p];
      if (ch !== "\\") {
        s += ch;
        continue;
      }
      p += 1;
      if (p >= raw.length) break;
      const esc = raw[p];
      if (esc === "n") s += "\n";
      else if (esc === "r") s += "\r";
      else if (esc === "t") s += "\t";
      else if (esc === "b") s += "\b";
      else if (esc === "f") s += "\f";
      else if (esc === "v") s += "\v";
      else if (esc === "\n") {
      } else if (esc === "\r") {
        if (raw[p + 1] === "\n") p += 1;
      } else if (esc === "x") {
        const hex = raw.slice(p + 1, p + 3);
        if (/^[0-9a-fA-F]{2}$/.test(hex)) {
          s += String.fromCharCode(parseInt(hex, 16));
          p += 2;
        } else s += "x";
      } else if (esc === "u") {
        if (raw[p + 1] === "{") {
          const end = raw.indexOf("}", p + 2);
          const hex = end >= 0 ? raw.slice(p + 2, end) : "";
          if (/^[0-9a-fA-F]+$/.test(hex)) {
            s += String.fromCodePoint(parseInt(hex, 16));
            p = end;
          }
        } else {
          const hex = raw.slice(p + 1, p + 5);
          if (/^[0-9a-fA-F]{4}$/.test(hex)) {
            s += String.fromCharCode(parseInt(hex, 16));
            p += 4;
          }
        }
      } else {
        s += esc;
      }
    }
    return s;
  };
  const readStringAt = (start) => {
    const quote = code[start];
    let j = start + 1;
    let raw = "";
    while (j < n) {
      const ch = code[j];
      if (ch === "\\") {
        raw += ch;
        if (j + 1 < n) {
          raw += code[j + 1];
          j += 2;
        } else j += 1;
        continue;
      }
      if (ch === quote) {
        j += 1;
        break;
      }
      if (ch === "\n" || ch === "\r") break;
      raw += ch;
      j += 1;
    }
    return { end: j, value: decodeRaw(raw) };
  };
  const skipTemplateAt = (start) => {
    let p = start + 1;
    while (p < n) {
      const ch = code[p];
      if (ch === "\\") {
        p += 2;
        continue;
      }
      if (ch === "`") return p + 1;
      if (ch === "$" && code[p + 1] === "{") {
        p += 2;
        let depth = 1;
        let last = "";
        while (p < n && depth > 0) {
          const c = code[p];
          if (/\s/.test(c)) {
            p += 1;
            continue;
          }
          if (c === "'" || c === '"') {
            p = readStringAt(p).end;
            last = "s";
            continue;
          }
          if (c === "`") {
            p = skipTemplateAt(p);
            last = "s";
            continue;
          }
          if (c === "/" && code[p + 1] === "/") {
            p = skipLineComment(p);
            continue;
          }
          if (c === "/" && code[p + 1] === "*") {
            p = skipBlockComment(p);
            continue;
          }
          if (c === "/" && (last === "" || "([{}=,:;!&|?+-*%^~<>".includes(last))) {
            p = skipRegexAt(p);
            last = "r";
            continue;
          }
          if (isIdStart(c)) {
            const w = readWordAt(p);
            last = regexKeywords.has(w.word) ? "" : "a";
            p = w.end;
            continue;
          }
          if (c === "{") {
            depth += 1;
            last = "{";
          } else if (c === "}") {
            depth -= 1;
            last = "}";
          } else {
            last = c;
          }
          p += 1;
        }
        continue;
      }
      p += 1;
    }
    return n;
  };
  const skipRegexAt = (start) => {
    let j = start + 1;
    let inClass = false;
    while (j < n) {
      const ch = code[j];
      if (ch === "\\") {
        j += 2;
        continue;
      }
      if (ch === "[") inClass = true;
      else if (ch === "]") inClass = false;
      else if (ch === "/" && !inClass) {
        j += 1;
        break;
      } else if (ch === "\n" || ch === "\r") break;
      j += 1;
    }
    while (j < n && isIdPart(code[j])) j += 1;
    return j;
  };
  const readWordAt = (start) => {
    if (!isIdStart(code[start])) return null;
    let j = start + 1;
    while (j < n && isIdPart(code[j])) j += 1;
    return { word: code.slice(start, j), end: j };
  };
  const findMatching = (start, open, close) => {
    let depth = 0;
    let pos = start;
    while (pos < n) {
      const ch = code[pos];
      if (ch === "'" || ch === '"') {
        pos = readStringAt(pos).end;
        continue;
      }
      if (ch === "`") {
        pos = skipTemplateAt(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "/") {
        pos = skipLineComment(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "*") {
        pos = skipBlockComment(pos);
        continue;
      }
      if (ch === open) depth += 1;
      else if (ch === close) {
        depth -= 1;
        if (depth === 0) return pos;
      }
      pos += 1;
    }
    return -1;
  };
  const parseSpecifierParts = (text) => {
    const parts = [];
    let start = 0;
    let quote = "";
    let depth = 0;
    for (let p = 0; p < text.length; p += 1) {
      const ch = text[p];
      if (quote) {
        if (ch === "\\") p += 1;
        else if (ch === quote) quote = "";
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
      if (ch === "(" || ch === "[" || ch === "{") depth += 1;
      else if (ch === ")" || ch === "]" || ch === "}") depth = Math.max(0, depth - 1);
      else if (ch === "," && depth === 0) {
        parts.push(text.slice(start, p));
        start = p + 1;
      }
    }
    parts.push(text.slice(start));
    const entries = [];
    for (const raw of parts) {
      const part = raw.trim();
      if (!part) continue;
      const m =
        /^(?:([A-Za-z_$][\w$]*)|("(?:[^"\\]|\\.)*")|('(?:[^'\\]|\\.)*'))(?:\s+as\s+(?:([A-Za-z_$][\w$]*)|("(?:[^"\\]|\\.)*")|('(?:[^'\\]|\\.)*')))?$/.exec(
          part,
        );
      if (!m) continue;
      let imported = "";
      let importedLiteral = false;
      if (m[1]) imported = m[1];
      else {
        const lit = m[2] || m[3] || "";
        imported = decodeRaw(lit.slice(1, -1));
        importedLiteral = true;
      }
      let alias = "";
      let aliasLiteral = false;
      if (m[4]) alias = m[4];
      else if (m[5] || m[6]) {
        alias = decodeRaw((m[5] || m[6] || "").slice(1, -1));
        aliasLiteral = true;
      } else if (!importedLiteral) alias = m[1] || "";
      entries.push({ imported, importedLiteral, alias, aliasLiteral });
    }
    return entries;
  };
  const skipInitializerUntil = (start, stops) => {
    let pos = start;
    let depth = 0;
    let last = "=";
    while (pos < n) {
      const ch = code[pos];
      if (ch === "'" || ch === '"') {
        pos = readStringAt(pos).end;
        last = "s";
        continue;
      }
      if (ch === "`") {
        pos = skipTemplateAt(pos);
        last = "s";
        continue;
      }
      if (ch === "/" && code[pos + 1] === "/") {
        pos = skipLineComment(pos);
        continue;
      }
      if (ch === "/" && code[pos + 1] === "*") {
        pos = skipBlockComment(pos);
        continue;
      }
      if (ch === "/" && (last === "" || "([{}=,:;!&|?+-*%^~<>".includes(last))) {
        pos = skipRegexAt(pos);
        last = "r";
        continue;
      }
      if (ch === "(" || ch === "[" || ch === "{") {
        depth += 1;
        pos += 1;
        last = ch;
        continue;
      }
      if (ch === ")" || ch === "]" || ch === "}") {
        if (depth === 0) break;
        depth -= 1;
        pos += 1;
        last = ch;
        continue;
      }
      if (depth === 0) {
        if (stops.includes(ch)) break;
        if (ch === "\n" || ch === "\r") {
          const q = skipTriviaAt(pos);
          if (q >= n) break;
          const next = code[q];
          if (!".[(*+-/%=<>&|^?!:".includes(next) && next !== "}" && next !== "]" && next !== ")") {
            break;
          }
        }
      }
      if (isIdStart(ch)) {
        const w = readWordAt(pos);
        last = regexKeywords.has(w.word) ? "" : "a";
        pos = w.end;
        continue;
      }
      if (!/\s/.test(ch)) last = ch;
      pos += 1;
    }
    return pos;
  };
  const parseBindingPattern = (start) => {
    let pos = skipTriviaAt(start);
    const names = [];
    const ch = code[pos];
    if (isIdStart(ch)) {
      const id = readWordAt(pos);
      names.push(id.word);
      pos = id.end;
    } else if (ch === "{") {
      pos = skipTriviaAt(pos + 1);
      while (pos < n && code[pos] !== "}") {
        if (code[pos] === ",") {
          pos = skipTriviaAt(pos + 1);
          continue;
        }
        if (code[pos] === "." && code[pos + 1] === "." && code[pos + 2] === ".") {
          const rest = parseBindingPattern(pos + 3);
          if (!rest) return null;
          for (const nm of rest.names) names.push(nm);
          pos = rest.pos;
        } else {
          let keyWord = null;
          if (code[pos] === '"' || code[pos] === "'") {
            pos = readStringAt(pos).end;
          } else if (code[pos] === "[") {
            const close = findMatching(pos, "[", "]");
            if (close < 0) return null;
            pos = close + 1;
          } else if (isIdStart(code[pos])) {
            const id = readWordAt(pos);
            keyWord = id.word;
            pos = id.end;
          } else {
            return null;
          }
          pos = skipTriviaAt(pos);
          if (code[pos] === ":") {
            const sub = parseBindingPattern(pos + 1);
            if (!sub) return null;
            for (const nm of sub.names) names.push(nm);
            pos = sub.pos;
          } else {
            if (!keyWord) return null;
            names.push(keyWord);
            pos = skipTriviaAt(pos);
            if (code[pos] === "=") {
              pos = skipTriviaAt(skipInitializerUntil(pos + 1, [",", "}"]));
            }
          }
        }
        pos = skipTriviaAt(pos);
        if (code[pos] === ",") pos = skipTriviaAt(pos + 1);
        else if (code[pos] === "=") {
          pos = skipTriviaAt(skipInitializerUntil(pos + 1, [",", "}"]));
        } else if (code[pos] !== "}") break;
      }
      if (code[pos] !== "}") return null;
      pos += 1;
    } else if (ch === "[") {
      pos = skipTriviaAt(pos + 1);
      while (pos < n && code[pos] !== "]") {
        if (code[pos] === ",") {
          pos = skipTriviaAt(pos + 1);
          continue;
        }
        if (code[pos] === "." && code[pos + 1] === "." && code[pos + 2] === ".") {
          pos = skipTriviaAt(pos + 3);
        }
        const sub = parseBindingPattern(pos);
        if (!sub) return null;
        for (const nm of sub.names) names.push(nm);
        pos = skipTriviaAt(sub.pos);
        if (code[pos] === ",") pos = skipTriviaAt(pos + 1);
        else if (code[pos] !== "]") break;
      }
      if (code[pos] !== "]") return null;
      pos += 1;
    } else {
      return null;
    }
    pos = skipTriviaAt(pos);
    if (code[pos] === "=") {
      pos = skipInitializerUntil(pos + 1, [",", ";"]);
      pos = skipTriviaAt(pos);
    }
    return { names, pos };
  };
  const deferredExports = [];
  const hoistedExports = [];
  const collectVarDeclNames = (keywordEnd) => {
    let pos = skipTriviaAt(keywordEnd);
    for (let guard = 0; guard < 64; guard += 1) {
      const bound = parseBindingPattern(pos);
      if (!bound || bound.names.length === 0) break;
      for (const name of bound.names) deferredExports.push([name, name]);
      pos = skipTriviaAt(bound.pos);
      if (code[pos] === ",") {
        pos = skipTriviaAt(pos + 1);
        continue;
      }
      break;
    }
  };
  const dynamicMethodAhead = (parenPos) => {
    const close = findMatching(parenPos, "(", ")");
    if (close < 0) return false;
    return code[skipTriviaAt(close + 1)] === "{";
  };
  const emitImport = (pos, end) => {
    let p = pos;
    let def = null;
    let ns = null;
    let named = null;
    let ok = true;
    if (isIdStart(code[p])) {
      const id = readWordAt(p);
      def = id.word;
      p = skipTriviaAt(id.end);
      if (code[p] === ",") p = skipTriviaAt(p + 1);
    }
    if (code[p] === "*") {
      p = skipTriviaAt(p + 1);
      const asWord = readWordAt(p);
      if (asWord && asWord.word === "as") {
        const id = readWordAt(skipTriviaAt(asWord.end));
        if (!id) ok = false;
        else {
          ns = id.word;
          p = skipTriviaAt(id.end);
        }
      } else ok = false;
    } else if (code[p] === "{") {
      const close = findMatching(p, "{", "}");
      if (close < 0) ok = false;
      else {
        named = code.slice(p + 1, close);
        p = skipTriviaAt(close + 1);
      }
    } else if (def === null) {
      ok = false;
    }
    let spec = null;
    let nextPos = end;
    if (ok) {
      const fromWord = readWordAt(p);
      if (!fromWord || fromWord.word !== "from") ok = false;
      else {
        const litPos = skipTriviaAt(fromWord.end);
        if (code[litPos] !== '"' && code[litPos] !== "'") ok = false;
        else {
          const lit = readStringAt(litPos);
          spec = lit.value;
          nextPos = lit.end;
        }
      }
    }
    if (!ok || spec === null) {
      emit("import");
      return { nextPos: end, lastSig: "a" };
    }
    const resolved = resolveSpec(spec);
    const req = `__ksReq(${JSON.stringify(resolved)})`;
    pushSpec(spec, "static");
    let text = "";
    if (def) text += `var ${def} = ${req}.default;\n`;
    if (ns) text += `var ${ns} = ${req};\n`;
    if (named !== null) {
      for (const entry of parseSpecifierParts(named)) {
        const local = entry.alias;
        if (!local || entry.aliasLiteral) continue;
        if (!/^[A-Za-z_$][\w$]*$/.test(local)) continue;
        text += `var ${local} = ${req}[${JSON.stringify(entry.imported)}];\n`;
      }
    }
    if (!text) text = `${req};\n`;
    emit(text);
    return { nextPos, lastSig: ";" };
  };
  let i = 0;
  let lastSig = "";
  while (i < n) {
    const ch = code[i];
    if (/\s/.test(ch)) {
      emit(ch);
      i += 1;
      continue;
    }
    if (ch === "/" && code[i + 1] === "/") {
      const end = skipLineComment(i);
      emit(code.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "/" && code[i + 1] === "*") {
      const end = skipBlockComment(i);
      emit(code.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "'" || ch === '"') {
      const lit = readStringAt(i);
      emit(code.slice(i, lit.end));
      i = lit.end;
      lastSig = "s";
      continue;
    }
    if (ch === "`") {
      const end = skipTemplateAt(i);
      emit(code.slice(i, end));
      i = end;
      lastSig = "s";
      continue;
    }
    if (ch === "/" && (lastSig === "" || "([{}=,:;!&|?+-*%^~<>".includes(lastSig))) {
      const end = skipRegexAt(i);
      emit(code.slice(i, end));
      i = end;
      lastSig = "r";
      continue;
    }
    if (isIdStart(ch)) {
      const wordInfo = readWordAt(i);
      const word = wordInfo.word;
      const end = wordInfo.end;
      const propertyAccess = lastSig === "." || lastSig === "#";
      if (word === "import" && !propertyAccess) {
        const p = skipTriviaAt(end);
        if (code[p] === ".") {
          const metaPos = skipTriviaAt(p + 1);
          if (code.startsWith("meta", metaPos) && !isIdPart(code[metaPos + 4])) {
            emit("__ksMeta");
            i = metaPos + 4;
            lastSig = "a";
            continue;
          }
        } else if (code[p] === "(" && !dynamicMethodAhead(p)) {
          emit("__ksDyn");
          const argPos = skipTriviaAt(p + 1);
          if (code[argPos] === '"' || code[argPos] === "'") {
            const lit = readStringAt(argPos);
            const after = skipTriviaAt(lit.end);
            if (code[after] === ")" || code[after] === ",") pushSpec(lit.value, "dynamic");
          }
          i = end;
          lastSig = "a";
          continue;
        } else if (code[p] === '"' || code[p] === "'") {
          const lit = readStringAt(p);
          const resolved = resolveSpec(lit.value);
          pushSpec(lit.value, "static");
          emit(`__ksReq(${JSON.stringify(resolved)});\n`);
          i = lit.end;
          lastSig = ";";
          continue;
        } else {
          const result = emitImport(p, end);
          i = result.nextPos;
          lastSig = result.lastSig;
          continue;
        }
      }
      if (word === "export" && !propertyAccess) {
        const p = skipTriviaAt(end);
        const next = code[p];
        if (next === "{") {
          const close = findMatching(p, "{", "}");
          if (close >= 0) {
            const entries = parseSpecifierParts(code.slice(p + 1, close));
            let pos = skipTriviaAt(close + 1);
            const fromWord = readWordAt(pos);
            if (fromWord && fromWord.word === "from") {
              const litPos = skipTriviaAt(fromWord.end);
              if (code[litPos] === '"' || code[litPos] === "'") {
                const lit = readStringAt(litPos);
                const resolved = resolveSpec(lit.value);
                const req = `__ksReq(${JSON.stringify(resolved)})`;
                pushSpec(lit.value, "static");
                let text = "";
                for (const entry of entries) {
                  const exported = entry.alias;
                  if (!exported) continue;
                  text += `__exports[${JSON.stringify(exported)}] = ${req}[${JSON.stringify(entry.imported)}];\n`;
                }
                emit(text);
                i = lit.end;
                lastSig = ";";
                continue;
              }
            }
            for (const entry of entries) {
              if (entry.importedLiteral) continue;
              if (!/^[A-Za-z_$][\w$]*$/.test(entry.imported)) continue;
              const exported = entry.alias || entry.imported;
              deferredExports.push([entry.imported, exported]);
            }
            i = close + 1;
            lastSig = ";";
            continue;
          }
        } else if (next === "*") {
          let pos = skipTriviaAt(p + 1);
          let alias = "";
          const asWord = readWordAt(pos);
          if (asWord && asWord.word === "as") {
            const aliasPos = skipTriviaAt(asWord.end);
            if (code[aliasPos] === '"' || code[aliasPos] === "'") {
              const lit = readStringAt(aliasPos);
              alias = lit.value;
              pos = skipTriviaAt(lit.end);
            } else {
              const id = readWordAt(aliasPos);
              if (!id) {
                emit("export");
                i = end;
                lastSig = "a";
                continue;
              }
              alias = id.word;
              pos = skipTriviaAt(id.end);
            }
          }
          const fromWord = readWordAt(pos);
          if (fromWord && fromWord.word === "from") {
            const litPos = skipTriviaAt(fromWord.end);
            if (code[litPos] === '"' || code[litPos] === "'") {
              const lit = readStringAt(litPos);
              const resolved = resolveSpec(lit.value);
              const req = `__ksReq(${JSON.stringify(resolved)})`;
              pushSpec(lit.value, "static");
              if (alias) {
                emit(
                  `(function(__m){__exports[${JSON.stringify(alias)}] = __m;})(${req});\n`,
                );
              } else {
                emit(
                  `(function(__m){for(var __k in __m){if(__k!=="default"&&` +
                    `Object.prototype.hasOwnProperty.call(__m,__k))` +
                    `__exports[__k]=__m[__k];}})(${req});\n`,
                );
              }
              i = lit.end;
              lastSig = ";";
              continue;
            }
          }
        } else if (isIdStart(next)) {
          const kw = readWordAt(p);
          if (kw && kw.word === "default") {
            let prefix = "__exports.default = ";
            const afterDefault = skipTriviaAt(kw.end);
            const head = readWordAt(afterDefault);
            let declName = "";
            let fnDecl = false;
            if (head && head.word === "function") {
              fnDecl = true;
              let np = skipTriviaAt(head.end);
              if (code[np] === "*") np = skipTriviaAt(np + 1);
              const id = readWordAt(np);
              if (id) declName = id.word;
            } else if (head && head.word === "class") {
              const id = readWordAt(skipTriviaAt(head.end));
              if (id) declName = id.word;
            } else if (head && head.word === "async") {
              const fn = readWordAt(skipTriviaAt(head.end));
              if (fn && fn.word === "function") {
                fnDecl = true;
                let np = skipTriviaAt(fn.end);
                if (code[np] === "*") np = skipTriviaAt(np + 1);
                const id = readWordAt(np);
                if (id) declName = id.word;
              }
            }
            if (fnDecl && declName) {
              hoistedExports.push(`__exports.default = ${declName};\n`);
              i = kw.end;
              lastSig = lastSig;
              continue;
            }
            if (declName) prefix = `var ${declName} = ${prefix}`;
            emit(prefix);
            i = kw.end;
            lastSig = "=";
            continue;
          }
          if (kw && kw.word === "async") {
            const fn = readWordAt(skipTriviaAt(kw.end));
            if (fn && fn.word === "function") {
              let np = skipTriviaAt(fn.end);
              if (code[np] === "*") np = skipTriviaAt(np + 1);
              const id = readWordAt(np);
              if (id) hoistedExports.push(`__exports[${JSON.stringify(id.word)}] = ${id.word};\n`);
              i = end;
              lastSig = lastSig;
              continue;
            }
          }
          if (
            kw &&
            (kw.word === "function" ||
              kw.word === "class" ||
              kw.word === "const" ||
              kw.word === "let" ||
              kw.word === "var")
          ) {
            if (kw.word === "function") {
              let np = skipTriviaAt(kw.end);
              if (code[np] === "*") np = skipTriviaAt(np + 1);
              const id = readWordAt(np);
              if (id) hoistedExports.push(`__exports[${JSON.stringify(id.word)}] = ${id.word};\n`);
            } else if (kw.word === "class") {
              const id = readWordAt(skipTriviaAt(kw.end));
              if (id) deferredExports.push([id.word, id.word]);
            } else {
              collectVarDeclNames(kw.end);
            }
            i = end;
            lastSig = lastSig;
            continue;
          }
        }
      }
      emit(word);
      i = end;
      lastSig = regexKeywords.has(word) ? "" : "a";
      continue;
    }
    emit(ch);
    lastSig = ch;
    i += 1;
  }
  if (out) {
    if (hoistedExports.length > 0) out.unshift(hoistedExports.join(""));
    for (const [local, exported] of deferredExports) {
      out.push(`__exports[${JSON.stringify(exported)}] = ${local};\n`);
    }
    return out.join("");
  }
  return "";
}

function moduleSourceSpecs(source, moduleUrl) {
  const specs = [];
  transformModuleSource(source, moduleUrl, { collectOnly: true, specs });
  return specs;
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

function extractModulePreloads(html, baseUrl) {
  const urls = [];
  const seen = new Set();
  for (const match of html.matchAll(/<link\b[^>]*>/gi)) {
    const attrs = tagAttrs(match[0]);
    const rel = (attrs.get("rel") || "").toLowerCase().split(/\s+/);
    if (!rel.includes("modulepreload")) continue;
    const href = (attrs.get("href") || "").trim();
    if (!href) continue;
    let url;
    try {
      url = new URL(href, baseUrl).href;
    } catch {
      continue;
    }
    if (seen.has(url)) continue;
    seen.add(url);
    urls.push(url);
  }
  return urls;
}

function buildModuleBundle(entries, defs) {
  const lines = [
    "(function(){",
    "var __ksM = {};",
    "var __ksDefs = {};",
    "var __ksLoading = {};",
    `var __ksTransform = ${transformModuleSource.toString()};`,
    "function __ksDynImport(spec, base){" +
      "var url;try{url=new URL(String(spec),base).href;}catch(e){url=String(spec);}" +
      "if(__ksDefs[url])return Promise.resolve().then(function(){return __ksReq(url);});" +
      "if(__ksLoading[url])return __ksLoading[url];" +
      "var promise=new Promise(function(resolve,reject){" +
      "var seen={};var pending=0;var failed=false;" +
      "function loadOne(u){" +
      "if(seen[u]||__ksDefs[u])return;seen[u]=true;pending+=1;" +
      "var fp;try{fp=fetch(u);}catch(e){if(!failed){failed=true;reject(e);}return;}" +
      "Promise.resolve(fp).then(function(resp){" +
      "if(!resp||resp.ok===false)throw new Error('Failed to load module '+u);" +
      "return resp.text();" +
      "}).then(function(src){" +
      "var specs=[];var body=__ksTransform(String(src||''),u,{specs:specs});" +
      "if(!__ksDefs[u]){__ksDefs[u]=function(__exports,__ksReq,__ksMeta,__ksDyn){" +
      "var fn=new Function('__exports','__ksReq','__ksMeta','__ksDyn',body);" +
      "fn(__exports,__ksReq,__ksMeta,__ksDyn);};}" +
      "for(var k=0;k<specs.length;k++){var item=specs[k];" +
      "if(!item||item.kind!=='static')continue;var dep;" +
      "try{dep=new URL(item.spec,u).href;}catch(e2){dep=item.spec;}" +
      "loadOne(dep);}" +
      "pending-=1;if(pending===0&&!failed){var ns=__ksReq(url);resolve(ns);}" +
      "},function(err){if(!failed){failed=true;reject(err);}});" +
      "}" +
      "loadOne(url);" +
      "});" +
      "__ksLoading[url]=promise;" +
      "promise.then(function(){delete __ksLoading[url];},function(){delete __ksLoading[url];});" +
      "return promise;}" +
      "function __ksReq(u){" +
      "if(__ksM[u])return __ksM[u];var e={};__ksM[u]=e;var d=__ksDefs[u];" +
      "if(d){var meta={url:u,resolve:function(s){try{return new URL(s,u).href;}catch(err){return String(s);}}};" +
      "var dyn=function(s){return __ksDynImport(s,u);};" +
      "try{d(e,__ksReq,meta,dyn);}catch(err){setTimeout(function(){throw err;},0);}}" +
      "return e;}",
  ];
  for (const [url, source] of defs) {
    const body = transformModuleSource(source, url);
    lines.push(
      `__ksDefs[${JSON.stringify(url)}] = function(__exports, __ksReq, __ksMeta, __ksDyn) {\n${body}\n};`,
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

function findCssBlockEnd(css, open) {
  let depth = 0;
  for (let i = open; i < css.length; i++) {
    if (css[i] === "{") depth++;
    else if (css[i] === "}") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return css.length;
}
function parseFontWeightToken(raw) {
  const parseOne = (token) => {
    const t = String(token || "").trim().toLowerCase();
    if (!t) return null;
    if (t === "normal") return 400;
    if (t === "bold" || t === "bolder") return 700;
    if (t === "lighter") return 300;
    const n = Number(t);
    return Number.isFinite(n) ? n : null;
  };
  const parts = String(raw || "").trim().split(/\s+/).filter(Boolean);
  if (parts.length === 2) {
    const a = parseOne(parts[0]);
    const b = parseOne(parts[1]);
    if (a !== null && b !== null) return [Math.min(a, b), Math.max(a, b)];
  }
  if (parts.length === 0) return null;
  const v = parseOne(parts.join(" "));
  return v === null ? null : [v, v];
}
function parseFontStyleToken(raw) {
  const s = String(raw || "").trim().toLowerCase();
  if (s.startsWith("italic")) return "italic";
  if (s.startsWith("oblique")) return "oblique";
  return "normal";
}
function fontFaceBlocks(css) {
  const blocks = [];
  for (const m of css.matchAll(/@font-face\s*\{/gi)) {
    const start = m.index ?? 0;
    const open = css.indexOf("{", start);
    if (open < 0) continue;
    const end = findCssBlockEnd(css, open);
    const body = css.slice(open + 1, end).replace(/\/\*[\s\S]*?\*\//g, " ");
    const familyRaw = (/font-family\s*:\s*([^;{}]+)/i.exec(body) || [])[1];
    let family = String(familyRaw || "").trim();
    family = family.split(",")[0].trim().replace(/^["']|["']$/g, "").trim();
    const weight = parseFontWeightToken((/font-weight\s*:\s*([^;{}]+)/i.exec(body) || [])[1]);
    const style = parseFontStyleToken((/font-style\s*:\s*([^;{}]+)/i.exec(body) || [])[1]);
    blocks.push({ start, end, family, weight, style });
  }
  return blocks;
}
function cssUrlKind(raw, inFontFace) {
  if (inFontFace) return "Font";
  if (/^data:font\//i.test(raw)) return "Font";
  try {
    if (FONT_EXT_RE.test(new URL(raw, "http://kitesurf.local/").pathname)) return "Font";
  } catch {}
  return "Image";
}
function isLegacyFontUrl(raw) {
  const path = String(raw ?? "")
    .trim()
    .split(/[?#]/, 1)[0]
    .toLowerCase();
  return path.endsWith(".eot") || path.endsWith(".svg");
}
function scanCssUrls(css, push) {
  const blocks = fontFaceBlocks(css);
  const faceAt = (index) => blocks.find((b) => index >= b.start && index <= b.end) || null;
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
    const face = faceAt(index);
    if (face && isLegacyFontUrl(raw)) continue;
    const kind = cssUrlKind(raw, Boolean(face));
    const meta =
      kind === "Font" && face && face.family
        ? {
            family: face.family,
            weightMin: face.weight ? face.weight[0] : 400,
            weightMax: face.weight ? face.weight[1] : 400,
            style: face.style || "normal",
          }
        : null;
    push(raw, kind, "no-cors", meta);
  }
}
function absolutizeCssUrls(css, baseUrl) {
  return String(css ?? "").replace(CSS_URL_RE, (match, dq, sq, bare) => {
    const raw = String(dq ?? sq ?? bare ?? "").trim();
    if (!raw || /^(?:data:|blob:|https?:|file:|\/\/|#)/i.test(raw)) return match;
    try {
      const abs = new URL(raw, baseUrl).href;
      return `url("${abs}")`;
    } catch {
      return match;
    }
  });
}
function applyFontMetaToContentType(contentType, meta) {
  const base = String(contentType || "").split(";")[0].trim() || "font/woff2";
  if (!meta || !meta.family) return base;
  const parts = [base];
  parts.push(`x-kitesurf-font-family=${encodeURIComponent(meta.family)}`);
  if (meta.weightMin !== undefined && meta.weightMin !== null) {
    parts.push(`x-kitesurf-font-weight-min=${encodeURIComponent(meta.weightMin)}`);
  }
  if (meta.weightMax !== undefined && meta.weightMax !== null) {
    parts.push(`x-kitesurf-font-weight-max=${encodeURIComponent(meta.weightMax)}`);
  }
  if (meta.style) parts.push(`x-kitesurf-font-style=${encodeURIComponent(meta.style)}`);
  return parts.join("; ");
}
function cleanCssCdata(text) {
  let s = String(text ?? "");
  s = s.replace(/^\s*(?:\/\*<!\[CDATA\[\*\/|<!\[CDATA\[)/i, "");
  s = s.replace(/\s*(?:\/\*\]\]>\*\/|\/\/\]\]>|\]\]>)\s*$/i, "");
  return s;
}
function stripXhtmlStyleCdata(html) {
  const text = typeof html === "string" ? html : String(html ?? "");
  if (!text || !text.includes("<![CDATA[")) return text;
  return text.replace(
    /(<style\b[^>]*>)([\s\S]*?)(<\/style\s*>)/gi,
    (match, open, body, close) => open + cleanCssCdata(body) + close,
  );
}
function charsetFromContentType(contentType) {
  const m = /charset\s*=\s*"?([^\s;"]+)"?/i.exec(String(contentType || ""));
  return m ? m[1].trim().toLowerCase() : "";
}
function bomCharsetLabel(bytes) {
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return "utf-8";
  }
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  return "";
}
function metaCharsetLabel(bytes) {
  const limit = Math.min(bytes.length, 1024);
  let head = "";
  for (let i = 0; i < limit; i += 1) {
    const b = bytes[i];
    head += b === 0 ? " " : String.fromCharCode(b);
  }
  const direct = /<meta\s+[^>]*charset\s*=\s*["']?\s*([a-z0-9][a-z0-9._:-]*)/i.exec(head);
  if (direct) return direct[1].toLowerCase();
  for (const tag of head.matchAll(/<meta\b[^>]*>/gi)) {
    const text = tag[0];
    if (!/http-equiv\s*=\s*["']?content-type/i.test(text)) continue;
    const m = /content\s*=\s*["'][^"']*charset\s*=\s*([a-z0-9][a-z0-9._:-]*)/i.exec(text);
    if (m) return m[1].toLowerCase();
  }
  return "";
}
function decodeHtmlResponseBytes(bytes, contentType) {
  const label =
    charsetFromContentType(contentType) ||
    bomCharsetLabel(bytes) ||
    metaCharsetLabel(bytes) ||
    "utf-8";
  try {
    return new TextDecoder(label).decode(bytes);
  } catch {
    try {
      return new TextDecoder("utf-8").decode(bytes);
    } catch {
      return "";
    }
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
  const push = (raw, kind, cors, meta) => {
    const value = String(raw ?? "").trim();
    if (!value) return;
    let url;
    if (/^data:/i.test(value)) {
      try {
        url = new URL(value).href;
      } catch {
        url = value;
      }
    } else {
      try {
        url = new URL(value, baseUrl).href;
      } catch {
        return;
      }
    }
    if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return;
    const key = `${kind}:${url}:${cors}:${meta && meta.family ? meta.family : ""}`;
    if (seen.has(key)) return;
    seen.add(key);
    const sub = { url, kind, cors };
    if (meta && meta.family) sub.fontFace = meta;
    out.push(sub);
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
  for (const m of html.matchAll(/<picture\b[^>]*>([\s\S]*?)<\/picture>/gi)) {
    const picture = m[1] || "";
    for (const sourceTag of picture.matchAll(/<source\b[^>]*>/gi)) {
      const attrs = tagAttrs(sourceTag[0]);
      const type = (attrs.get("type") || "").trim().toLowerCase();
      if (type && !type.startsWith("image/")) continue;
      const candidate = firstSrcsetUrl(attrs.get("srcset") || attrs.get("src") || "");
      if (!candidate) continue;
      push(candidate, "Image", attrs.has("crossorigin") ? "cors" : "no-cors");
    }
  }
  for (const m of html.matchAll(/<img\b[^>]*>/gi)) {
    const attrs = tagAttrs(m[0]);
    const candidate =
      attrs.get("src") || firstSrcsetUrl(attrs.get("srcset") || "");
    if (!candidate) continue;
    push(candidate, "Image", attrs.has("crossorigin") ? "cors" : "no-cors");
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
  // Host-side WebAssembly bridge backed by workerd's native WebAssembly engine.
  let ex = null;
  let mem = null;
  const wasmHandles = new Map();
  let wasmObjToId = new WeakMap();
  let wasmNextId = 1;
  const wasmCreationLog = new Map();
  const wasmExportHandles = new Set();
  const wasmSnapMemByKey = new Map();
  const wasmRestoreMemByKey = new Map();
  let wasmRawModuleBytesTotal = 0;
  const wasmRefSentinels = new Map();
  const wasmCbWrappers = new Map();
  const WIND_REF_SYM = Symbol("ks_wind_ref");
  const WIND_CB_SYM = Symbol("ks_wind_cb");
  const hostF64 = new Float64Array(1);
  const hostU32 = new Uint32Array(hostF64.buffer);

  let lastNumFallback = null;
  const resetWasmHostBridge = () => {
    wasmHandles.clear();
    wasmObjToId = new WeakMap();
    wasmNextId = 1;
    wasmCreationLog.clear();
    wasmExportHandles.clear();
    wasmSnapMemByKey.clear();
    wasmRestoreMemByKey.clear();
    wasmRawModuleBytesTotal = 0;
    wasmRefSentinels.clear();
    wasmCbWrappers.clear();
    lastNumFallback = null;
  };
  const registerHostObjAt = (id, v) => {
    wasmHandles.set(id, v);
    if (v !== null && (typeof v === "object" || typeof v === "function")) {
      wasmObjToId.set(v, id);
    }
  };

  const hostKindOf = (v) => {
    if (typeof v === "function") return "function";
    if (v instanceof WebAssembly.Module) return "module";
    if (v instanceof WebAssembly.Instance) return "instance";
    if (v instanceof WebAssembly.Memory) return "memory";
    if (v instanceof WebAssembly.Table) return "table";
    if (v instanceof WebAssembly.Global) return "global";
    if (typeof WebAssembly.Tag === "function" && v instanceof WebAssembly.Tag) return "tag";
    if (typeof WebAssembly.Exception === "function" && v instanceof WebAssembly.Exception) {
      return "exception";
    }
    return "object";
  };

  const registerHostObj = (v) => {
    const existing = wasmObjToId.get(v);
    if (existing) return existing;
    const id = wasmNextId++;
    wasmHandles.set(id, v);
    wasmObjToId.set(v, id);
    return id;
  };

  const encodeHostVal = (v) => {
    if (v === undefined) return { t: "u" };
    if (v === null) return { t: "nl" };
    const ty = typeof v;
    if (ty === "boolean") return { t: "b", v };
    if (ty === "bigint") return { t: "bi", v: v.toString() };
    if (ty === "string") return { t: "s", v };
    if (ty === "number") {
      if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) {
        hostF64[0] = v;
        return { t: "nb", lo: hostU32[0], hi: hostU32[1] };
      }
      return { t: "n", v };
    }
    if (Array.isArray(v)) {
      return { t: "arr", v: v.map(encodeHostVal) };
    }
    if (ty === "object" && v[WIND_REF_SYM] !== undefined) {
      return { t: "ref", id: v[WIND_REF_SYM] };
    }
    if (ty === "function" && v[WIND_CB_SYM] !== undefined) {
      return { t: "cb", id: v[WIND_CB_SYM] };
    }
    const kind = hostKindOf(v);
    const id = registerHostObj(v);
    const meta = kind === "function" ? { length: v.length, name: v.name } : null;
    return { t: "h", id, kind, meta };
  };

  const decodeCbResult = (text) => {
    const res = JSON.parse(text);
    if (!res.ok) {
      if (res.errKind === "Exception" && res.handleId) {
        throw wasmHandles.get(res.handleId);
      }
      if (res.errKind === "cb_ref" && res.refId) {
        throw decodeHostVal({ t: "ref", id: res.refId });
      }
      const Ctor =
        res.errKind === "CompileError" ? WebAssembly.CompileError :
        res.errKind === "LinkError" ? WebAssembly.LinkError :
        res.errKind === "RuntimeError" ? WebAssembly.RuntimeError :
        res.errKind === "TypeError" ? TypeError :
        res.errKind === "RangeError" ? RangeError : Error;
      throw new Ctor(res.message || "callback error");
    }
    return decodeHostVal(res.v);
  };

  const makeCbWrapper = (cbId) => {
    let fn = wasmCbWrappers.get(cbId);
    if (fn) return fn;
    fn = function (...args) {
      // Numeric fast path avoids JSON and the Wind-side dispatcher for up to four number args.
      if (typeof ex.ww_wasm_invoke_cb_num === "function" && args.length <= 4) {
        let allNum = true;
        for (let i = 0; i < args.length; i++) {
          if (typeof args[i] !== "number") {
            allNum = false;
            break;
          }
        }
        if (allNum) {
          const outPtr = ex.ww_alloc(8);
          const status = ex.ww_wasm_invoke_cb_num(
            cbId,
            args.length,
            args[0] ?? 0,
            args[1] ?? 0,
            args[2] ?? 0,
            args[3] ?? 0,
            outPtr,
          );
          if (status === 2) {
            ex.ww_dealloc(outPtr, 8);
            return undefined;
          }
          if (status === 1) {
            const num = new Float64Array(mem.buffer, outPtr, 1)[0];
            ex.ww_dealloc(outPtr, 8);
            return num;
          }
          if (status === 3) {
            const ok = ex.ww_wasm_take_cb_fallback(outPtr);
            const view = new Uint32Array(mem.buffer, outPtr, 2);
            const rPtr = view[0];
            const rLen = view[1];
            ex.ww_dealloc(outPtr, 8);
            if (!ok || !rLen) return undefined;
            const text = dec.decode(new Uint8Array(mem.buffer, rPtr, rLen));
            ex.ww_dealloc(rPtr, rLen);
            return decodeCbResult(text);
          }
          ex.ww_dealloc(outPtr, 8);
        }
      }
      const argsBytes = enc.encode(JSON.stringify(args.map(encodeHostVal)));
      const aPtr = ex.ww_alloc(argsBytes.length);
      if (argsBytes.length > 0) new Uint8Array(mem.buffer, aPtr, argsBytes.length).set(argsBytes);
      const outPtr = ex.ww_alloc(8);
      const ok = ex.ww_wasm_invoke_cb(cbId, aPtr, argsBytes.length, outPtr);
      ex.ww_dealloc(aPtr, argsBytes.length);
      const view = new Uint32Array(mem.buffer, outPtr, 2);
      const rPtr = view[0];
      const rLen = view[1];
      ex.ww_dealloc(outPtr, 8);
      if (!ok || !rLen) return undefined;
      const text = dec.decode(new Uint8Array(mem.buffer, rPtr, rLen));
      ex.ww_dealloc(rPtr, rLen);
      return decodeCbResult(text);
    };
    fn[WIND_CB_SYM] = cbId;
    wasmCbWrappers.set(cbId, fn);
    return fn;
  };

  const decodeHostVal = (d) => {
    if (!d || typeof d !== "object") return undefined;
    switch (d.t) {
      case "u": return undefined;
      case "nl": return null;
      case "b": return !!d.v;
      case "n": return d.v;
      case "nb":
        hostU32[0] = d.lo >>> 0;
        hostU32[1] = d.hi >>> 0;
        return hostF64[0];
      case "bi": return BigInt(d.v);
      case "s": return d.v;
      case "h": return wasmHandles.get(d.id);
      case "cb": return makeCbWrapper(d.id);
      case "ref": {
        let s = wasmRefSentinels.get(d.id);
        if (!s) {
          s = { [WIND_REF_SYM]: d.id };
          wasmRefSentinels.set(d.id, s);
        }
        return s;
      }
      case "arr": return d.v.map(decodeHostVal);
      default: return undefined;
    }
  };

  const decodeDescriptor = (desc) => {
    const out = {};
    for (const [k, v] of Object.entries(desc || {})) {
      out[k] = decodeHostVal(v);
    }
    return out;
  };

  const encodeHostError = (err) => {
    if (typeof WebAssembly.Exception === "function" && err instanceof WebAssembly.Exception) {
      return { ok: false, errKind: "Exception", handleId: registerHostObj(err) };
    }
    if (err && typeof err === "object" && err[WIND_REF_SYM] !== undefined) {
      return { ok: false, errKind: "cb_ref", refId: err[WIND_REF_SYM], message: "" };
    }
    const errKind =
      err instanceof WebAssembly.CompileError ? "CompileError" :
      err instanceof WebAssembly.LinkError ? "LinkError" :
      err instanceof WebAssembly.RuntimeError ? "RuntimeError" :
      err instanceof TypeError ? "TypeError" :
      err instanceof RangeError ? "RangeError" : "Error";
    return {
      ok: false,
      errKind,
      message: err && err.message !== undefined ? String(err.message) : String(err),
    };
  };

  const ww_wasm_host_call = (reqPtr, reqLen, binPtr, binLen, outPairPtr) => {
    let reply;
    try {
      const reqText = dec.decode(new Uint8Array(mem.buffer, reqPtr, reqLen));
      const req = JSON.parse(reqText);
      switch (req.op) {
        case "validate": {
          const bytes = new Uint8Array(mem.buffer, binPtr, binLen).slice();
          reply = { ok: true, v: WebAssembly.validate(bytes) };
          break;
        }
        case "new_module": {
          const bytes = new Uint8Array(mem.buffer, binPtr, binLen).slice();
          const matched = matchBakedWasmEntryByBytes(bytes);
          const mod = matched ? matched.mod : new WebAssembly.Module(bytes);
          const id = registerHostObj(mod);
          if (!wasmCreationLog.has(id)) {
            let rawBytes = null;
            if (!matched && wasmRawModuleBytesTotal + bytes.byteLength <= MAX_HOT_SWAP_RAW_WASM_BYTES) {
              rawBytes = bytes;
              wasmRawModuleBytesTotal += bytes.byteLength;
            }
            wasmCreationLog.set(id, {
              kind: "module",
              id,
              bakeUrl: matched ? matched.bakeUrl : null,
              rawBytes,
            });
          }
          reply = { ok: true, id, imports: WebAssembly.Module.imports(mod) };
          break;
        }
        case "mod_exports": {
          const mod = wasmHandles.get(req.id);
          reply = {
            ok: true,
            exports: WebAssembly.Module.exports(mod).filter(
              (e) => !e.name.startsWith(WASM_SNAP_EXPORT_PREFIX),
            ),
          };
          break;
        }
        case "mod_imports": {
          const mod = wasmHandles.get(req.id);
          reply = { ok: true, imports: WebAssembly.Module.imports(mod) };
          break;
        }
        case "mod_custom_sections": {
          const mod = wasmHandles.get(req.id);
          const secs = WebAssembly.Module.customSections(mod, req.name);
          reply = { ok: true, sections: secs.map((ab) => bytesToBase64(new Uint8Array(ab))) };
          break;
        }
        case "new_instance": {
          const mod = wasmHandles.get(req.modId);
          const importObj = Object.create(null);
          for (const imp of req.imports || []) {
            if (!importObj[imp.module]) importObj[imp.module] = Object.create(null);
            importObj[imp.module][imp.name] = decodeHostVal(imp.val);
          }
          const inst = new WebAssembly.Instance(mod, importObj);
          const id = registerHostObj(inst);
          const exportsList = [];
          const snapExports = [];
          for (const [name, val] of Object.entries(inst.exports)) {
            if (name.startsWith(WASM_SNAP_EXPORT_PREFIX)) {
              snapExports.push({ name, obj: val });
              continue;
            }
            const kind = hostKindOf(val);
            const eid = registerHostObj(val);
            wasmExportHandles.add(eid);
            const meta = kind === "function" ? { length: val.length, name: val.name } : null;
            exportsList.push({ name, id: eid, kind, meta });
          }
          wasmCreationLog.set(id, {
            kind: "instance",
            id,
            modId: req.modId,
            imports: req.imports || [],
            exports: exportsList.map((e) => ({ name: e.name, id: e.id })),
            snapExports,
          });
          reply = { ok: true, id, exports: exportsList };
          break;
        }
        case "take_last_call": {
          reply = lastNumFallback ?? { ok: true, v: { t: "u" } };
          lastNumFallback = null;
          break;
        }
        case "call_fn": {
          const fn = wasmHandles.get(req.id);
          const args = (req.args || []).map(decodeHostVal);
          const ret = fn.apply(undefined, args);
          reply = { ok: true, v: encodeHostVal(ret) };
          break;
        }
        case "new_memory": {
          const m = new WebAssembly.Memory(decodeDescriptor(req.desc));
          const id = registerHostObj(m);
          wasmCreationLog.set(id, { kind: "memory", id, desc: req.desc, resizable: false });
          reply = { ok: true, id };
          break;
        }
        case "mem_len": {
          const m = wasmHandles.get(req.id);
          reply = { ok: true, len: m.buffer.byteLength };
          break;
        }
        case "mem_read": {
          const m = wasmHandles.get(req.id);
          const src = new Uint8Array(m.buffer);
          const n = Math.min(binLen, src.byteLength);
          if (n > 0) new Uint8Array(mem.buffer, binPtr, n).set(src.subarray(0, n));
          reply = { ok: true, len: n };
          break;
        }
        case "mem_write": {
          const m = wasmHandles.get(req.id);
          const dst = new Uint8Array(m.buffer);
          const n = Math.min(binLen, dst.byteLength);
          if (n > 0) dst.set(new Uint8Array(mem.buffer, binPtr, n));
          reply = { ok: true, len: n };
          break;
        }
        case "mem_grow": {
          const m = wasmHandles.get(req.id);
          reply = { ok: true, v: encodeHostVal(m.grow(decodeHostVal(req.delta))) };
          break;
        }
        case "mem_to_fixed": {
          const m = wasmHandles.get(req.id);
          if (typeof m.toFixedLengthBuffer === "function") m.toFixedLengthBuffer();
          const rec = wasmCreationLog.get(req.id);
          if (rec && rec.kind === "memory") rec.resizable = false;
          reply = { ok: true };
          break;
        }
        case "mem_to_resizable": {
          const m = wasmHandles.get(req.id);
          if (typeof m.toResizableBuffer === "function") m.toResizableBuffer();
          const rec = wasmCreationLog.get(req.id);
          if (rec && rec.kind === "memory") rec.resizable = true;
          reply = { ok: true };
          break;
        }
        case "new_table": {
          const desc = decodeDescriptor(req.desc);
          const t = req.hasValue
            ? new WebAssembly.Table(desc, decodeHostVal(req.value))
            : new WebAssembly.Table(desc);
          const id = registerHostObj(t);
          wasmCreationLog.set(id, {
            kind: "table",
            id,
            desc: req.desc,
            hasValue: !!req.hasValue,
            value: req.hasValue ? req.value : null,
          });
          reply = { ok: true, id };
          break;
        }
        case "table_len": {
          const t = wasmHandles.get(req.id);
          reply = { ok: true, v: encodeHostVal(t.length) };
          break;
        }
        case "table_get": {
          const t = wasmHandles.get(req.id);
          reply = { ok: true, v: encodeHostVal(t.get(decodeHostVal(req.index))) };
          break;
        }
        case "table_set": {
          const t = wasmHandles.get(req.id);
          const idx = decodeHostVal(req.index);
          if (req.hasValue) t.set(idx, decodeHostVal(req.value));
          else t.set(idx);
          reply = { ok: true };
          break;
        }
        case "table_grow": {
          const t = wasmHandles.get(req.id);
          const delta = decodeHostVal(req.delta);
          const prev = req.hasValue ? t.grow(delta, decodeHostVal(req.value)) : t.grow(delta);
          reply = { ok: true, v: encodeHostVal(prev) };
          break;
        }
        case "new_global": {
          const desc = decodeDescriptor(req.desc);
          const g = req.hasValue
            ? new WebAssembly.Global(desc, decodeHostVal(req.value))
            : new WebAssembly.Global(desc);
          const id = registerHostObj(g);
          wasmCreationLog.set(id, {
            kind: "global",
            id,
            desc: req.desc,
            hasValue: !!req.hasValue,
            value: req.hasValue ? req.value : null,
          });
          reply = { ok: true, id };
          break;
        }
        case "global_get": {
          const g = wasmHandles.get(req.id);
          reply = { ok: true, v: encodeHostVal(g.value) };
          break;
        }
        case "global_set": {
          const g = wasmHandles.get(req.id);
          g.value = decodeHostVal(req.value);
          reply = { ok: true };
          break;
        }
        case "new_tag": {
          const tag = new WebAssembly.Tag(decodeDescriptor(req.desc));
          const id = registerHostObj(tag);
          wasmCreationLog.set(id, { kind: "tag", id, desc: req.desc });
          reply = { ok: true, id };
          break;
        }
        case "new_exception": {
          const tag = wasmHandles.get(req.tagId);
          const payload = (req.payload || []).map(decodeHostVal);
          const exc = req.traceStack
            ? new WebAssembly.Exception(tag, payload, { traceStack: true })
            : new WebAssembly.Exception(tag, payload);
          const id = registerHostObj(exc);
          wasmCreationLog.set(id, {
            kind: "exception",
            id,
            tagId: req.tagId,
            payload: req.payload || [],
            traceStack: !!req.traceStack,
          });
          reply = { ok: true, id };
          break;
        }
        case "exc_is": {
          const exc = wasmHandles.get(req.id);
          const tag = wasmHandles.get(req.tagId);
          reply = { ok: true, v: exc.is(tag) };
          break;
        }
        case "exc_get_arg": {
          const exc = wasmHandles.get(req.id);
          const tag = wasmHandles.get(req.tagId);
          reply = { ok: true, v: encodeHostVal(exc.getArg(tag, req.index)) };
          break;
        }
        case "exc_stack": {
          const exc = wasmHandles.get(req.id);
          reply = { ok: true, v: typeof exc.stack === "string" ? exc.stack : null };
          break;
        }
        default:
          reply = { ok: false, errKind: "TypeError", message: "unknown wasm op: " + req.op };
      }
    } catch (err) {
      reply = encodeHostError(err);
    }
    const outBytes = enc.encode(JSON.stringify(reply));
    const resPtr = ex.ww_alloc(outBytes.length);
    if (outBytes.length > 0) new Uint8Array(mem.buffer, resPtr, outBytes.length).set(outBytes);
    const pair = new Uint32Array(mem.buffer, outPairPtr, 2);
    pair[0] = resPtr;
    pair[1] = outBytes.length;
    return 1;
  };

  const ww_wasm_call_num = (fnId, argc, a0, a1, a2, a3, outF64Ptr) => {
    const fn = wasmHandles.get(fnId);
    try {
      const ret =
        argc === 0 ? fn() :
        argc === 1 ? fn(a0) :
        argc === 2 ? fn(a0, a1) :
        argc === 3 ? fn(a0, a1, a2) :
        fn(a0, a1, a2, a3);
      if (typeof ret === "number") {
        new Float64Array(mem.buffer, outF64Ptr, 1)[0] = ret;
        return 1;
      }
      if (ret === undefined) return 2;
      lastNumFallback = { ok: true, v: encodeHostVal(ret) };
      return 0;
    } catch (err) {
      lastNumFallback = encodeHostError(err);
      return 0;
    }
  };

  const ww_wasm_mem_sync = (id, dir, offset, ptr, len) => {
    const m = wasmHandles.get(id);
    if (!m) return 0xffffffff;
    const hBuf = m.buffer;
    const hLen = hBuf.byteLength;
    if (dir === 2) return hLen;
    const off = offset >>> 0;
    const n = len >>> 0;
    if (off + n > hLen) return 0xffffffff;
    if (n > 0) {
      const wView = new Uint8Array(mem.buffer, ptr >>> 0, n);
      const hView = new Uint8Array(hBuf, off, n);
      if (dir === 0) wView.set(hView);
      else hView.set(wView);
    }
    return hLen;
  };

  const instance = new WebAssembly.Instance(wasmModule, {
    env: { ww_wasm_host_call, ww_wasm_call_num, ww_wasm_mem_sync },
  });
  ex = instance.exports;
  mem = ex.memory;
  const writeBytes = (bytes) => {
    const ptr = ex.ww_alloc(bytes.length);
    if (bytes.length > 0) new Uint8Array(mem.buffer, ptr, bytes.length).set(bytes);
    return ptr;
  };
  const readResult = (len) => {
    if (!len) return new Uint8Array(0);
    return new Uint8Array(mem.buffer, ex.ww_result_ptr(), len).slice();
  };
  const readJsonResult = (len, fallback) => {
    if (!len) return fallback;
    try {
      return JSON.parse(dec.decode(readResult(len)));
    } catch {
      return fallback;
    }
  };
  // Shader instances and their indirect-table slots outlive linear memory: a live hot-swap
  // restores memory bytes and only re-registers these slots against the restored Gale registry.
  const installedGaleSlots = [];
  let jsGaleLearning = false;
  let jsGaleLinked = false;
  const registerGaleSlot = (digest, slot, inputs, uniforms) => {
    const db = enc.encode(String(digest ?? ""));
    const dp = writeBytes(db);
    ex.ww_gale_register_slot(dp, db.length, slot, inputs, uniforms);
    ex.ww_dealloc(dp, db.length);
  };
  const installGaleShaders = () => {
    if (typeof ex.ww_gale_register_slot !== "function") return 0;
    if (installedGaleSlots.length > 0) {
      let reRegistered = 0;
      for (const entry of installedGaleSlots) {
        try {
          registerGaleSlot(entry.digest, entry.slot, entry.inputs, entry.uniforms);
          reRegistered += 1;
        } catch (err) {
          console.warn(
            "[gale-aot] re-register failed:",
            String(entry.digest ?? "").slice(0, 12),
            err,
          );
        }
      }
      return reRegistered;
    }
    if (
      !Array.isArray(galeManifest) ||
      galeManifest.length === 0 ||
      !ex.__indirect_function_table
    ) {
      return 0;
    }
    const galeImports = {
      env: {
        memory: ex.memory,
        ...(ex.webgl_gale_sample_2d_16
          ? { webgl_gale_sample_2d_16: ex.webgl_gale_sample_2d_16 }
          : {}),
        ...(ex.webgl_gale_sample_cube_16
          ? { webgl_gale_sample_cube_16: ex.webgl_gale_sample_cube_16 }
          : {}),
        ...(ex.webgl_gale_pow_16 ? { webgl_gale_pow_16: ex.webgl_gale_pow_16 } : {}),
      },
    };
    let slotsRegistered = 0;
    for (const { digest, inputs, uniforms, mod } of galeManifest) {
      try {
        const sInst = new WebAssembly.Instance(mod, galeImports);
        const shade = sInst.exports?.shade_batch;
        if (typeof shade !== "function") continue;
        const slot = ex.__indirect_function_table.grow(1);
        ex.__indirect_function_table.set(slot, shade);
        const digestText = String(digest ?? "");
        registerGaleSlot(digestText, slot, inputs, uniforms);
        installedGaleSlots.push({ digest: digestText, slot, inputs, uniforms });
        slotsRegistered += 1;
      } catch (err) {
        console.warn("[gale-aot] instantiate failed:", String(digest ?? "").slice(0, 12), err);
      }
    }
    return slotsRegistered;
  };
  installGaleShaders();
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
  const decodeLoadResult = (len) => {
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
  };
  const streamLoadPage = (urlPtr, urlLen, html, runFlag, paintFlag) => {
    if (ex.ww_parse_begin(urlPtr, urlLen) !== 0) return 0;
    const scratchLen = STREAM_PARSE_CHUNK;
    const scratchPtr = ex.ww_alloc(scratchLen);
    try {
      const total = html.length;
      let start = 0;
      while (start < total) {
        let end = Math.min(start + STREAM_PARSE_CHUNK, total);
        if (end < total && end - start > 1) {
          const code = html.charCodeAt(end - 1);
          if (code >= 0xd800 && code <= 0xdbff) end -= 1;
        }
        const piece = html.slice(start, end);
        let offset = 0;
        while (offset < piece.length) {
          const slice = offset === 0 ? piece : piece.slice(offset);
          const view = new Uint8Array(mem.buffer, scratchPtr, scratchLen);
          const encoded = enc.encodeInto(slice, view);
          if (encoded.written > 0 && ex.ww_parse_chunk(scratchPtr, encoded.written) !== 0) {
            return 0;
          }
          if (encoded.read <= 0) break;
          offset += encoded.read;
        }
        start = end;
      }
      return ex.ww_parse_finish(runFlag, paintFlag);
    } finally {
      ex.ww_dealloc(scratchPtr, scratchLen);
    }
  };
  return {
    resetWasmHostBridge,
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
      const up = writeBytes(u);
      const runFlag = runScripts ? 1 : 0;
      const paintFlag = paint ? 1 : 0;
      let len = 0;
      if (
        typeof html === "string" &&
        html.length > STREAM_PARSE_THRESHOLD &&
        typeof ex.ww_parse_begin === "function"
      ) {
        len = streamLoadPage(up, u.length, html, runFlag, paintFlag);
      }
      if (!len) {
        const h = enc.encode(html);
        const hp = writeBytes(h);
        len = ex.ww_load_page(up, u.length, hp, h.length, runFlag, paintFlag);
        ex.ww_dealloc(hp, h.length);
      }
      ex.ww_dealloc(up, u.length);
      return decodeLoadResult(len);
    },
    renderKsc0() {
      return readResult(ex.ww_render_ksc0());
    },
    takeLastScene() {
      return readResult(ex.ww_take_last_scene());
    },
    cdp,
    memoryBytes() {
      return mem.buffer.byteLength;
    },
    allocStats() {
      const liveBytes =
        typeof ex.ww_alloc_live_bytes === "function" ? ex.ww_alloc_live_bytes() : 0;
      const peakBytes =
        typeof ex.ww_alloc_peak_bytes === "function" ? ex.ww_alloc_peak_bytes() : 0;
      return { liveBytes, peakBytes };
    },
    takeGaleEmitted() {
      if (typeof ex.ww_gale_take_emitted !== "function") return [];
      const parsed = readJsonResult(ex.ww_gale_take_emitted(), []);
      return Array.isArray(parsed) ? parsed : [];
    },
    galeStats() {
      if (typeof ex.ww_gale_stats !== "function") return { attached: 0 };
      const parsed = readJsonResult(ex.ww_gale_stats(), {});
      return parsed && typeof parsed === "object" && !Array.isArray(parsed)
        ? parsed
        : { attached: 0 };
    },
    hasJsGale() {
      return typeof ex.ww_js_gale_compile === "function";
    },
    isJsGaleLearning() {
      return jsGaleLearning;
    },
    startJsGaleLearn() {
      if (typeof ex.ww_js_gale_learn !== "function") return false;
      const rc = ex.ww_js_gale_learn();
      if (rc === 0) {
        jsGaleLearning = true;
        return true;
      }
      return false;
    },
    isJsGaleLinked() {
      return jsGaleLinked;
    },
    jsGaleStats() {
      if (typeof ex.ww_js_gale_stats !== "function") return "";
      return dec.decode(readResult(ex.ww_js_gale_stats()));
    },
    compileGaleJs(bits = 15) {
      if (typeof ex.ww_js_gale_compile !== "function") {
        return { ok: false, entries: 0, error: "js gale unavailable" };
      }
      const started = Date.now();
      const rc = ex.ww_js_gale_compile(Number(bits) || 15);
      if (rc < 0) {
        const err = dec.decode(readResult(-rc - 1));
        ex.ww_js_gale_clear();
        return { ok: false, entries: 0, error: err, memBytes: ex.memory.buffer.byteLength };
      }
      const entries = rc;
      let wasm = new Uint8Array(0);
      let meta = new Uint8Array(0);
      const log = dec.decode(readResult(ex.ww_js_gale_result(2)));
      if (entries > 0) {
        wasm = readResult(ex.ww_js_gale_result(0));
        meta = readResult(ex.ww_js_gale_result(1));
      }
      ex.ww_js_gale_clear();
      return {
        ok: true,
        entries,
        wasm,
        meta,
        log,
        compileMs: Date.now() - started,
        memBytes: ex.memory.buffer.byteLength,
      };
    },
    growMemoryTo(bytes) {
      const targetBytes = Math.max(0, Math.floor(Number(bytes) || 0));
      const currentBytes = ex.memory.buffer.byteLength;
      if (targetBytes > currentBytes) {
        ex.memory.grow(Math.ceil((targetBytes - currentBytes) / 65536));
      }
      return ex.memory.buffer.byteLength;
    },
    readMemoryChunk(offset, length) {
      const buffer = ex.memory.buffer;
      const start = Math.max(0, Math.floor(Number(offset) || 0));
      if (start >= buffer.byteLength) return { zero: true, length: 0 };
      const size = Math.max(
        0,
        Math.min(Math.floor(Number(length) || 0), buffer.byteLength - start),
      );
      if (size === 0) return { zero: true, length: 0 };
      if ((start & 3) === 0 && (size & 3) === 0) {
        const words = new Uint32Array(buffer, start, size >>> 2);
        let allZero = true;
        for (let i = 0; i < words.length; i++) {
          if (words[i] !== 0) {
            allZero = false;
            break;
          }
        }
        if (allZero) return { zero: true, length: size };
      }
      return { bytes: new Uint8Array(buffer, start, size).slice(), length: size };
    },
    writeMemoryChunk(offset, bytes) {
      const data =
        bytes instanceof Uint8Array
          ? bytes
          : ArrayBuffer.isView(bytes)
            ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
            : bytes instanceof ArrayBuffer
              ? new Uint8Array(bytes)
              : Array.isArray(bytes)
                ? Uint8Array.from(bytes)
                : new Uint8Array(0);
      const start = Math.floor(Number(offset) || 0);
      const buffer = ex.memory.buffer;
      if (!Number.isFinite(start) || start < 0 || start + data.byteLength > buffer.byteLength) {
        return false;
      }
      new Uint8Array(buffer, start, data.byteLength).set(data);
      return true;
    },
    finishMemoryRestore(galeJsMeta) {
      const hasReattach = typeof ex.ww_gale_reattach_all === "function";
      let reattached = 0;
      try {
        installGaleShaders();
        if (hasReattach) reattached = Number(ex.ww_gale_reattach_all()) || 0;
      } catch (err) {
        console.warn("[gale-aot] reattach failed:", err);
      }
      let jsLinked = false;
      let jsEntries = 0;
      let jsError = "";
      if (
        galeJsManifest &&
        galeJsManifest.mod &&
        galeJsManifest.entries > 0 &&
        galeJsMeta &&
        ex.__indirect_function_table &&
        typeof ex.ww_js_gale_link_live === "function"
      ) {
        try {
          const metaBytes =
            galeJsMeta instanceof Uint8Array
              ? galeJsMeta
              : ArrayBuffer.isView(galeJsMeta)
                ? new Uint8Array(galeJsMeta.buffer, galeJsMeta.byteOffset, galeJsMeta.byteLength)
                : galeJsMeta instanceof ArrayBuffer
                  ? new Uint8Array(galeJsMeta)
                  : Array.isArray(galeJsMeta)
                    ? Uint8Array.from(galeJsMeta)
                    : new Uint8Array(0);
          if (metaBytes.byteLength > 0) {
            const table = ex.__indirect_function_table;
            const base = table.grow(galeJsManifest.entries);
            const env = {
              memory: ex.memory,
              table,
              base: new WebAssembly.Global({ value: "i32" }, base),
            };
            const missing = [];
            for (const { name } of WebAssembly.Module.imports(galeJsManifest.mod)) {
              if (name in env) continue;
              if (name in ex) env[name] = ex[name];
              else missing.push(name);
            }
            if (missing.length > 0) {
              jsError = `missing wasm imports: ${missing.slice(0, 8).join(", ")}`;
              console.warn("[gale-js] instantiate failed:", jsError);
            } else {
              new WebAssembly.Instance(galeJsManifest.mod, { env });
              const mp = writeBytes(metaBytes);
              const rc = ex.ww_js_gale_link_live(mp, metaBytes.length, base, 0);
              ex.ww_dealloc(mp, metaBytes.length);
              if (rc === 0) {
                jsGaleLinked = true;
                jsLinked = true;
                jsEntries = galeJsManifest.entries;
              } else {
                jsError = rc < 0 ? dec.decode(readResult(-rc - 1)) : `rc=${rc}`;
                console.warn("[gale-js] link_live refused:", jsError);
              }
            }
          }
        } catch (err) {
          jsError = err instanceof Error ? err.message : String(err);
          console.warn("[gale-js] link_live failed:", err);
        }
      }
      return { ok: hasReattach || jsLinked, reattached, jsLinked, jsEntries, jsError };
    },
    wasmHandleCount() {
      return wasmHandles.size;
    },
    snapshotWasmState() {
      wasmSnapMemByKey.clear();
      if (wasmHandles.size === 0) {
        return {
          ok: true,
          nextId: wasmNextId,
          records: [],
          memories: [],
          globals: [],
          tables: [],
          tableFns: [],
          extraModules: [],
          usedBakeUrls: [],
          totalMemoryBytes: 0,
        };
      }
      const encodeSnapVal = (v) => {
        if (v === undefined) return { ok: true, v: { t: "u" } };
        if (v === null) return { ok: true, v: { t: "nl" } };
        const ty = typeof v;
        if (ty === "boolean") return { ok: true, v: { t: "b", v } };
        if (ty === "bigint") return { ok: true, v: { t: "bi", v: v.toString() } };
        if (ty === "string") return { ok: true, v: { t: "s", v } };
        if (ty === "number") {
          if (Number.isNaN(v) || !Number.isFinite(v) || Object.is(v, -0)) {
            hostF64[0] = v;
            return { ok: true, v: { t: "nb", lo: hostU32[0], hi: hostU32[1] } };
          }
          return { ok: true, v: { t: "n", v } };
        }
        if (ty === "object" && v[WIND_REF_SYM] !== undefined) {
          return { ok: true, v: { t: "ref", id: v[WIND_REF_SYM] } };
        }
        if (ty === "function" && v[WIND_CB_SYM] !== undefined) {
          return { ok: true, v: { t: "cb", id: v[WIND_CB_SYM] } };
        }
        const id = wasmObjToId.get(v);
        if (id !== undefined) return { ok: true, v: { t: "h", id } };
        return { ok: false, reason: `untracked ${hostKindOf(v)} value` };
      };

      const seenMem = new WeakSet();
      const seenGlobal = new WeakSet();
      const seenTable = new WeakSet();
      const memories = [];
      const globals = [];
      const tables = [];
      const tableObjs = [];
      let totalMemoryBytes = 0;

      const addMemory = (key, m, resizable) => {
        if (seenMem.has(m)) return null;
        seenMem.add(m);
        if (typeof SharedArrayBuffer === "function" && m.buffer instanceof SharedArrayBuffer) {
          return "shared memory";
        }
        const byteLength = m.buffer.byteLength;
        totalMemoryBytes += byteLength;
        if (totalMemoryBytes > MAX_HOT_SWAP_WASM_MEM_BYTES) {
          return `wasm memory ${totalMemoryBytes} exceeds cap`;
        }
        wasmSnapMemByKey.set(key, m);
        memories.push({ key, byteLength, resizable: !!resizable });
        return null;
      };
      const addGlobal = (key, g) => {
        if (seenGlobal.has(g)) return null;
        seenGlobal.add(g);
        let val;
        try {
          val = g.value;
        } catch {
          return "unreadable global (e.g. v128)";
        }
        let mutable = false;
        try {
          g.value = val;
          mutable = true;
        } catch {
          mutable = false;
        }
        if (!mutable) return null;
        const encVal = encodeSnapVal(val);
        if (!encVal.ok) return `global ${key}: ${encVal.reason}`;
        globals.push({ key, value: encVal.v });
        return null;
      };
      const addTable = (key, t) => {
        if (seenTable.has(t)) return null;
        seenTable.add(t);
        tableObjs.push({ key, t });
        const entries = [];
        for (let i = 0; i < t.length; i++) {
          let el;
          try {
            el = t.get(i);
          } catch {
            return `unreadable table slot ${key}[${i}]`;
          }
          if (el === null || el === undefined) {
            entries.push([i, { t: "nl" }]);
            continue;
          }
          const encVal = encodeSnapVal(el);
          if (encVal.ok) {
            entries.push([i, encVal.v]);
          } else if (typeof el === "function") {
            entries.push([i, { t: "keep_fn" }]);
          } else {
            return `table ${key}[${i}]: ${encVal.reason}`;
          }
        }
        tables.push({ key, length: t.length, entries });
        return null;
      };

      const sortedIds = [...wasmCreationLog.keys()].sort((a, b) => a - b);
      const instantiatedModIds = new Set();
      for (const id of sortedIds) {
        const rec = wasmCreationLog.get(id);
        if (rec.kind === "instance") instantiatedModIds.add(rec.modId);
      }
      const records = [];
      const extraModules = [];
      const usedBakeUrls = [];
      const usedBakeSet = new Set();

      for (const id of sortedIds) {
        const rec = wasmCreationLog.get(id);
        if (rec.kind === "module") {
          if (rec.bakeUrl) {
            const meta = bakedWasmSnapMeta?.[rec.bakeUrl];
            if (meta?.unsupportedReason) {
              return { ok: false, reason: `baked module ${rec.bakeUrl}: ${meta.unsupportedReason}` };
            }
            if (instantiatedModIds.has(id) && !usedBakeSet.has(rec.bakeUrl)) {
              usedBakeSet.add(rec.bakeUrl);
              usedBakeUrls.push(rec.bakeUrl);
            }
            records.push({ kind: "module", id, bakeUrl: rec.bakeUrl });
          } else {
            if (!rec.rawBytes) {
              return { ok: false, reason: "dynamic wasm module exceeds byte cap" };
            }
            const info = inspectDynamicWasmModule(rec.rawBytes);
            if (info.unsupportedReason) {
              return { ok: false, reason: `dynamic wasm: ${info.unsupportedReason}` };
            }
            if (instantiatedModIds.has(id) && info.hasUnexportedState) {
              return { ok: false, reason: "dynamic wasm has unexported state" };
            }
            const extraKey = `extra:${id}`;
            extraModules.push({ key: extraKey, bytes: rec.rawBytes });
            records.push({ kind: "module", id, extraKey });
          }
        } else if (rec.kind === "memory") {
          const err = addMemory(`h:${id}`, wasmHandles.get(id), rec.resizable);
          if (err) return { ok: false, reason: err };
          records.push({ kind: "memory", id, desc: rec.desc, resizable: !!rec.resizable });
        } else if (rec.kind === "table") {
          const err = addTable(`h:${id}`, wasmHandles.get(id));
          if (err) return { ok: false, reason: err };
          records.push({
            kind: "table",
            id,
            desc: rec.desc,
            hasValue: rec.hasValue,
            value: rec.value,
          });
        } else if (rec.kind === "global") {
          const err = addGlobal(`h:${id}`, wasmHandles.get(id));
          if (err) return { ok: false, reason: err };
          records.push({
            kind: "global",
            id,
            desc: rec.desc,
            hasValue: rec.hasValue,
            value: rec.value,
          });
        } else if (rec.kind === "tag") {
          records.push({ kind: "tag", id, desc: rec.desc });
        } else if (rec.kind === "exception") {
          records.push({
            kind: "exception",
            id,
            tagId: rec.tagId,
            payload: rec.payload,
            traceStack: rec.traceStack,
          });
        } else if (rec.kind === "instance") {
          for (const exEntry of rec.exports) {
            const obj = wasmHandles.get(exEntry.id);
            let err = null;
            if (obj instanceof WebAssembly.Memory) err = addMemory(`h:${exEntry.id}`, obj, false);
            else if (obj instanceof WebAssembly.Global) err = addGlobal(`h:${exEntry.id}`, obj);
            else if (obj instanceof WebAssembly.Table) err = addTable(`h:${exEntry.id}`, obj);
            if (err) return { ok: false, reason: err };
          }
          for (const se of rec.snapExports || []) {
            const key = `s:${id}:${se.name}`;
            let err = null;
            if (se.obj instanceof WebAssembly.Memory) err = addMemory(key, se.obj, false);
            else if (se.obj instanceof WebAssembly.Global) err = addGlobal(key, se.obj);
            else if (se.obj instanceof WebAssembly.Table) err = addTable(key, se.obj);
            if (err) return { ok: false, reason: err };
          }
          records.push({
            kind: "instance",
            id,
            modId: rec.modId,
            imports: rec.imports,
            exports: rec.exports,
          });
        }
      }

      const tableFns = [];
      for (const [id, obj] of wasmHandles.entries()) {
        if (wasmCreationLog.has(id) || wasmExportHandles.has(id)) continue;
        let recovered = false;
        if (typeof obj === "function") {
          outer: for (const { key, t } of tableObjs) {
            for (let i = 0; i < t.length; i++) {
              if (t.get(i) === obj) {
                tableFns.push({ id, tableKey: key, index: i });
                recovered = true;
                break outer;
              }
            }
          }
        }
        if (!recovered) {
          return { ok: false, reason: `untracked handle id=${id} kind=${hostKindOf(obj)}` };
        }
      }

      return {
        ok: true,
        nextId: wasmNextId,
        records,
        memories,
        globals,
        tables,
        tableFns,
        extraModules,
        usedBakeUrls,
        totalMemoryBytes,
      };
    },
    readWasmMemoryChunk(key, offset, length) {
      const m = wasmSnapMemByKey.get(String(key ?? ""));
      if (!m) return { zero: true, length: 0 };
      const buffer = m.buffer;
      const start = Math.max(0, Math.floor(Number(offset) || 0));
      if (start >= buffer.byteLength) return { zero: true, length: 0 };
      const size = Math.max(
        0,
        Math.min(Math.floor(Number(length) || 0), buffer.byteLength - start),
      );
      if (size === 0) return { zero: true, length: 0 };
      if ((start & 3) === 0 && (size & 3) === 0) {
        const words = new Uint32Array(buffer, start, size >>> 2);
        let allZero = true;
        for (let i = 0; i < words.length; i++) {
          if (words[i] !== 0) {
            allZero = false;
            break;
          }
        }
        if (allZero) return { zero: true, length: size };
      }
      return { bytes: new Uint8Array(buffer, start, size).slice(), length: size };
    },
    beginWasmRestore(snap) {
      try {
        resetWasmHostBridge();
        const memByKey = new Map();
        const tableByKey = new Map();
        const globalByKey = new Map();
        const memTargetBytes = new Map();
        for (const m of snap.memories || []) memTargetBytes.set(m.key, m.byteLength);
        const tableTargetLen = new Map();
        for (const t of snap.tables || []) tableTargetLen.set(t.key, t.length);
        const growMem = (m, targetBytes) => {
          if (typeof targetBytes !== "number" || targetBytes <= m.buffer.byteLength) return;
          m.grow(Math.ceil((targetBytes - m.buffer.byteLength) / 65536));
        };
        const growTable = (t, targetLen) => {
          if (typeof targetLen !== "number" || targetLen <= t.length) return;
          t.grow(targetLen - t.length);
        };
        const deferredExceptions = [];

        for (const r of snap.records || []) {
          if (r.kind === "module") {
            const mod =
              r.bakeUrl === "__ks_empty__"
                ? emptyWasmModule
                : r.bakeUrl
                  ? bakedWasm[r.bakeUrl]
                  : hotswapWasm[r.extraKey];
            if (!mod) throw new Error(`missing wasm module ${r.bakeUrl || r.extraKey}`);
            registerHostObjAt(r.id, mod);
            wasmCreationLog.set(r.id, {
              kind: "module",
              id: r.id,
              bakeUrl: r.bakeUrl || null,
              extraKey: r.extraKey || null,
              rawBytes: null,
            });
          } else if (r.kind === "memory") {
            const m = new WebAssembly.Memory(decodeDescriptor(r.desc));
            growMem(m, memTargetBytes.get(`h:${r.id}`));
            registerHostObjAt(r.id, m);
            memByKey.set(`h:${r.id}`, m);
            wasmCreationLog.set(r.id, {
              kind: "memory",
              id: r.id,
              desc: r.desc,
              resizable: !!r.resizable,
            });
          } else if (r.kind === "table") {
            const desc = decodeDescriptor(r.desc);
            const t = new WebAssembly.Table(desc);
            growTable(t, tableTargetLen.get(`h:${r.id}`));
            registerHostObjAt(r.id, t);
            tableByKey.set(`h:${r.id}`, t);
            wasmCreationLog.set(r.id, {
              kind: "table",
              id: r.id,
              desc: r.desc,
              hasValue: !!r.hasValue,
              value: r.value ?? null,
            });
          } else if (r.kind === "global") {
            const desc = decodeDescriptor(r.desc);
            const g =
              !desc.mutable && r.hasValue
                ? new WebAssembly.Global(desc, decodeHostVal(r.value))
                : new WebAssembly.Global(desc);
            registerHostObjAt(r.id, g);
            globalByKey.set(`h:${r.id}`, g);
            wasmCreationLog.set(r.id, {
              kind: "global",
              id: r.id,
              desc: r.desc,
              hasValue: !!r.hasValue,
              value: r.value ?? null,
            });
          } else if (r.kind === "tag") {
            const tag = new WebAssembly.Tag(decodeDescriptor(r.desc));
            registerHostObjAt(r.id, tag);
            wasmCreationLog.set(r.id, { kind: "tag", id: r.id, desc: r.desc });
          } else if (r.kind === "exception") {
            deferredExceptions.push(r);
          } else if (r.kind === "instance") {
            const modRec = wasmCreationLog.get(r.modId);
            const instMod =
              (modRec?.bakeUrl && hotswapNoStartWasm[modRec.bakeUrl]) ||
              (modRec?.extraKey && hotswapNoStartWasm[modRec.extraKey]) ||
              wasmHandles.get(r.modId);
            if (!instMod) throw new Error(`missing wasm module handle ${r.modId}`);
            const importObj = Object.create(null);
            for (const imp of r.imports || []) {
              if (!importObj[imp.module]) importObj[imp.module] = Object.create(null);
              importObj[imp.module][imp.name] = decodeHostVal(imp.val);
            }
            const inst = new WebAssembly.Instance(instMod, importObj);
            registerHostObjAt(r.id, inst);
            for (const exEntry of r.exports || []) {
              const val = inst.exports[exEntry.name];
              registerHostObjAt(exEntry.id, val);
              wasmExportHandles.add(exEntry.id);
              const k = `h:${exEntry.id}`;
              if (val instanceof WebAssembly.Memory) {
                growMem(val, memTargetBytes.get(k));
                memByKey.set(k, val);
              } else if (val instanceof WebAssembly.Table) {
                growTable(val, tableTargetLen.get(k));
                tableByKey.set(k, val);
              } else if (val instanceof WebAssembly.Global) {
                globalByKey.set(k, val);
              }
            }
            const snapExports = [];
            for (const [name, val] of Object.entries(inst.exports)) {
              if (!name.startsWith(WASM_SNAP_EXPORT_PREFIX)) continue;
              snapExports.push({ name, obj: val });
              const k = `s:${r.id}:${name}`;
              if (val instanceof WebAssembly.Memory) {
                growMem(val, memTargetBytes.get(k));
                memByKey.set(k, val);
              } else if (val instanceof WebAssembly.Table) {
                growTable(val, tableTargetLen.get(k));
                tableByKey.set(k, val);
              } else if (val instanceof WebAssembly.Global) {
                globalByKey.set(k, val);
              }
            }
            wasmCreationLog.set(r.id, {
              kind: "instance",
              id: r.id,
              modId: r.modId,
              imports: r.imports || [],
              exports: r.exports || [],
              snapExports,
            });
          }
        }

        for (const tf of snap.tableFns || []) {
          const t = tableByKey.get(tf.tableKey);
          if (!t) throw new Error(`missing table ${tf.tableKey} for funcref handle ${tf.id}`);
          const fn = t.get(tf.index);
          if (typeof fn !== "function") {
            throw new Error(`missing funcref at ${tf.tableKey}[${tf.index}]`);
          }
          registerHostObjAt(tf.id, fn);
        }

        for (const gEntry of snap.globals || []) {
          const g = globalByKey.get(gEntry.key);
          if (!g) throw new Error(`missing global ${gEntry.key}`);
          g.value = decodeHostVal(gEntry.value);
        }

        for (const tEntry of snap.tables || []) {
          const t = tableByKey.get(tEntry.key);
          if (!t) throw new Error(`missing table ${tEntry.key}`);
          for (const [idx, val] of tEntry.entries || []) {
            if (val && val.t === "keep_fn") {
              if (typeof t.get(idx) !== "function") {
                throw new Error(`internal funcref moved at ${tEntry.key}[${idx}]`);
              }
              continue;
            }
            t.set(idx, decodeHostVal(val));
          }
        }

        for (const r of deferredExceptions) {
          const tag = wasmHandles.get(r.tagId);
          const payload = (r.payload || []).map(decodeHostVal);
          const exc = r.traceStack
            ? new WebAssembly.Exception(tag, payload, { traceStack: true })
            : new WebAssembly.Exception(tag, payload);
          registerHostObjAt(r.id, exc);
          wasmCreationLog.set(r.id, r);
        }

        wasmNextId = Math.max(wasmNextId, Number(snap.nextId) || 1);
        for (const [k, m] of memByKey.entries()) wasmRestoreMemByKey.set(k, m);
        return { ok: true };
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) };
      }
    },
    writeWasmMemoryChunk(key, offset, bytes) {
      const m = wasmRestoreMemByKey.get(String(key ?? ""));
      if (!m) return { ok: false, error: `missing wasm memory ${key}` };
      const data =
        bytes instanceof Uint8Array
          ? bytes
          : ArrayBuffer.isView(bytes)
            ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
            : bytes instanceof ArrayBuffer
              ? new Uint8Array(bytes)
              : Array.isArray(bytes)
                ? Uint8Array.from(bytes)
                : new Uint8Array(0);
      const start = Math.floor(Number(offset) || 0);
      const buffer = m.buffer;
      if (!Number.isFinite(start) || start < 0 || start + data.byteLength > buffer.byteLength) {
        return { ok: false, error: `writeWasmMemoryChunk out of bounds for ${key}` };
      }
      new Uint8Array(buffer, start, data.byteLength).set(data);
      return { ok: true };
    },
    finishWasmRestore(memories) {
      try {
        for (const mEntry of memories || []) {
          const m = wasmRestoreMemByKey.get(mEntry.key);
          if (!m) continue;
          if (mEntry.resizable && typeof m.toResizableBuffer === "function") {
            m.toResizableBuffer();
          }
        }
        wasmRestoreMemByKey.clear();
        return { ok: true };
      } catch (err) {
        wasmRestoreMemByKey.clear();
        return { ok: false, error: err instanceof Error ? err.message : String(err) };
      }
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
    this.cryptoKeys = new Map();
    this.cryptoKeySeq = 0;
    this.wsSockets = new Map();
    this.wsCloseRequests = new Map();
    this.pageEpoch = 0;
    this.hostFlushScheduled = false;
    this.pendingDocumentReopened = false;
    this.loadGatePending = false;
    this.loadGateSerial = 0;
    this.reopenedNeedsLoad = false;
    this.reopenedProcessing = false;
    this.reopenedDepth = 0;
    this.reopenedScripts = new Set();
    this.scriptLoadUrls = new Set();
    this.pendingPreloads = [];
    this.backgroundScriptLoadIds = new Map();
    this.initialNavigateFlush = false;
    this.imageStates = new Map();
    this.awaitSeq = 0;
    this.settleWaiters = 0;
    this.timerClockAt = Date.now();
    this.smoothFrameMs = 33;
    this.lastFiredHostMs = 0;
    this.ticksSinceClockMove = 0;
    this.cdpDomActive = false;
    this.bufferedSameDocNavs = [];
    this.bufferingNavs = false;
    this.priorityQueue = [];
    this.normalQueue = [];
    this.lockBusy = false;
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
    this.preloadTasks = new Map();
    this.activeAsyncDeliveries = 0;
    this.uaFontsLoaded = false;
    this.detachedFrames = new Set();
    this.scripts = new Map();
    this.scriptSeq = 0;
    this.cookies = "";
    this.reloadSerial = 0;
    this.closed = false;
    this.closedResolve = null;
    this.closedPromise = new Promise((resolve) => {
      this.closedResolve = resolve;
    });
  }

  withLock(fn, priority = false) {
    return new Promise((resolve, reject) => {
      const task = { fn, resolve, reject };
      if (priority) this.priorityQueue.push(task);
      else this.normalQueue.push(task);
      if (!this.lockBusy) {
        this.lockBusy = true;
        this.drainLock();
      }
    });
  }

  async drainLock() {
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

  call(method, params) {
    if (this.closed) return Promise.reject(new Error("drop-v8: session closed"));
    // Input events jump ahead of queued pumpTasks/recordScene so movement stays responsive.
    const priority =
      method === "dispatchKeyEvent" ||
      method === "dispatchMouseEvent" ||
      method === "dispatchTouchEvent" ||
      method === "setPointerLock";
    return this.withLock(() => this.dispatch(method, params || {}), priority).then((result) => {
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

  seedRuntime(dateBaseMs) {
    let words;
    const cryptoObj = globalThis.crypto;
    if (cryptoObj && typeof cryptoObj.getRandomValues === "function") {
      words = cryptoObj.getRandomValues(new Uint32Array(2));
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
    this.seedRuntime(base);
  }

  resetDateClock() {
    const base = Math.floor(Date.now());
    this.wasm.cdp("Runtime.evaluate", {
      expression: `globalThis.__ksDateBase=${base};`,
      returnByValue: true,
      awaitPromise: false,
    });
    this.ksCall("__ks.seedRuntime", { dateBaseMs: base });
  }

  installReloadHook() {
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
      this.reopenedNeedsLoad = true;
      this.imageStates.clear();
      this.reopenedScripts.clear();
      this.scriptLoadUrls.clear();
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
    const formSubmits = [];
    let reload = false;
    for (const item of rawBindings) {
      if (item?.name === RELOAD_HOOK_BINDING) {
        reload = true;
        count += 1;
        continue;
      }
      if (item?.name === FORM_SUBMIT_BINDING) {
        if (typeof item.payload === "string") formSubmits.push(item.payload);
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
    return { bindings, formSubmits, count, reload, attachedFrames };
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
    const resourceType = getHeader(reqHeaders, "x-kitesurf-resource-type") || "Fetch";
    let bodyBytes = null;
    if (item?.bodyBase64 && method !== "GET" && method !== "HEAD") {
      const decoded = base64ToBytes(String(item.bodyBase64));
      if (decoded.byteLength > 0) bodyBytes = decoded;
    }
    try {
      const initial = await this.raceClosed(
        sendOutbound(this, url, method, reqHeaders, bodyBuffer(bodyBytes)),
        null,
      );
      if (!initial) {
        if (this.closed) return;
        throw new TypeError("Failed to fetch");
      }
      const followed = await this.raceClosed(
        followRedirects(this, initial, url, method, reqHeaders, bodyBytes, redirectMode),
        null,
      );
      if (!followed) {
        if (this.closed) return;
        throw new TypeError("Failed to fetch");
      }
      const response = followed.response;
      const respHeaders = [];
      if (response?.headers && typeof response.headers.forEach === "function") {
        response.headers.forEach((value, key) => {
          const name = String(key);
          if (name.toLowerCase().startsWith("x-kitesurf-")) return;
          respHeaders.push([name, String(value)]);
        });
      }
      const eventStream =
        resourceType === "EventSource" || isEventStreamResponse(response);
      let body;
      if (eventStream) {
        body = await readEventStreamPrefix(response);
      } else {
        const bytes = await this.readResponseBytes(response);
        if (!bytes) {
          if (this.closed) return;
          throw new TypeError("Failed to fetch");
        }
        body = bytes;
      }
      this.ksCall("__ks.deliverFetch", {
        id,
        ok: true,
        status: Number(response.status) || 0,
        statusText: String(response.statusText || ""),
        url: followed.url,
        headers: respHeaders,
        bodyBase64: bytesToBase64(body),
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
      const initial = await this.raceClosed(
        sendOutbound(this, url, method, reqHeaders, bodyBuffer(bodyBytes)),
        null,
      );
      if (!initial) {
        if (this.closed) return;
        throw new TypeError("Failed to fetch");
      }
      const followed = await this.raceClosed(
        followRedirects(this, initial, url, method, reqHeaders, bodyBytes, "follow"),
        null,
      );
      if (!followed) {
        if (this.closed) return;
        throw new TypeError("Failed to fetch");
      }
      const response = followed.response;
      const respHeaders = [];
      if (response?.headers && typeof response.headers.forEach === "function") {
        response.headers.forEach((value, key) => {
          const name = String(key);
          if (name.toLowerCase().startsWith("x-kitesurf-")) return;
          respHeaders.push([name, String(value)]);
        });
      }
      const body = await this.readResponseBytes(response);
      if (!body) {
        if (this.closed) return;
        throw new TypeError("Failed to fetch");
      }
      respHeaders.push(["x-kitesurf-final-url", followed.url]);
      this.ksCall("__ks.deliverXhr", {
        id,
        ok: true,
        status: Number(response.status) || 0,
        statusText: String(response.statusText || ""),
        url: followed.url,
        headers: respHeaders,
        bodyBase64: bytesToBase64(body),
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

  async deliverPendingCrypto(items) {
    const subtle = globalThis.crypto && globalThis.crypto.subtle;
    for (const item of items) {
      if (!item || typeof item !== "object") continue;
      const id = Number(item.id) || 0;
      const op = typeof item.op === "string" ? item.op : "";
      try {
        if (!id) throw new Error("Invalid crypto request id");
        if (!subtle || typeof subtle[op] !== "function") {
          throw new Error("Unsupported crypto.subtle operation: " + op);
        }
        const args = decodeCryptoArgs(Array.isArray(item.args) ? item.args : [], this.cryptoKeys);
        const result = await subtle[op](...args);
        const encoded = encodeCryptoResultValue(result, this);
        this.ksCall("__ks.deliverCryptoResult", { id, ok: true, result: encoded });
      } catch (err) {
        const name = err && typeof err.name === "string" && err.name ? err.name : "OperationError";
        const message =
          err && typeof err.message === "string" && err.message ? err.message : errorMessage(err);
        try {
          this.ksCall("__ks.deliverCryptoResult", {
            id,
            ok: false,
            error: { name, message },
          });
        } catch {}
      }
    }
  }

  scheduleHostFlush() {
    if (this.closed || this.hostFlushScheduled) return;
    this.hostFlushScheduled = true;
    void this.withLock(() => {
      this.hostFlushScheduled = false;
      if (this.closed) return undefined;
      return this.flushHostEvents({ pumpAsync: false });
    }).catch(() => {
      this.hostFlushScheduled = false;
    });
  }

  deliverPageSocketEvent(payload, flush) {
    if (this.closed) return;
    try {
      this.ksCall("__ks.deliverWsEvent", payload);
    } catch {}
    if (flush) this.scheduleHostFlush();
  }

  async handleWsEvents(events) {
    for (const item of events) {
      if (!item || typeof item !== "object") continue;
      const kind = typeof item.kind === "string" ? item.kind : "";
      try {
        if (kind === "open") await this.connectPageSocket(item);
        else if (kind === "send") this.sendPageSocket(item);
        else if (kind === "close") this.closePageSocket(item);
      } catch {}
    }
  }

  async connectPageSocket(item) {
    const id = Number(item.id) || 0;
    if (!id) return;
    const epoch = this.pageEpoch;
    const rawUrl = typeof item.url === "string" ? item.url : "";
    const protocols = Array.isArray(item.protocols)
      ? item.protocols.map(String).filter((value) => value.length > 0)
      : [];
    let fetchUrl = rawUrl;
    try {
      const parsed = new URL(rawUrl);
      if (parsed.protocol === "ws:") parsed.protocol = "http:";
      else if (parsed.protocol === "wss:") parsed.protocol = "https:";
      fetchUrl = parsed.toString();
    } catch {
      this.failPageSocket(id, "invalid URL");
      return;
    }
    const headers = { Upgrade: "websocket" };
    if (protocols.length > 0) headers["Sec-WebSocket-Protocol"] = protocols.join(", ");
    let response = null;
    let socket = null;
    try {
      response = await fetch(fetchUrl, { headers, redirect: "manual" });
      socket = response && response.webSocket ? response.webSocket : null;
      if (!socket) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        this.failPageSocket(id, "WebSocket upgrade failed: HTTP " + (response?.status ?? "?"));
        return;
      }
      if (this.closed || epoch !== this.pageEpoch) {
        try {
          socket.accept();
        } catch {}
        try {
          socket.close();
        } catch {}
        return;
      }
      let protocol = "";
      try {
        protocol = String(response?.headers?.get?.("sec-websocket-protocol") ?? "") || "";
      } catch {}
      socket.accept();
      this.wsSockets.set(id, socket);
      this.attachPageSocketListeners(id, socket, epoch);
      const pendingClose = this.wsCloseRequests.get(id);
      if (pendingClose) this.wsCloseRequests.delete(id);
      this.deliverPageSocketEvent({ id, kind: "open", protocol }, true);
      if (pendingClose) {
        try {
          socket.close(pendingClose.code, pendingClose.reason);
        } catch {}
      }
    } catch (err) {
      this.wsSockets.delete(id);
      this.failPageSocket(id, errorMessage(err));
    }
  }

  attachPageSocketListeners(id, socket, epoch) {
    let delivery = Promise.resolve();
    const enqueue = (task) => {
      delivery = delivery.then(task).catch(() => {});
    };
    const stale = () => this.closed || epoch !== this.pageEpoch;
    socket.addEventListener("message", (event) => {
      const raw = event?.data;
      enqueue(() => {
        if (!stale()) return this.handlePageSocketMessage(id, raw, epoch);
        return undefined;
      });
    });
    socket.addEventListener("error", () => {
      enqueue(() => {
        if (!stale()) this.deliverPageSocketEvent({ id, kind: "error" }, true);
      });
    });
    socket.addEventListener("close", (event) => {
      this.wsSockets.delete(id);
      const code = typeof event?.code === "number" ? event.code : 1005;
      const reason = String(event?.reason ?? "");
      const wasClean = event?.wasClean !== false;
      enqueue(() => {
        if (!stale()) {
          this.deliverPageSocketEvent({ id, kind: "close", code, reason, wasClean }, true);
        }
      });
    });
  }

  async handlePageSocketMessage(id, raw, epoch) {
    if (this.closed || epoch !== this.pageEpoch) return;
    let data = raw;
    const isBlobLike =
      data !== null &&
      typeof data === "object" &&
      typeof data.arrayBuffer === "function" &&
      !(data instanceof ArrayBuffer) &&
      !ArrayBuffer.isView(data);
    if (isBlobLike) {
      try {
        data = await data.arrayBuffer();
      } catch {
        return;
      }
      if (this.closed || epoch !== this.pageEpoch) return;
    }
    if (typeof data === "string") {
      this.deliverPageSocketEvent({ id, kind: "message", text: data }, true);
      return;
    }
    if (data instanceof ArrayBuffer) {
      const view = new Uint8Array(data);
      this.deliverPageSocketEvent({ id, kind: "message", dataBase64: bytesToBase64(view) }, true);
      return;
    }
    if (ArrayBuffer.isView(data)) {
      const view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      this.deliverPageSocketEvent({ id, kind: "message", dataBase64: bytesToBase64(view) }, true);
      return;
    }
    if (data !== undefined && data !== null) {
      this.deliverPageSocketEvent({ id, kind: "message", text: String(data) }, true);
    }
  }

  sendPageSocket(item) {
    const id = Number(item.id) || 0;
    const socket = this.wsSockets.get(id);
    if (!socket) return;
    try {
      if (typeof item.text === "string") socket.send(item.text);
      else if (typeof item.dataBase64 === "string") socket.send(base64ToBytes(item.dataBase64));
    } catch {}
  }

  closePageSocket(item) {
    const id = Number(item.id) || 0;
    const socket = this.wsSockets.get(id);
    const rawCode = Number(item.code);
    const code = Number.isFinite(rawCode) && rawCode > 0 ? rawCode : 1000;
    const reason = typeof item.reason === "string" ? item.reason : "";
    if (!socket) {
      this.wsCloseRequests.set(id, { code, reason });
      return;
    }
    try {
      socket.close(code, reason);
    } catch {
      this.deliverPageSocketEvent(
        { id, kind: "close", code: 1006, reason: "", wasClean: false },
        true,
      );
    }
  }

  failPageSocket(id, message) {
    try {
      console.warn("[kitesurf] WebSocket connect failed: " + message);
    } catch {}
    this.wsCloseRequests.delete(id);
    this.wsSockets.delete(id);
    this.deliverPageSocketEvent({ id, kind: "error" }, true);
    this.deliverPageSocketEvent(
      { id, kind: "close", code: 1006, reason: "", wasClean: false },
      true,
    );
  }

  closePageSockets() {
    for (const socket of this.wsSockets.values()) {
      try {
        socket.close(1000, "");
      } catch {}
    }
    this.wsSockets.clear();
    this.wsCloseRequests.clear();
  }

  async fetchPendingScriptLoad(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    const isModule = item?.isModule === true;
    const crossOrigin =
      typeof item?.crossOrigin === "string" ? item.crossOrigin.trim().toLowerCase() : "";
    if (url) this.scriptLoadUrls.add(url);
    const corsMode = isModule || crossOrigin ? "cors" : "no-cors";
    const credentials =
      crossOrigin === "use-credentials"
        ? "include"
        : corsMode === "cors"
          ? "same-origin"
          : "include";
    const headers = [
      ["x-kitesurf-resource-type", "Script"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["x-kitesurf-script-cors", corsMode],
      ["x-kitesurf-credentials", credentials],
      ["accept", "*/*"],
    ];
    try {
      let text = null;
      if (/^data:/i.test(url)) {
        const decoded = decodeDataUrl(url);
        text = decoded ? dec.decode(decoded.bytes) : null;
      } else if (/^blob:/i.test(url)) {
        text = this.readPageBlobText(url);
      } else {
        const followed = await this.fetchOutboundResource(url, headers, "follow");
        const response = followed?.response;
        if (!response || response.ok === false) {
          try {
            await response?.body?.cancel?.();
          } catch {}
          return { id, ok: false, source: "", error: `Failed to load script at ${url}` };
        }
        text = await this.readResponseText(response);
      }
      if (this.closed) return null;
      if (text === null) throw new TypeError(`Failed to load script at ${url}`);
      if (isModule) {
        try {
          text = await this.buildModuleBundleForEntry(url, text);
        } catch {}
      }
      return { id, ok: true, source: text, error: null };
    } catch (err) {
      if (this.closed) return null;
      return { id, ok: false, source: "", error: errorMessage(err) };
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
      const followed = await this.fetchOutboundResource(url, headers, "follow");
      const response = followed?.response;
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        if (this.closed) return;
        this.ksCall("__ks.deliverStyleLoad", {
          id,
          ok: false,
          css: "",
          url,
          error: `Failed to load style at ${url}`,
        });
        return;
      }
      const text = await this.readResponseText(response);
      if (this.closed) return;
      if (text === null) throw new TypeError(`Failed to load style at ${url}`);
      this.ksCall("__ks.deliverStyleLoad", {
        id,
        ok: true,
        css: text,
        url,
        error: null,
      });
    } catch (err) {
      if (this.closed) return;
      this.ksCall("__ks.deliverStyleLoad", {
        id,
        ok: false,
        css: "",
        url,
        error: errorMessage(err),
      });
    }
  }

  async deliverPendingImageLoad(item) {
    const id = item?.id;
    const url = typeof item?.url === "string" ? item.url : "";
    let ok = false;
    if (url) {
      try {
        if (/^data:/i.test(url)) {
          const decoded = decodeDataUrl(url);
          if (decoded && decoded.bytes.byteLength > 0) {
            this.wasm.preload(url, 200, decoded.contentType, decoded.bytes);
            this.preloaded.add(url);
            ok = true;
          }
        } else if (/^https?:/i.test(url)) {
          ok = await this.loadPendingImageUrl(url);
        }
      } catch {
        ok = false;
      }
    }
    if (this.closed) return;
    if (ok) {
      if (typeof item?.nodeId === "number" && item.nodeId > 0) {
        this.imageStates.set(item.nodeId, url);
      }
      this.markPaintDirty();
    }
    this.ksCall("__ks.deliverImageLoad", { id, ok, url });
  }

  readPageBlobText(url) {
    try {
      const key = JSON.stringify(url);
      const resp = this.wasm.cdp("Runtime.evaluate", {
        expression:
          `(globalThis.__ksBlobText && ` +
          `Object.prototype.hasOwnProperty.call(globalThis.__ksBlobText, ${key})) ` +
          `? globalThis.__ksBlobText[${key}] : null`,
        returnByValue: true,
        awaitPromise: false,
        skipDrain: true,
      });
      const value = resp?.result?.result?.value;
      return typeof value === "string" ? value : null;
    } catch {
      return null;
    }
  }

  readWorkerName(workerId) {
    try {
      const resp = this.wasm.cdp("Runtime.evaluate", {
        expression:
          `(globalThis.__ksWorkerNames && globalThis.__ksWorkerNames[${workerId}]) || ""`,
        returnByValue: true,
        awaitPromise: false,
        skipDrain: true,
      });
      const value = resp?.result?.result?.value;
      return typeof value === "string" ? value : "";
    } catch {
      return "";
    }
  }

  async fetchWorkerScriptSource(url, cors) {
    if (/^data:/i.test(url)) {
      const decoded = decodeDataUrl(url);
      if (!decoded) return null;
      return { source: dec.decode(decoded.bytes), finalUrl: url };
    }
    if (/^blob:/i.test(url)) {
      const source = this.readPageBlobText(url);
      if (source === null) return null;
      return { source, finalUrl: url };
    }
    const headers = [
      ["x-kitesurf-resource-type", "Script"],
      ["x-kitesurf-allow-cross-origin", "1"],
      ["x-kitesurf-script-cors", cors ? "cors" : "no-cors"],
      ["x-kitesurf-credentials", cors ? "same-origin" : "include"],
      ["accept", "*/*"],
    ];
    try {
      const initial = await sendOutbound(this, url, "GET", headers, null);
      if (!initial) return null;
      const followed = await followRedirects(this, initial, url, "GET", headers, null, "follow");
      const response = followed.response;
      if (!response) return null;
      const status = Number(response.status) || 0;
      if (response.ok === false || status >= 400) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return null;
      }
      const bytes = new Uint8Array(await response.arrayBuffer());
      return { source: dec.decode(bytes), finalUrl: followed.url || url };
    } catch {
      return null;
    }
  }

  async loadWorkerImports(source, base, pageOrigin) {
    const imports = [];
    const seen = new Set();
    let bytes = 0;
    let sources = [source];
    while (sources.length > 0 && imports.length < MAX_WORKER_IMPORTS) {
      const urls = [];
      for (const text of sources) {
        for (const spec of importScriptsLiterals(text)) {
          let href;
          try {
            href = new URL(spec, base).href;
          } catch {
            continue;
          }
          if (seen.has(href) || seen.size >= MAX_WORKER_IMPORT_ATTEMPTS) continue;
          seen.add(href);
          urls.push(href);
        }
      }
      if (urls.length === 0) break;
      const loaded = await Promise.all(
        urls.map(async (url) => ({
          url,
          script: await this.fetchWorkerScriptSource(url, false),
        })),
      );
      sources = [];
      for (const entry of loaded) {
        if (!entry.script || imports.length >= MAX_WORKER_IMPORTS) continue;
        const size = entry.script.source.length;
        if (size > MAX_WORKER_IMPORT_BYTES || bytes + size > MAX_WORKER_IMPORT_TOTAL_BYTES) {
          continue;
        }
        bytes += size;
        const finalOrigin = originOfUrl(entry.script.finalUrl || entry.url);
        const muted = pageOrigin !== "" && finalOrigin !== pageOrigin;
        imports.push({ url: entry.url, source: entry.script.source, muted });
        sources.push(entry.script.source);
      }
    }
    return imports;
  }

  async deliverWorkerEvents(events) {
    for (const ev of events) {
      if (!ev || typeof ev !== "object") continue;
      const workerId = Number(ev.workerId) || 0;
      if (!workerId) continue;
      if (ev.kind === "create") {
        const url = typeof ev.url === "string" ? ev.url : "";
        const pageOrigin = originOfUrl(this.url);
        const loaded = await this.fetchWorkerScriptSource(url, true);
        if (!loaded) {
          try {
            this.ksCall("__ks.deliverWorkerEvent", { workerId, kind: "loadError" });
          } catch {}
          continue;
        }
        const importBase = loaded.finalUrl || url;
        const imports = await this.loadWorkerImports(loaded.source, importBase, pageOrigin);
        const name = this.readWorkerName(workerId);
        try {
          await this.upstream?.({
            event: "kitesurf.workerCreate",
            params: {
              workerId,
              url,
              name,
              source: loaded.source,
              importBase,
              imports,
              navigator: {
                userAgent:
                  this.userAgent ||
                  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
                language: "en-US",
                languages: ["en-US"],
                platform: "Cloudflare Workers",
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

  async executeReopenedExternalScripts() {
    let rootId = 0;
    try {
      const doc = this.wasm.cdp("DOM.getDocument", { depth: 0 });
      rootId = doc?.result?.root?.nodeId ?? 0;
    } catch {}
    if (!rootId) return;
    let ids = [];
    try {
      const found = this.wasm.cdp("DOM.querySelectorAll", { nodeId: rootId, selector: "script" });
      ids = Array.isArray(found?.result?.nodeIds) ? found.result.nodeIds : [];
    } catch {
      return;
    }
    const baseUrl =
      this.url && this.url !== "about:blank" ? this.url : this.readLocationHref() || this.url;
    for (const nodeId of ids) {
      if (this.closed) return;
      if (this.reopenedScripts.has(nodeId)) continue;
      let attrs = [];
      try {
        const result = this.wasm.cdp("DOM.getAttributes", { nodeId });
        attrs = Array.isArray(result?.result?.attributes) ? result.result.attributes : [];
      } catch {
        continue;
      }
      let src = "";
      let type = "";
      let nomodule = false;
      for (let i = 0; i + 1 < attrs.length; i += 2) {
        const name = String(attrs[i]).toLowerCase();
        if (name === "src") src = decodeHtmlAttr(String(attrs[i + 1]));
        else if (name === "type") type = String(attrs[i + 1]).trim().toLowerCase();
        else if (name === "nomodule") nomodule = true;
      }
      if (!src.trim() || nomodule) continue;
      if (
        type &&
        ![
          "text/javascript",
          "application/javascript",
          "application/ecmascript",
          "text/ecmascript",
          "module",
        ].includes(type)
      ) {
        continue;
      }
      let url;
      try {
        url = new URL(src.trim(), baseUrl).href;
      } catch {
        continue;
      }
      if (!/^https?:/i.test(url) && !/^data:/i.test(url)) continue;
      if (this.scriptLoadUrls.has(url)) continue;
      this.reopenedScripts.add(nodeId);
      let source = null;
      if (/^data:/i.test(url)) {
        const decoded = decodeDataUrl(url);
        if (decoded) source = dec.decode(decoded.bytes);
      } else {
        source = await this.fetchModuleSource(url);
      }
      if (source === null) {
        this.dispatchLoadEventForNode(nodeId, "error");
        continue;
      }
      let expression = source;
      if (type === "module") {
        expression = await this.buildModuleBundleForEntry(url, source);
      }
      if (expression.trim()) {
        try {
          this.wasm.cdp("Runtime.evaluate", {
            expression,
            returnByValue: true,
            awaitPromise: false,
          });
        } catch {}
      }
      this.dispatchLoadEventForNode(nodeId, "load");
    }
  }

  async loadReopenedDocumentResources() {
    if (this.closed) return;
    if (this.reopenedDepth >= 4) return;
    this.reopenedDepth += 1;
    try {
      await this.executeReopenedExternalScripts();
      await this.loadPendingImages();
    } finally {
      this.reopenedDepth -= 1;
    }
  }

  isCrossOriginRequestUrl(url) {
    if (typeof url !== "string" || !url) return false;
    if (/^(data|blob):/i.test(url)) return false;
    return isCrossOriginUrl(url, this.url);
  }

  trackBackgroundPreload(promise) {
    this.activeAsyncDeliveries += 1;
    const tracked = Promise.resolve(promise)
      .catch(() => {})
      .finally(() => {
        this.activeAsyncDeliveries = Math.max(0, this.activeAsyncDeliveries - 1);
      });
    this.pendingPreloads.push(tracked);
    return tracked;
  }

  trackBackgroundScriptLoad(item) {
    const id = item?.id;
    const token = {};
    if (typeof id === "number") this.backgroundScriptLoadIds.set(id, token);
    const task = this.fetchPendingScriptLoad(item)
      .then((payload) => {
        if (this.closed || !payload) return;
        this.ksCall("__ks.deliverScriptLoad", payload);
      })
      .finally(() => {
        if (typeof id === "number" && this.backgroundScriptLoadIds.get(id) === token) {
          this.backgroundScriptLoadIds.delete(id);
        }
      });
    return this.trackBackgroundPreload(task);
  }

  async flushHostEvents({ pumpAsync = false, maxTimerWaitMs = 2000, deadlineMs = 0 } = {}) {
    let busy = false;
    let firedTotal = 0;
    let remainingMs = maxTimerWaitMs;
    let nextTimerMs = null;
    const capForDeadline = (capMs) =>
      deadlineMs > 0 ? Math.max(10, Math.min(capMs, deadlineMs - Date.now())) : capMs;
    for (let round = 0; round < 32; round++) {
      if (deadlineMs > 0 && Date.now() >= deadlineMs) break;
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
      for (const raw of absorbed.formSubmits || []) {
        let data = null;
        try {
          data = JSON.parse(raw);
        } catch {
          data = null;
        }
        if (!data || typeof data.url !== "string" || !data.url) continue;
        const params = { url: data.url };
        if (typeof data.postData === "string") {
          params.postData = data.postData;
          params.postContentType =
            typeof data.postContentType === "string" ? data.postContentType : "";
        }
        this.emitUpstream("kitesurf.formSubmitNavigate", params);
      }
      if ((absorbed.formSubmits || []).length > 0) await this.sendUpstreamQueue();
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
      let didAsync = false;
      // Rust drains workerEvents with take, so deliver them before any async path can continue.
      const workerEvents = Array.isArray(events.workerEvents) ? events.workerEvents : [];
      if (workerEvents.length > 0) {
        busy = true;
        didAsync = true;
        try {
          await this.deliverWorkerEvents(workerEvents);
        } catch {}
      }
      const pendingScriptLoads = Array.isArray(events.pendingScriptLoads)
        ? events.pendingScriptLoads
        : [];
      const freshScriptLoads = pendingScriptLoads.filter(
        (item) => !this.backgroundScriptLoadIds.has(item?.id),
      );
      const pendingStyleLoads = Array.isArray(events.pendingStyleLoads)
        ? events.pendingStyleLoads
        : [];
      const pendingImageLoads = Array.isArray(events.pendingImageLoads)
        ? events.pendingImageLoads
        : [];
      let inlineScriptLoads = freshScriptLoads;
      if (this.initialNavigateFlush && freshScriptLoads.length > 0) {
        inlineScriptLoads = [];
        for (const item of freshScriptLoads) {
          if (this.isCrossOriginRequestUrl(item?.url)) {
            this.trackBackgroundScriptLoad(item);
            continue;
          }
          inlineScriptLoads.push(item);
        }
      }
      if (
        freshScriptLoads.length > 0 ||
        pendingStyleLoads.length > 0 ||
        pendingImageLoads.length > 0
      ) {
        busy = true;
        didAsync = true;
        if (
          inlineScriptLoads.length > 0 ||
          pendingStyleLoads.length > 0 ||
          pendingImageLoads.length > 0
        ) {
          this.activeAsyncDeliveries += 1;
          let fetchedScripts = [];
          try {
            [fetchedScripts] = await Promise.all([
              Promise.all(inlineScriptLoads.map((item) => this.fetchPendingScriptLoad(item))),
              ...pendingStyleLoads.map((item) => this.deliverPendingStyleLoad(item)),
              ...pendingImageLoads.map((item) => this.deliverPendingImageLoad(item)),
            ]);
          } finally {
            this.activeAsyncDeliveries = Math.max(0, this.activeAsyncDeliveries - 1);
          }
          for (const payload of fetchedScripts) {
            if (this.closed || !payload) break;
            this.ksCall("__ks.deliverScriptLoad", payload);
          }
        }
      }
      const pending = Array.isArray(events.pendingFetches) ? events.pendingFetches : [];
      if (pending.length > 0) {
        busy = true;
        didAsync = true;
        const capMs = capForDeadline(this.initialNavigateFlush || pumpAsync ? 8000 : 1500);
        const inlineFetches = [];
        for (const item of pending) {
          if (this.initialNavigateFlush && this.isCrossOriginRequestUrl(item?.url)) {
            this.trackBackgroundPreload(this.deliverPendingFetch(item));
          } else {
            inlineFetches.push(item);
          }
        }
        if (inlineFetches.length > 0) {
          const tasks = inlineFetches.map((item) => {
            this.activeAsyncDeliveries += 1;
            return this.deliverPendingFetch(item)
              .catch(() => {})
              .finally(() => {
                this.activeAsyncDeliveries = Math.max(0, this.activeAsyncDeliveries - 1);
              });
          });
          let timedOut = false;
          await Promise.race([
            Promise.allSettled(tasks),
            new Promise((resolve) =>
              setTimeout(() => {
                timedOut = true;
                resolve();
              }, capMs),
            ),
          ]);
          if (timedOut) {
            for (const task of tasks) this.pendingPreloads.push(task);
          }
        }
      }
      const pendingXhrs = Array.isArray(events.pendingXhrs) ? events.pendingXhrs : [];
      if (pendingXhrs.length > 0) {
        busy = true;
        didAsync = true;
        const capMs = capForDeadline(this.initialNavigateFlush || pumpAsync ? 10000 : 2000);
        const inlineXhrs = [];
        for (const item of pendingXhrs) {
          if (this.initialNavigateFlush && this.isCrossOriginRequestUrl(item?.url)) {
            this.trackBackgroundPreload(this.deliverPendingXhr(item));
          } else {
            inlineXhrs.push(item);
          }
        }
        if (inlineXhrs.length > 0) {
          this.activeAsyncDeliveries += 1;
          const batchRun = (async () => {
            try {
              for (let i = 0; i < inlineXhrs.length; i += IMAGE_FETCH_CONCURRENCY) {
                if (this.closed) break;
                const slice = inlineXhrs.slice(i, i + IMAGE_FETCH_CONCURRENCY);
                await Promise.allSettled(
                  slice.map((item) => this.deliverPendingXhr(item).catch(() => {})),
                );
              }
            } finally {
              this.activeAsyncDeliveries = Math.max(0, this.activeAsyncDeliveries - 1);
            }
          })();
          let timedOut = false;
          await Promise.race([
            batchRun,
            new Promise((resolve) =>
              setTimeout(() => {
                timedOut = true;
                resolve();
              }, capMs),
            ),
          ]);
          if (timedOut) this.pendingPreloads.push(batchRun.catch(() => {}));
        }
      }
      const pendingCrypto = Array.isArray(events.pendingCrypto) ? events.pendingCrypto : [];
      if (pendingCrypto.length > 0) {
        busy = true;
        didAsync = true;
        await this.deliverPendingCrypto(pendingCrypto);
      }
      const pendingWsEvents = Array.isArray(events.pendingWsEvents)
        ? events.pendingWsEvents
        : [];
      if (pendingWsEvents.length > 0) {
        busy = true;
        didAsync = true;
        const capMs = capForDeadline(this.initialNavigateFlush || pumpAsync ? 8000 : 1500);
        await Promise.race([
          this.handleWsEvents(pendingWsEvents).catch(() => {}),
          new Promise((resolve) => setTimeout(resolve, capMs)),
        ]);
      }
      if (didAsync) continue;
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
      this.timerClockAt = Date.now();
      remainingMs -= waitMs;
      const fired = typeof pumped.fired === "number" ? pumped.fired : 0;
      if (fired <= 0) break;
      firedTotal += fired;
      busy = true;
    }
    if (this.reopenedNeedsLoad && !this.reopenedProcessing) {
      this.reopenedNeedsLoad = false;
      this.reopenedProcessing = true;
      try {
        await this.loadReopenedDocumentResources();
        if (!this.closed) await this.flushHostEvents({ pumpAsync: false });
      } finally {
        this.reopenedProcessing = false;
      }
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

  async raceClosed(promise, fallback = null) {
    if (this.closed) return fallback;
    try {
      return await Promise.race([
        Promise.resolve(promise),
        this.closedPromise.then(() => fallback),
      ]);
    } catch {
      return fallback;
    }
  }

  async readResponseBytes(response) {
    const buffer = await this.raceClosed(response.arrayBuffer(), null);
    if (!buffer) return null;
    return new Uint8Array(buffer);
  }

  async readResponseText(response) {
    const text = await this.raceClosed(response.text(), null);
    return typeof text === "string" ? text : null;
  }

  async fetchOutboundResource(url, headers, redirectMode = "follow") {
    if (this.closed) return null;
    try {
      const initial = await this.raceClosed(
        sendOutbound(this, url, "GET", headers, null),
        null,
      );
      if (!initial) return null;
      return await this.raceClosed(
        followRedirects(this, initial, url, "GET", headers, null, redirectMode),
        null,
      );
    } catch {
      return null;
    }
  }

  async preloadSubresource(sub) {
    if (!sub || !sub.url) return false;
    if (this.preloaded.has(sub.url)) return true;
    const existing = this.preloadTasks.get(sub.url);
    if (existing) return existing;
    const task = this.preloadSubresourceInner(sub);
    this.preloadTasks.set(sub.url, task);
    try {
      return await task;
    } finally {
      if (this.preloadTasks.get(sub.url) === task) this.preloadTasks.delete(sub.url);
    }
  }

  async preloadSubresourceInner(sub) {
    if (/^data:/i.test(sub.url)) {
      const decoded = decodeDataUrl(sub.url);
      if (decoded && decoded.bytes.byteLength > 0) {
        const dataType =
          sub.kind === "Font"
            ? applyFontMetaToContentType(decoded.contentType, sub.fontFace)
            : decoded.contentType;
        this.wasm.preload(sub.url, 200, dataType, decoded.bytes);
        this.preloaded.add(sub.url);
        return true;
      }
      return false;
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
      const followed = await this.fetchOutboundResource(sub.url, headers, "follow");
      const response = followed?.response;
      if (!response) return false;
      if (response.ok === false) {
        try {
          await response.body?.cancel();
        } catch {}
        return false;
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
        this.preloaded.add(sub.url);
        if (this.pageLoaded) this.markPaintDirty();
        return true;
      }
      let contentType = response.headers?.get?.("content-type") || fallbackType;
      let body = await this.readResponseBytes(response);
      if (!body) return false;
      if (sub.kind === "Image") {
        contentType = normalizeImageContentType(sub.url, contentType, body);
        if (body.byteLength === 0) return false;
      }
      if (sub.kind === "Font") {
        contentType = applyFontMetaToContentType(contentType, sub.fontFace);
      }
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
      let cssText = "";
      if (sub.kind === "Stylesheet" && body.byteLength > 0) {
        cssText = absolutizeCssUrls(cleanCssCdata(dec.decode(body)), sub.url);
        body = enc.encode(cssText);
      }
      this.wasm.preload(sub.url, response.status || 200, contentType, body);
      this.preloaded.add(sub.url);
      if (this.pageLoaded && body.byteLength > 0 && sub.kind !== "Stylesheet") {
        this.markPaintDirty();
      }
      if (sub.kind === "Stylesheet" && cssText) {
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
        scanCssUrls(cssText, (raw, kind, cors, meta) => {
          const value = String(raw ?? "").trim();
          if (!value) return;
          let url;
          if (/^data:/i.test(value)) {
            try {
              url = new URL(value).href;
            } catch {
              url = value;
            }
          } else {
            try {
              url = new URL(value, sub.url).href;
            } catch {
              return;
            }
          }
          if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return;
          const key = `${kind}:${url}:${cors}:${meta && meta.family ? meta.family : ""}`;
          if (seenExtra.has(key)) return;
          seenExtra.add(key);
          const child = { url, kind, cors };
          if (meta && meta.family) child.fontFace = meta;
          extra.push(child);
        });
        if (extra.length > 0) {
          await Promise.all(extra.map((child) => this.preloadSubresource(child)));
        }
      }
      return true;
    } catch {
      return false;
    }
  }

  async fetchFontBytes(url) {
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Font"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
      ];
      const followed = await this.fetchOutboundResource(url, headers, "follow");
      const response = followed?.response;
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return null;
      }
      const contentType = response.headers?.get?.("content-type") || "font/woff2";
      const bytes = await this.readResponseBytes(response);
      if (!bytes || bytes.byteLength === 0) return null;
      this.wasm.preload(url, response.status || 200, contentType, bytes);
      return bytes;
    } catch {
      return null;
    }
  }

  async fetchModuleSource(url) {
    if (/^data:/i.test(url)) {
      const decoded = decodeDataUrl(url);
      if (!decoded) return null;
      try {
        return dec.decode(decoded.bytes);
      } catch {
        return null;
      }
    }
    if (/^blob:/i.test(url)) {
      return this.readPageBlobText(url);
    }
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Script"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
        ["x-kitesurf-script-cors", "no-cors"],
        ["x-kitesurf-credentials", "same-origin"],
      ];
      const followed = await this.fetchOutboundResource(url, headers, "follow");
      const response = followed?.response;
      if (!response || response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return null;
      }
      const text = await this.readResponseText(response);
      return text === null ? null : text;
    } catch {
      return null;
    }
  }

  async collectModuleDefs(entries, extraRoots) {
    const defs = new Map();
    const queued = new Set();
    const queue = [];
    let bytes = 0;
    const addSource = (url, source, depth) => {
      if (!url || defs.has(url)) return;
      if (defs.size >= MAX_MODULE_SCRIPTS || depth > MAX_MODULE_DEPTH) return;
      const text = String(source ?? "");
      if (text.length > MAX_MODULE_BYTES || bytes + text.length > MAX_MODULE_BYTES) {
        defs.set(url, "");
        return;
      }
      bytes += text.length;
      defs.set(url, text);
      for (const item of moduleSourceSpecs(text, url)) {
        if (!item || item.kind !== "static") continue;
        const dep = resolveModuleSpecifier(item.spec, url);
        if (defs.has(dep) || queued.has(dep)) continue;
        queued.add(dep);
        queue.push({ url: dep, depth: depth + 1 });
      }
    };
    for (const entry of entries) addSource(entry.url, entry.source, 0);
    for (const root of extraRoots || []) {
      if (!root || defs.has(root) || queued.has(root)) continue;
      queued.add(root);
      queue.push({ url: root, depth: 0 });
    }
    while (queue.length > 0 && defs.size < MAX_MODULE_SCRIPTS) {
      const wave = queue.splice(0, 16);
      const loaded = await Promise.all(
        wave.map(async (item) => ({
          url: item.url,
          depth: item.depth,
          source: await this.fetchModuleSource(item.url),
        })),
      );
      for (const item of loaded) {
        if (defs.has(item.url)) continue;
        if (item.source === null) {
          if (defs.size < MAX_MODULE_SCRIPTS) defs.set(item.url, "");
          continue;
        }
        addSource(item.url, item.source, item.depth);
      }
    }
    return defs;
  }

  async buildModuleBundleForEntry(url, source) {
    const defs = await this.collectModuleDefs([{ url, source }], []);
    return buildModuleBundle([{ url, source }], defs);
  }

  async prepareModuleScripts(html, docUrl) {
    if (!html || !/type\s*=\s*["']?module/i.test(html)) return html;
    const extracted = extractModuleScripts(html);
    if (!extracted || extracted.scripts.length === 0) return html;
    const scripts = extracted.scripts;
    const fetched = await Promise.all(
      scripts.map(async (script, index) => {
        if (!script.src) {
          return {
            url: String(docUrl).split("#")[0] + "#ks-module-" + index,
            source: script.inline,
          };
        }
        let url;
        try {
          url = new URL(script.src, docUrl).href;
        } catch {
          return null;
        }
        const source = await this.fetchModuleSource(url);
        if (source === null) return null;
        return { url, source };
      }),
    );
    const entries = fetched.filter(Boolean);
    if (entries.length === 0) return extracted.html;
    const preloadUrls = extractModulePreloads(extracted.html, docUrl);
    const defs = await this.collectModuleDefs(entries, preloadUrls);
    const bundle = buildModuleBundle(entries, defs);
    const safe = bundle.replace(/<\/script/gi, "<\\/script");
    return insertScriptBeforeBodyClose(extracted.html, `<script>${safe}</script>`);
  }

  async fetchPendingImage(url) {
    try {
      const headers = [
        ["x-kitesurf-resource-type", "Image"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-allow-cross-origin", "1"],
        ["x-kitesurf-image-cors", "no-cors"],
      ];
      const followed = await this.fetchOutboundResource(url, headers, "follow");
      const response = followed?.response;
      if (!response) return false;
      if (response.ok === false) {
        try {
          await response?.body?.cancel?.();
        } catch {}
        return false;
      }
      const engineRef = packEngineImageRef(response.headers);
      if (engineRef) {
        try {
          await response.body?.cancel?.();
        } catch {}
        this.wasm.preload(url, 200, "application/x-kitesurf-engine-image", engineRef);
        this.preloaded.add(url);
        return true;
      }
      const rawType = response.headers?.get?.("content-type") || "";
      const bytes = await this.readResponseBytes(response);
      if (!bytes || bytes.byteLength === 0) return false;
      const contentType = normalizeImageContentType(url, rawType, bytes);
      this.wasm.preload(url, response.status || 200, contentType, bytes);
      this.preloaded.add(url);
      return true;
    } catch {
      return false;
    }
  }

  async loadPendingImageUrl(url) {
    if (this.preloaded.has(url)) return true;
    const existing = this.preloadTasks.get(url);
    if (existing) {
      try {
        if (await existing) return true;
      } catch {}
      if (this.preloaded.has(url)) return true;
    }
    const task = this.fetchPendingImage(url);
    this.preloadTasks.set(url, task);
    try {
      return await task;
    } finally {
      if (this.preloadTasks.get(url) === task) this.preloadTasks.delete(url);
    }
  }

  collectPictureImageSources(rootId) {
    const map = new Map();
    let pictureIds = [];
    try {
      const found = this.wasm.cdp("DOM.querySelectorAll", {
        nodeId: rootId,
        selector: "picture",
      });
      pictureIds = Array.isArray(found?.result?.nodeIds) ? found.result.nodeIds : [];
    } catch {
      return map;
    }
    for (const pictureId of pictureIds) {
      let node = null;
      try {
        const described = this.wasm.cdp("DOM.describeNode", { nodeId: pictureId, depth: -1 });
        node = described?.result?.node ?? null;
      } catch {
        continue;
      }
      if (!node) continue;
      let sourceUrl = "";
      const imgIds = [];
      const walk = (current) => {
        if (!current || typeof current !== "object") return;
        const local = String(current.localName || "").toLowerCase();
        const attrs = new Map();
        const list = Array.isArray(current.attributes) ? current.attributes : [];
        for (let i = 0; i + 1 < list.length; i += 2) {
          attrs.set(String(list[i]).toLowerCase(), decodeHtmlAttr(String(list[i + 1])));
        }
        if (local === "source" && !sourceUrl) {
          const type = (attrs.get("type") || "").trim().toLowerCase();
          const media = (attrs.get("media") || "").trim();
          if (
            (!type || type.startsWith("image/")) &&
            (!media || media === "all" || media === "screen")
          ) {
            const raw = attrs.get("srcset") || attrs.get("src") || "";
            const picked = firstSrcsetUrl(raw);
            if (picked) sourceUrl = picked;
          }
        } else if (local === "img" && typeof current.nodeId === "number") {
          imgIds.push(current.nodeId);
        }
        const children = Array.isArray(current.children) ? current.children : [];
        for (const child of children) walk(child);
      };
      walk(node);
      if (sourceUrl) {
        for (const id of imgIds) map.set(id, sourceUrl);
      }
    }
    return map;
  }

  async loadPendingImages({ skipLazy = false } = {}) {
    if (this.closed) return false;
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
    const pictureSources = this.collectPictureImageSources(rootId);
    const baseUrl =
      this.url && this.url !== "about:blank"
        ? this.url
        : this.readLocationHref() || this.url;
    let changed = false;
    const loaded = [];
    const nodesByUrl = new Map();
    for (const nodeId of ids) {
      let attrs = [];
      try {
        const result = this.wasm.cdp("DOM.getAttributes", { nodeId });
        attrs = Array.isArray(result?.result?.attributes) ? result.result.attributes : [];
      } catch {
        continue;
      }
      let src = "";
      let srcset = "";
      let loading = "";
      for (let i = 0; i + 1 < attrs.length; i += 2) {
        const name = String(attrs[i]).toLowerCase();
        if (name === "src") src = decodeHtmlAttr(String(attrs[i + 1]));
        else if (name === "srcset") srcset = decodeHtmlAttr(String(attrs[i + 1]));
        else if (name === "loading") loading = decodeHtmlAttr(String(attrs[i + 1]));
      }
      if (skipLazy && ids.length > 16 && loading.trim().toLowerCase() === "lazy") continue;
      const pictureSrc = pictureSources.get(nodeId) || "";
      let chosen = pictureSrc || src;
      if (!chosen.trim()) chosen = firstSrcsetUrl(srcset);
      if (!chosen.trim()) continue;
      if (chosen.trim() !== src.trim()) {
        try {
          this.wasm.cdp("DOM.setAttributeValue", {
            nodeId,
            name: "src",
            value: chosen.trim(),
          });
        } catch {}
      }
      let url;
      try {
        url = new URL(chosen.trim(), baseUrl).href;
      } catch {
        continue;
      }
      if (!/^(https?|data):/i.test(url)) continue;
      if (this.imageStates.get(nodeId) === url) continue;
      if (/^data:/i.test(url)) {
        const decoded = decodeDataUrl(url);
        if (decoded) this.wasm.preload(url, 200, decoded.contentType, decoded.bytes);
        this.preloaded.add(url);
        this.imageStates.set(nodeId, url);
        loaded.push(nodeId);
        changed = true;
        continue;
      }
      const nodes = nodesByUrl.get(url);
      if (nodes) nodes.push(nodeId);
      else nodesByUrl.set(url, [nodeId]);
    }
    const urls = Array.from(nodesByUrl.keys());
    for (let i = 0; i < urls.length; i += IMAGE_FETCH_CONCURRENCY) {
      const batch = urls.slice(i, i + IMAGE_FETCH_CONCURRENCY);
      await Promise.all(
        batch.map(async (url) => {
          const ok = await this.loadPendingImageUrl(url);
          changed = true;
          const nodes = nodesByUrl.get(url) || [];
          if (ok) {
            for (const nodeId of nodes) {
              this.imageStates.set(nodeId, url);
              loaded.push(nodeId);
            }
          } else {
            for (const nodeId of nodes) this.dispatchLoadEventForNode(nodeId, "error");
          }
        }),
      );
    }
    if (this.closed) return changed;
    if (changed) {
      this.markPaintDirty();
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
    let htmlText = typeof html === "string" ? html : dec.decode(html?.utf8 ?? new Uint8Array(0));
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
    this.wasm?.resetWasmHostBridge?.();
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
    const initScripts = this.initScripts.slice();
    if (o.expectIframeInstalls === true) {
      initScripts.push("globalThis.__ksDeferLoadGate = true;");
    }
    initScripts.push(PAGE_SHIM_SCRIPT);
    const initParams = { scripts: initScripts };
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
      this.wasm.preload(docUrl, 200, docContentType, enc.encode(htmlText));
    }
    let effectiveHtml = await this.prepareModuleScripts(htmlText, docUrl);
    const subs = scanSubresources(effectiveHtml, docUrl);
    const criticalScripts = [];
    const criticalStyles = [];
    const deferred = [];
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
    this.bufferingNavs = true;
    this.bufferedSameDocNavs = [];
    this.detachedFrames.clear();
    this.pendingDocumentReopened = false;
    const metrics = this.wasm.loadPage(
      docUrl,
      effectiveHtml,
      !this.scriptExecutionDisabled,
      false,
    );
    html = "";
    htmlText = "";
    effectiveHtml = "";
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

  flushDeferredDynamicScripts() {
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

  async installIframeContent(params) {
    const p = params || {};
    const install = typeof p.html === "string"
      ? { ...p, html: stripXhtmlStyleCdata(p.html) }
      : p;
    const out = this.ksCall("__ks.installIframeContent", install);
    if (out && out.ok !== false) this.dispatchLoadEventForNode(p.ownerBackendNodeId);
    await this.flushHostEvents({ pumpAsync: false });
    return { ok: Boolean(out && out.ok !== false) };
  }

  async iframeInstallsSettled() {
    await this.releaseDeferredLoadInner();
    return { ok: true };
  }

  async releaseDeferredLoadInner() {
    if (!this.loadGatePending) return false;
    this.loadGatePending = false;
    const expression =
      "(function(){var f=globalThis.__ksDeferredLoadFlush;" +
      "if(typeof f!=='function')return false;" +
      "try{return f()===true;}catch(e){return false;}})()";
    try {
      this.wasm.cdp("Runtime.evaluate", {
        expression,
        returnByValue: true,
        awaitPromise: false,
      });
    } catch {}
    try {
      await this.flushHostEvents({ pumpAsync: false });
    } catch {}
    return true;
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
      const contentType = response.headers?.get?.("content-type") || "";
      const bytes = await this.readResponseBytes(response);
      const html = bytes ? decodeHtmlResponseBytes(bytes, contentType) : "";
      return { url: finalUrl, html: stripXhtmlStyleCdata(html) };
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
      html: stripXhtmlStyleCdata(html),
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
    const params = { binary: true };
    if (a.clip !== undefined) params.clip = a.clip;
    if (typeof a.omitBackground === "boolean") params.omitBackground = a.omitBackground;
    if (typeof a.documentCrop === "boolean") params.documentCrop = a.documentCrop;
    let out = null;
    try {
      out = this.ksCall("__ks.recordScene", params);
    } catch {}
    let scene = new Uint8Array(0);
    if (out && typeof out.sceneLen === "number" && out.sceneLen > 0) {
      try {
        scene = this.wasm.takeLastScene();
      } catch {}
    } else if (out && typeof out.sceneBase64 === "string") {
      scene = base64ToBytes(out.sceneBase64);
    }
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

  dispatchWindowResize() {
    try {
      this.wasm.cdp("Runtime.evaluate", {
        expression: "window.dispatchEvent(new Event('resize'))",
        returnByValue: true,
        awaitPromise: false,
      });
    } catch {}
  }

  setViewport(args) {
    const prevWidth = this.viewportWidth;
    const prevHeight = this.viewportHeight;
    const width = typeof args?.width === "number" ? args.width : prevWidth;
    const height = typeof args?.height === "number" ? args.height : prevHeight;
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
    if (this.pageLoaded && (width !== prevWidth || height !== prevHeight)) {
      this.dispatchWindowResize();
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
        const hostNow =
          typeof a.nowMs === "number" && Number.isFinite(a.nowMs) ? a.nowMs : Date.now();
        const elapsed = Math.round(Math.max(16, Math.min(250, this.smoothFrameMs)));
        let fired = 0;
        const advanced = this.ksCall("__ks.pumpTimers", { advanceMs: elapsed }) || {};
        if (typeof advanced.fired === "number") fired += advanced.fired;
        const flushed = await this.flushHostEvents({ pumpAsync: false });
        if (typeof flushed.fired === "number") fired += flushed.fired;
        if (fired > 0) {
          this.seq += 1;
          // Fast EMA (alpha 0.35) of the real fired-frame period: no slew cap, so Edge's
          // 50-100 ms frames converge in a few frames while single-frame jitter stays smooth.
          const gap = this.lastFiredHostMs > 0 ? hostNow - this.lastFiredHostMs : 0;
          const rawElapsed =
            this.lastFiredHostMs > 0
              ? Math.max(16, Math.min(250, hostNow - this.lastFiredHostMs))
              : 33;
          if (this.lastFiredHostMs <= 0 || gap <= 1000) {
            this.smoothFrameMs = Math.max(
              16,
              Math.min(250, this.smoothFrameMs * 0.65 + rawElapsed * 0.35),
            );
          }
          this.lastFiredHostMs = hostNow;
          this.timerClockAt = hostNow;
          this.ticksSinceClockMove = 0;
        } else if (hostNow - this.timerClockAt > 4000) {
          this.timerClockAt = hostNow;
          this.ticksSinceClockMove = 0;
        }
        const nextTimerMs =
          typeof advanced.nextTimerMs === "number" ? advanced.nextTimerMs : undefined;
        return {
          seq: this.seq,
          animating: fired > 0,
          pumped: fired,
          idle: fired === 0,
          ...(fired > 0
            ? { nextRafDelayMs: 1 }
            : nextTimerMs !== undefined && nextTimerMs <= 50
              ? { nextRafDelayMs: Math.max(1, Math.round(nextTimerMs)) }
              : {}),
        };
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
      case "getMemoryStats": {
        const out = { bytes: this.wasm.memoryBytes(), initialBytes: 0, deltaBytes: 0 };
        if (typeof this.wasm.allocStats === "function") {
          const stats = this.wasm.allocStats();
          out.liveBytes = stats.liveBytes;
          out.peakBytes = stats.peakBytes;
        }
        return out;
      }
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
      case "snapshotMemoryMeta":
        return {
          memBytes: this.wasm.memoryBytes(),
          url: this.url,
          seq: this.seq,
          timerClockAt: this.timerClockAt,
          smoothFrameMs: this.smoothFrameMs,
          ticksSinceClockMove: this.ticksSinceClockMove,
          width: this.viewportWidth,
          height: this.viewportHeight,
          inFlightLoads:
            this.activeAsyncDeliveries + this.preloadTasks.size + this.pendingPreloads.length,
          openSockets: this.wsSockets.size,
          wasmHandles: this.wasm.wasmHandleCount(),
          cryptoKeys: this.cryptoKeys.size,
          pageLoaded: this.pageLoaded === true,
        };
      case "readMemoryChunk":
        return this.wasm.readMemoryChunk(a.offset, a.length);
      case "beginMemoryRestore": {
        const memBytes =
          typeof a.memBytes === "number" && Number.isFinite(a.memBytes)
            ? Math.max(0, Math.floor(a.memBytes))
            : 0;
        const grown = this.wasm.growMemoryTo(memBytes);
        if (typeof a.url === "string") this.url = a.url;
        if (typeof a.seq === "number" && Number.isFinite(a.seq)) this.seq = a.seq;
        if (typeof a.timerClockAt === "number" && Number.isFinite(a.timerClockAt)) {
          this.timerClockAt = a.timerClockAt;
        }
        if (typeof a.smoothFrameMs === "number" && Number.isFinite(a.smoothFrameMs)) {
          this.smoothFrameMs = a.smoothFrameMs;
        }
        if (
          typeof a.ticksSinceClockMove === "number" &&
          Number.isFinite(a.ticksSinceClockMove)
        ) {
          this.ticksSinceClockMove = a.ticksSinceClockMove;
        }
        if (typeof a.width === "number" && Number.isFinite(a.width)) {
          this.viewportWidth = a.width;
        }
        if (typeof a.height === "number" && Number.isFinite(a.height)) {
          this.viewportHeight = a.height;
        }
        return { ok: true, memBytes: grown };
      }
      case "writeMemoryChunk": {
        const ok = this.wasm.writeMemoryChunk(a.offset, a.bytes);
        return ok ? { ok: true } : { ok: false, error: "drop-v8: writeMemoryChunk out of bounds" };
      }
      case "snapshotWasmState":
        return this.wasm.snapshotWasmState();
      case "readWasmMemoryChunk":
        return this.wasm.readWasmMemoryChunk(a.key, a.offset, a.length);
      case "beginWasmRestore":
        return this.wasm.beginWasmRestore(a);
      case "writeWasmMemoryChunk":
        return this.wasm.writeWasmMemoryChunk(a.key, a.offset, a.bytes);
      case "finishWasmRestore":
        return this.wasm.finishWasmRestore(a.memories);
      case "finishMemoryRestore": {
        const restored = this.wasm.finishMemoryRestore(a.galeJsMeta) || {};
        const ok = restored.ok !== false;
        const reattached = typeof restored.reattached === "number" ? restored.reattached : 0;
        const jsLinked = restored.jsLinked === true;
        const jsEntries = typeof restored.jsEntries === "number" ? restored.jsEntries : 0;
        const jsError = typeof restored.jsError === "string" ? restored.jsError : "";
        if (ok) {
          this.inited = true;
          this.pageLoaded = true;
          this.uaFontsLoaded = true;
        }
        return {
          ok,
          reattached,
          jsLinked,
          jsEntries,
          jsError,
          stats: this.wasm.galeStats(),
          jsStats: this.wasm.jsGaleStats(),
        };
      }
      case "startJsGaleLearn":
        return { ok: this.wasm.startJsGaleLearn() };
      case "compileGaleJs":
        return this.wasm.compileGaleJs(a.bits);
      case "jsGaleStats":
        return {
          linked: this.wasm.isJsGaleLinked(),
          stats: this.wasm.jsGaleStats(),
        };
      case "takeGaleEmitted":
        return {
          emitted: this.wasm.takeGaleEmitted(),
          stats: this.wasm.galeStats(),
          jsGaleReady: this.wasm.hasJsGale(),
          jsGaleLearning: this.wasm.isJsGaleLearning(),
          jsGaleLinked: this.wasm.isJsGaleLinked(),
          jsStats: this.wasm.isJsGaleLinked() ? this.wasm.jsGaleStats() : "",
          inFlightLoads:
            this.activeAsyncDeliveries + this.preloadTasks.size + this.pendingPreloads.length,
          openSockets: this.wsSockets.size,
          wasmHandles: this.wasm.wasmHandleCount(),
          cryptoKeys: this.cryptoKeys.size,
          pageLoaded: this.pageLoaded === true,
        };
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
