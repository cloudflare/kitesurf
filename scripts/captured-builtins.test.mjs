// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import test from "node:test";

import { assertNoUncapturedBuiltins } from "../packages/dom-shim/scripts/minify.mjs";
import { CAPTURED_BUILTINS, CAPTURED_DEFINE } from "./captured-builtins.mjs";

test("a bundle with an uncaptured static call fails the capture check", () => {
  for (const call of [
    "Object.getOwnPropertyDescriptor",
    "Object.defineProperty",
    "Reflect.apply",
    "Reflect.get",
  ]) {
    assert.throws(
      () => assertNoUncapturedBuiltins(`${call}(a, b);`, "fixture"),
      new RegExp(`fixture: uncaptured ${call.replace(".", "\\.")}\\(`),
    );
  }
});

test("the capture check accepts globals used as values, receivers and aliases", () => {
  const safe = [
    "const Object = globalThis.Object;",
    "const keys = Object.keys;",
    "Object.prototype; typeof Object; Object(x); x instanceof Object;",
    "x.constructor === Object; Reflect.get;",
    'const text = "Object.getOwnPropertyDescriptor(x)";',
    "// Reflect.apply(f, r, a)",
  ].join("\n");
  assert.doesNotThrow(() => assertNoUncapturedBuiltins(safe, "fixture"));
});

test("every listed static has a define rewrite and a captured binding", () => {
  const expected = {
    Object: [
      "getOwnPropertyDescriptor",
      "getOwnPropertyDescriptors",
      "getOwnPropertyNames",
      "getOwnPropertySymbols",
      "defineProperty",
      "defineProperties",
      "getPrototypeOf",
      "setPrototypeOf",
      "create",
      "keys",
      "values",
      "entries",
      "assign",
      "freeze",
      "isFrozen",
      "isExtensible",
      "preventExtensions",
      "seal",
      "hasOwn",
      "is",
      "fromEntries",
    ],
    Reflect: [
      "apply",
      "construct",
      "get",
      "set",
      "has",
      "ownKeys",
      "defineProperty",
      "deleteProperty",
      "getOwnPropertyDescriptor",
      "getPrototypeOf",
      "setPrototypeOf",
      "isExtensible",
      "preventExtensions",
    ],
  };
  for (const [owner, methods] of Object.entries(expected)) {
    for (const method of methods) {
      const key = `${owner}.${method}`;
      const captured = CAPTURED_DEFINE[key];
      assert.match(captured ?? "", /^__ks[OR]_/, key);
      assert.ok(CAPTURED_BUILTINS.includes(`${captured} = ${key}`), key);
    }
  }
  assert.ok(CAPTURED_BUILTINS.includes("Object = globalThis.Object"));
  assert.ok(CAPTURED_BUILTINS.includes("Reflect = globalThis.Reflect"));
});
