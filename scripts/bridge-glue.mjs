// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// JavaScript that build-wasm.mjs puts into the private scope of the wasm glue. Each function does
// in one call what Rust would need several for. packages/core/src/js/wind_v8_host/glue.rs imports
// them and documents the results.
export const BRIDGE_GLUE = `
const __ksWeakMapGet = Function.prototype.call.bind(WeakMap.prototype.get);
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
const __ksOwnDescriptor = Object.getOwnPropertyDescriptor;
let __ksReadFlags = 0;
function __ks_bridge_own_flags(target, key) {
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
function __ks_bridge_descriptor(fields, value, get, set) {
  // Most properties are plain data with all four fields.
  if ((fields & 0x157) === 0x151) {
    return {
      value,
      writable: (fields & 8) !== 0,
      enumerable: (fields & 32) !== 0,
      configurable: (fields & 128) !== 0,
    };
  }
  const desc = {};
  if (fields & 1) desc.value = value;
  if (fields & 2) desc.get = get;
  if (fields & 4) desc.set = set;
  if (fields & 16) desc.writable = (fields & 8) !== 0;
  if (fields & 64) desc.enumerable = (fields & 32) !== 0;
  if (fields & 256) desc.configurable = (fields & 128) !== 0;
  return desc;
}
function __ks_bridge_call(method, receiver, count, a, b, c) {
  const args = count === 0 ? [] : count === 1 ? [a] : count === 2 ? [a, b] : [a, b, c];
  return __ksCapturedApply(method, receiver, args);
}
`;
