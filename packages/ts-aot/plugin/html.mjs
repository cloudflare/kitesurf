// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML `<script>` attribute stamper for dual-bundle delivery:
//   <script type="module" src="/assets/app.js" data-ks-wasm="/assets/app.gale.wasm" data-ks-abi="1"></script>
// Chrome, Safari, and Firefox ignore `data-ks-*` and execute `app.js`; Kitesurf fetches the
// `.gale.wasm` artifact when `data-ks-abi` matches and falls back cleanly on mismatch.

import { KS_ABI_VERSION } from "./abi.mjs";

const SCRIPT_TAG_RE = /<script\b([^>]*)>/gi;
const SRC_ATTR_RE = /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i;

/**
 * Normalizes a script `src` path so `/assets/app.js`, `./assets/app.js`, and `assets/app.js`
 * match the bundle file name `assets/app.js`.
 * @param {string} raw
 * @returns {string}
 */
function normalizeAssetKey(raw) {
  const noQuery = raw.split(/[?#]/, 1)[0] ?? raw;
  return noQuery.replace(/^\.?\//, "");
}

/**
 * Stamps `data-ks-wasm`, `data-ks-abi`, and optional `data-ks-wasmgc` onto matching `<script>` tags.
 * @param {string} html
 * @param {Map<string, string | { gale?: string, wasmgc?: string }> | Record<string, string | { gale?: string, wasmgc?: string }>} jsToWasm
 * @param {number} [abiVersion]
 * @returns {string}
 */
export function stampHtmlWithKsWasm(html, jsToWasm, abiVersion = KS_ABI_VERSION) {
  const map = jsToWasm instanceof Map ? jsToWasm : new Map(Object.entries(jsToWasm));
  if (map.size === 0) return html;
  const normalized = new Map();
  for (const [jsPath, target] of map.entries()) {
    const entry = typeof target === "string" ? { gale: target } : target;
    normalized.set(normalizeAssetKey(jsPath), entry);
  }

  return html.replace(SCRIPT_TAG_RE, (fullTag, attrs) => {
    if (/\bdata-ks-wasm\s*=/i.test(attrs)) return fullTag;
    const match = SRC_ATTR_RE.exec(attrs);
    if (!match) return fullTag;
    const rawSrc = match[1] ?? match[2] ?? match[3] ?? "";
    const entry = normalized.get(normalizeAssetKey(rawSrc));
    if (!entry) return fullTag;
    const prefix = rawSrc.startsWith("/") ? "/" : rawSrc.startsWith("./") ? "./" : "";
    const fmt = (file) =>
      file.startsWith("/") || file.startsWith("./") ? file : `${prefix}${file}`;
    let extra = "";
    if (entry.gale) {
      extra += ` data-ks-wasm="${fmt(entry.gale)}" data-ks-abi="${abiVersion}"`;
    }
    if (entry.wasmgc) {
      extra += ` data-ks-wasmgc="${fmt(entry.wasmgc)}"`;
    }
    return extra ? `<script${attrs}${extra}>` : fullTag;
  });
}
