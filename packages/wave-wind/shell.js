// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Thin V8/workerd I/O shell for wave-wind (~3 KB vs. 1.8 MB dom-shim + page-script + wasm-glue).
// V8 never runs page JS or holds DOM wrappers; it bridges I/O and forwards KSC0 frames.

const enc = new TextEncoder();
const dec = new TextDecoder();

export class WaveWindShell {
  constructor(instance) {
    this.exports = instance.exports;
    this.memory = instance.exports.memory;
  }

  static async create(wasmModule, width = 1280, height = 800) {
    const instance = await WebAssembly.instantiate(wasmModule, {
      env: { ww_wasm_host_call: () => 0, ww_wasm_call_num: () => 0, ww_wasm_mem_sync: () => 0xffffffff },
    });
    const shell = new WaveWindShell(instance);
    if (shell.exports.ww_init(width, height) !== 0) {
      throw new Error("ww_init failed");
    }
    return shell;
  }

  _writeBytes(bytes) {
    const ptr = this.exports.ww_alloc(bytes.length);
    new Uint8Array(this.memory.buffer, ptr, bytes.length).set(bytes);
    return ptr;
  }

  _readResult(len) {
    if (!len) return new Uint8Array(0);
    const ptr = this.exports.ww_result_ptr();
    return new Uint8Array(this.memory.buffer, ptr, len).slice();
  }

  preload(url, status, contentType, bodyBytes) {
    const u = enc.encode(url);
    const c = enc.encode(contentType);
    const b = bodyBytes instanceof Uint8Array ? bodyBytes : enc.encode(String(bodyBytes));
    const up = this._writeBytes(u);
    const cp = this._writeBytes(c);
    const bp = this._writeBytes(b);
    this.exports.ww_preload(up, u.length, cp, c.length, bp, b.length, status);
    this.exports.ww_dealloc(up, u.length);
    this.exports.ww_dealloc(cp, c.length);
    this.exports.ww_dealloc(bp, b.length);
  }

  loadPage(url, html, { runScripts = true, paint = true } = {}) {
    const u = enc.encode(url);
    const h = enc.encode(html);
    const up = this._writeBytes(u);
    const hp = this._writeBytes(h);
    const len = this.exports.ww_load_page(up, u.length, hp, h.length, runScripts ? 1 : 0, paint ? 1 : 0);
    this.exports.ww_dealloc(up, u.length);
    this.exports.ww_dealloc(hp, h.length);
    return JSON.parse(dec.decode(this._readResult(len)));
  }

  evalJs(source) {
    const s = enc.encode(source);
    const sp = this._writeBytes(s);
    const len = this.exports.ww_eval(sp, s.length);
    this.exports.ww_dealloc(sp, s.length);
    return dec.decode(this._readResult(len));
  }

  renderKsc0() {
    const len = this.exports.ww_render_ksc0();
    return this._readResult(len);
  }

  cdp(method, params = {}) {
    const m = enc.encode(method);
    const p = enc.encode(typeof params === "string" ? params : JSON.stringify(params));
    const mp = this._writeBytes(m);
    const pp = this._writeBytes(p);
    const len = this.exports.ww_cdp(mp, m.length, pp, p.length);
    this.exports.ww_dealloc(mp, m.length);
    this.exports.ww_dealloc(pp, p.length);
    return JSON.parse(dec.decode(this._readResult(len)));
  }

  wasmMemoryBytes() {
    return this.memory.buffer.byteLength;
  }
}
