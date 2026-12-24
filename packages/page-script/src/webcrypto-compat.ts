// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebCrypto handle protection for page-script. structuredClone's CryptoKey codec lives in
// structured-clone-compat.ts; cloned handles are unwrapped before reaching native subtle.

import { installStructuredCloneCompat, unwrapCryptoKey } from "./structured-clone-compat.ts";

type SubtleMethodName =
  | "encrypt"
  | "decrypt"
  | "sign"
  | "verify"
  | "exportKey"
  | "deriveBits"
  | "deriveKey"
  | "wrapKey"
  | "unwrapKey";

const PATCHED_SUBTLE_OBJECTS = new WeakSet<object>();

function isObject(value: unknown): value is object {
  return typeof value === "object" && value !== null;
}

function unwrapKeyAt(args: unknown[], index: number): void {
  if (index < args.length) args[index] = unwrapCryptoKey(args[index]);
}

function unwrapAlgorithmPublic(algorithm: unknown): unknown {
  if (!isObject(algorithm)) return algorithm;
  const publicValue: unknown = Reflect.get(algorithm, "public");
  if (publicValue === undefined) return algorithm;
  const unwrapped = unwrapCryptoKey(publicValue);
  if (unwrapped === publicValue) return algorithm;
  return { ...algorithm, public: unwrapped };
}

function unwrapAlgorithmPublicAt(args: unknown[], index: number): void {
  if (index < args.length) args[index] = unwrapAlgorithmPublic(args[index]);
}

const SUBTLE_ARG_UNWRAPPERS: Record<SubtleMethodName, (args: unknown[]) => void> = {
  encrypt: (args) => unwrapKeyAt(args, 1),
  decrypt: (args) => unwrapKeyAt(args, 1),
  sign: (args) => unwrapKeyAt(args, 1),
  verify: (args) => unwrapKeyAt(args, 1),
  exportKey: (args) => unwrapKeyAt(args, 1),
  deriveBits: (args) => {
    unwrapAlgorithmPublicAt(args, 0);
    unwrapKeyAt(args, 1);
  },
  deriveKey: (args) => {
    unwrapAlgorithmPublicAt(args, 0);
    unwrapKeyAt(args, 1);
  },
  wrapKey: (args) => {
    unwrapKeyAt(args, 1);
    unwrapKeyAt(args, 2);
  },
  unwrapKey: (args) => unwrapKeyAt(args, 2),
};

function patchSubtleCrypto(subtle: object): void {
  if (PATCHED_SUBTLE_OBJECTS.has(subtle)) return;
  PATCHED_SUBTLE_OBJECTS.add(subtle);
  for (const name of Object.keys(SUBTLE_ARG_UNWRAPPERS) as SubtleMethodName[]) {
    const native = Reflect.get(subtle, name);
    if (typeof native !== "function") continue;
    const unwrap = SUBTLE_ARG_UNWRAPPERS[name];
    try {
      Object.defineProperty(subtle, name, {
        value: function (this: unknown, ...args: unknown[]): unknown {
          unwrap(args);
          return Reflect.apply(native, this, args);
        },
        writable: true,
        configurable: true,
      });
    } catch {
      /* host may lock the method */
    }
  }
}

export function installWebCryptoCompat(targetGlobal?: object): void {
  const globalObject = targetGlobal ?? globalThis;
  installStructuredCloneCompat(globalObject);
  const cryptoObject: unknown = Reflect.get(globalObject, "crypto");
  if (!isObject(cryptoObject)) return;
  const subtle: unknown = Reflect.get(cryptoObject, "subtle");
  if (isObject(subtle)) patchSubtleCrypto(subtle);
}
