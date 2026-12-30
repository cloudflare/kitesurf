// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export const VIEWPORT = { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false };
export const USER_AGENT =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";

// Runs inside the page before its own scripts.
function installShim(epochMs) {
  const NativeDate = Date;
  const t0 = performance.now();
  const now = () => epochMs + Math.round(performance.now() - t0);
  function ShimDate(...args) {
    if (!new.target) return new NativeDate(now()).toString();
    return new NativeDate(...(args.length ? args : [now()]));
  }
  ShimDate.prototype = NativeDate.prototype;
  Object.assign(ShimDate, { now, parse: NativeDate.parse, UTC: NativeDate.UTC });
  globalThis.Date = ShimDate;

  let seed = 0x9e3779b9;
  function next() {
    seed ^= seed << 13;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    return seed >>> 0;
  }
  Math.random = () => next() / 4294967296;
  const cryptoObj = globalThis.crypto;
  if (!cryptoObj) return;
  cryptoObj.getRandomValues = (array) => {
    const view = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
    for (let i = 0; i < view.length; i++) view[i] = next() & 255;
    return array;
  };
  cryptoObj.randomUUID = () => {
    const b = new Uint8Array(16);
    for (let i = 0; i < 16; i++) b[i] = next() & 255;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  };
}

/** @param {number} epochMs @returns {string} */
export function shimSource(epochMs) {
  return `(${installShim.toString()})(${Number(epochMs) || 0});`;
}

/** @param {object} cdp @param {{ epochMs?: number }} [options] @returns {Promise<object>} */
export async function openPage(cdp, { epochMs = Date.now() } = {}) {
  // Cookies, storage and the HTTP cache of one page must not reach the next.
  const { browserContextId } = await cdp.send("Target.createBrowserContext");
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  const call = (method, params) => cdp.send(method, params || {}, sessionId);
  await call("Page.enable");
  await call("Runtime.enable");
  await call("Emulation.setDeviceMetricsOverride", VIEWPORT);
  await call("Network.setUserAgentOverride", { userAgent: USER_AGENT });
  const media = { features: [{ name: "prefers-reduced-motion", value: "reduce" }] };
  await call("Emulation.setEmulatedMedia", media).catch(() => {});
  await call("Page.addScriptToEvaluateOnNewDocument", { source: shimSource(epochMs) });
  const close = async () => {
    await cdp.send("Target.closeTarget", { targetId }).catch(() => {});
    await cdp.send("Target.disposeBrowserContext", { browserContextId }).catch(() => {});
  };
  return { sessionId, targetId, close };
}

/**
 * @param {object} cdp @param {string} sessionId
 * @param {{ pending: () => number, loadMs?: number, idleMs?: number, maxIdleMs?: number }} options
 * @returns {Promise<{ loaded: boolean, idle: boolean }>}
 */
export async function waitUntilQuiet(cdp, sessionId, options) {
  const { pending, loadMs = 20000, idleMs = 1000, maxIdleMs = 10000 } = options;
  const start = Date.now();
  const evalExpr = (expression) =>
    cdp.send("Runtime.evaluate", { expression, returnByValue: true }, sessionId);
  let loaded = false;
  let quietSince = null;
  while (Date.now() - start < loadMs + maxIdleMs) {
    const res = await evalExpr("document.readyState");
    if (res.result.value === "complete") loaded = true;
    if (pending() > 0 || !loaded) quietSince = null;
    else if (quietSince == null) quietSince = Date.now();
    else if (Date.now() - quietSince >= idleMs) return { loaded, idle: true };
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return { loaded, idle: false };
}
