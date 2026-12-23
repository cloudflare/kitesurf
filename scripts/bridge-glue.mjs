// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// JavaScript that build-wasm.mjs puts into the private scope of the wasm glue. Each function does
// in one call what Rust would need several for. packages/core/src/js/wind_v8_host/glue.rs imports
// them and documents the results.
export const BRIDGE_GLUE = `
const __ksWeakMapGet = Function.prototype.call.bind(WeakMap.prototype.get);
const __ksMapGet = Function.prototype.call.bind(Map.prototype.get);
const __ksMapSet = Function.prototype.call.bind(Map.prototype.set);
const __ksMapClear = Function.prototype.call.bind(Map.prototype.clear);
const __ksOwnDescriptor = Object.getOwnPropertyDescriptor;
function __ks_bridge_id(map, value) {
  const id = __ksWeakMapGet(map, value);
  return id === undefined ? -1 : id;
}
function __ks_bridge_classify(proxies, intrinsics, handles, value) {
  if (value === undefined) return 0;
  if (value === null) return 1;
  switch (typeof value) {
    case "boolean":
      return value ? 3 : 2;
    case "number":
      return 4;
    case "string":
      return 5;
    case "symbol":
      return 6;
    case "bigint":
      return 7;
  }
  let id = __ksWeakMapGet(proxies, value);
  if (id !== undefined) return 10 * 4294967296 + id;
  id = __ksWeakMapGet(intrinsics, value);
  if (id !== undefined) return 11 * 4294967296 + id;
  id = __ksWeakMapGet(handles, value);
  if (id !== undefined) return 12 * 4294967296 + id;
  return typeof value === "function" ? 9 : 8;
}
// V8 cannot tell if an object is a Proxy, so the page's Proxy constructor records what it makes.
const __ksPageProxies = new WeakSet();
const __ksIsPageProxy = Function.prototype.call.bind(WeakSet.prototype.has, __ksPageProxies);
const __ksAddPageProxy = Function.prototype.call.bind(WeakSet.prototype.add, __ksPageProxies);
const __ksPageProxyHookKey = Symbol.for("kitesurf.bridge.pageProxies");
const __ksPageProxyHooks = Object.freeze({
  mark(proxy) {
    __ksAddPageProxy(proxy);
  },
  isProxy(value) {
    return __ksIsPageProxy(value);
  },
});
try {
  __ksReflectDefine(globalThis, __ksPageProxyHookKey, {
    value: __ksPageProxyHooks,
    writable: false,
    enumerable: false,
    configurable: true,
  });
} catch {}
export function __ks_wrap_proxy_constructor(NativeProxy) {
  const revocable = NativeProxy.revocable;
  const wrapped = new NativeProxy(NativeProxy, {
    construct(target, args, newTarget) {
      const result = __ksReflectConstruct(target, args, newTarget);
      __ksAddPageProxy(result);
      return result;
    },
  });
  __ksReflectDefine(NativeProxy, "revocable", {
    value: {
      revocable(target, handler) {
        const result = __ksCapturedApply(revocable, NativeProxy, [target, handler]);
        __ksAddPageProxy(result.proxy);
        return result;
      },
    }.revocable,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  return wrapped;
}
function __ks_bridge_runs_traps(target, inherited) {
  if (target === null) return false;
  if (typeof target !== "object" && typeof target !== "function") return false;
  for (let steps = 0; ; steps++) {
    if (__ksIsPageProxy(target)) return true;
    if (!inherited) return false;
    if (steps >= 64) return true;
    try {
      target = __ksReflectGetProto(target);
    } catch {
      return true;
    }
    if (target === null) return false;
  }
}
let __ksReadFlags = 0;
function __ks_bridge_own_flags(target, key) {
  if (__ksIsPageProxy(target)) return 0;
  try {
    const desc = __ksOwnDescriptor(target, key);
    if (desc === undefined) return 0;
    return (
      1 |
      (typeof desc.get === "function" || typeof desc.set === "function" ? 2 : 0) |
      (desc.writable === true ? 4 : 0) |
      (desc.enumerable === true ? 8 : 0) |
      (desc.configurable === true ? 16 : 0)
    );
  } catch {
    return 0;
  }
}
function __ks_bridge_gopd(target, key) {
  return __ksOwnDescriptor(target, key);
}
function __ks_bridge_has_own(target, key) {
  if (__ksIsPageProxy(target)) return true;
  try {
    return __ksOwnDescriptor(target, key) !== undefined;
  } catch {
    return true;
  }
}
function __ks_bridge_get(target, key, receiver, hasReceiver, wantsFlags) {
  // A getter can come back here, so the flags are stored after the read.
  const flags = wantsFlags ? __ks_bridge_own_flags(target, key) : 0;
  try {
    return hasReceiver ? __ksReflectGet(target, key, receiver) : target[key];
  } finally {
    __ksReadFlags = flags;
  }
}
function __ks_bridge_read_flags() {
  return __ksReadFlags;
}
function __ks_bridge_call(method, receiver, count, a, b, c) {
  const args = count === 0 ? [] : count === 1 ? [a] : count === 2 ? [a, b] : [a, b, c];
  return __ksCapturedApply(method, receiver, args);
}
// Returns the get and getOwnPropertyDescriptor traps that read a Wind object by name number.
function __ks_bridge_read_traps(targets, proxies, readFast, readSlow, describe, remember) {
  const names = new Map();
  let count = 0;
  function nameOf(key) {
    if (typeof key !== "string" || key.length > 64 || key === "constructor") return -1;
    const known = __ksMapGet(names, key);
    if (known !== undefined) return known;
    if (count === 1024) {
      __ksMapClear(names);
      count = 0;
    }
    const n = count;
    if (remember(n, key) !== true) return -1;
    __ksMapSet(names, key, n);
    count = n + 1;
    return n;
  }
  function getTrap(target, key, receiver) {
    const id = __ksWeakMapGet(targets, target);
    if (id !== undefined) {
      const n = nameOf(key);
      if (n >= 0 && __ksWeakMapGet(proxies, receiver) === id) return readFast(id, n);
    }
    return readSlow(target, key, receiver);
  }
  function describeTrap(target, key) {
    return describe(target, key, nameOf(key));
  }
  return [getTrap, describeTrap];
}
`;
