// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/** @param {string} endpoint @param {{ timeoutMs?: number }} [options] @returns {Promise<object>} */
export function connect(endpoint, { timeoutMs = 20000 } = {}) {
  const ws = new WebSocket(endpoint);
  let seq = 0;
  let isClosed = false;
  let resolveClosed = () => {};
  const pending = new Map();
  const listeners = new Map();
  const closed = new Promise((resolve) => (resolveClosed = resolve));

  function failAll(reason) {
    isClosed = true;
    for (const entry of pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(new Error(reason));
    }
    pending.clear();
    resolveClosed();
  }

  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (msg.id && pending.has(msg.id)) {
      const entry = pending.get(msg.id);
      pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(new Error(msg.error.message || "CDP error"));
      else entry.resolve(msg.result);
      return;
    }
    const set = msg.method && listeners.get(msg.method);
    if (set) for (const fn of [...set]) fn(msg.params || {}, msg.sessionId);
  });
  for (const name of ["close", "error"])
    ws.addEventListener(name, () => failAll(`CDP socket ${name}`));

  /** @param {string} method @param {object} [params] @param {string} [sessionId] */
  function send(method, params = {}, sessionId) {
    if (isClosed) return Promise.reject(new Error("CDP socket closed"));
    return new Promise((resolve, reject) => {
      const id = ++seq;
      const timer = setTimeout(() => reject(new Error(`no answer to ${method}`)), timeoutMs);
      pending.set(id, { resolve, reject, timer });
      const msg = { id, method, params };
      if (sessionId) msg.sessionId = sessionId;
      ws.send(JSON.stringify(msg));
    });
  }

  /** @param {string} method @param {Function} fn @returns {() => void} */
  function on(method, fn) {
    if (!listeners.has(method)) listeners.set(method, new Set());
    const set = listeners.get(method);
    set.add(fn);
    return () => set.delete(fn);
  }

  function close() {
    ws.close();
    failAll("CDP socket closed");
  }

  let openTimer;
  const opened = new Promise((resolve, reject) => {
    openTimer = setTimeout(() => reject(new Error("no answer to WebSocket open")), timeoutMs);
    ws.onopen = resolve;
    ws.onerror = () => reject(new Error("CDP socket error"));
  }).finally(() => clearTimeout(openTimer));
  return opened.then(() => ({ send, on, close, closed }));
}
