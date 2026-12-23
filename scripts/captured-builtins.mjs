// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page shares its global with our bundles and can replace a built-in there. These bindings
// of the module keep the original for our own code, and the define map points static calls at them.
const GLOBAL_NAMES = ["Array", "ArrayBuffer", "Object", "Proxy", "Reflect"];
export const CAPTURED_STATICS = {
  Object: {
    getOwnPropertyDescriptor: "gopd",
    getOwnPropertyDescriptors: "gopds",
    getOwnPropertyNames: "gopn",
    getOwnPropertySymbols: "gops",
    defineProperty: "dp",
    defineProperties: "dps",
    getPrototypeOf: "gpo",
    setPrototypeOf: "spo",
    create: "create",
    keys: "keys",
    values: "values",
    entries: "entries",
    assign: "assign",
    freeze: "freeze",
    isFrozen: "isFrozen",
    isExtensible: "isExt",
    preventExtensions: "preventExt",
    seal: "seal",
    hasOwn: "hasOwn",
    is: "is",
    fromEntries: "fromEntries",
  },
  Reflect: {
    apply: "apply",
    construct: "construct",
    get: "get",
    set: "set",
    has: "has",
    ownKeys: "ownKeys",
    defineProperty: "dp",
    deleteProperty: "del",
    getOwnPropertyDescriptor: "gopd",
    getPrototypeOf: "gpo",
    setPrototypeOf: "spo",
    isExtensible: "isExt",
    preventExtensions: "preventExt",
  },
};
const capturedName = (owner, short) => `__ks${owner[0]}_${short}`;

export const CAPTURED_DEFINE = Object.fromEntries(
  Object.entries(CAPTURED_STATICS).flatMap(([owner, methods]) =>
    Object.entries(methods).map(([method, short]) => [
      `${owner}.${method}`,
      capturedName(owner, short),
    ]),
  ),
);

const captures = GLOBAL_NAMES.map((name) => `${name} = globalThis.${name}`);
for (const [owner, methods] of Object.entries(CAPTURED_STATICS)) {
  for (const [method, short] of Object.entries(methods)) {
    captures.push(`${capturedName(owner, short)} = ${owner}.${method}`);
  }
}
export const CAPTURED_BUILTINS = `const ${captures.join(", ")};\n`;
