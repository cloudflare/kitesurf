// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CryptoKey structured serialization coverage for page-script's
// webcrypto-compat.ts. It lives under packages/engine because that test target
// depends on page-script, unlike //packages/dom-shim:vitest.

import { beforeAll, describe, expect, it } from "vitest";
import {
  containsCryptoKey,
  createClonedCryptoKey,
  decodeCryptoKeys,
  encodeCryptoKeys,
  installWebCryptoCompat,
  unwrapCryptoKey,
  wrapStructuredCloneForCryptoKey,
  type CryptoKeyCloneContext,
} from "../../page-script/src/webcrypto-compat.js";

const capturedStructuredClone = globalThis.structuredClone;
const nativeStructuredClone: (value: unknown, options?: unknown) => unknown = (value, options) => {
  if (options === undefined) return capturedStructuredClone(value);
  return capturedStructuredClone(value, options as StructuredSerializeOptions);
};

function keyOf(value: CryptoKey | CryptoKeyPair): CryptoKey {
  if (value instanceof CryptoKey) return value;
  throw new Error("expected a CryptoKey");
}

function pairOf(value: CryptoKey | CryptoKeyPair): CryptoKeyPair {
  if (value instanceof CryptoKey) throw new Error("expected a CryptoKeyPair");
  return value;
}

async function generateAesCbc(extractable = true): Promise<CryptoKey> {
  const key = await crypto.subtle.generateKey({ name: "AES-CBC", length: 128 }, extractable, [
    "encrypt",
    "decrypt",
  ]);
  return keyOf(key);
}

async function generateAesGcm(extractable = true): Promise<CryptoKey> {
  const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 128 }, extractable, [
    "encrypt",
    "decrypt",
  ]);
  return keyOf(key);
}

async function generateHmac(extractable = true): Promise<CryptoKey> {
  const key = await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, extractable, [
    "sign",
    "verify",
  ]);
  return keyOf(key);
}

async function generateEcdsaPair(): Promise<CryptoKeyPair> {
  const pair = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, [
    "sign",
    "verify",
  ]);
  return pairOf(pair);
}

async function generateEcdhPair(): Promise<CryptoKeyPair> {
  const pair = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, [
    "deriveBits",
  ]);
  return pairOf(pair);
}

async function generateRsaOaepPair(): Promise<CryptoKeyPair> {
  const pair = await crypto.subtle.generateKey(
    {
      name: "RSA-OAEP",
      modulusLength: 2048,
      publicExponent: new Uint8Array([1, 0, 1]),
      hash: "SHA-256",
    },
    true,
    ["encrypt", "decrypt"],
  );
  return pairOf(pair);
}

async function expectClonedSymmetricKey(key: CryptoKey): Promise<void> {
  const cloned = structuredClone({ key }).key;
  expect(cloned).not.toBe(key);
  expect(cloned instanceof CryptoKey).toBe(true);
  expect(cloned.type).toBe(key.type);
  expect(cloned.extractable).toBe(key.extractable);
  expect(cloned.usages).toEqual(key.usages);
  expect(cloned.algorithm.name).toBe(key.algorithm.name);
  const before = await crypto.subtle.exportKey("raw", key);
  const after = await crypto.subtle.exportKey("raw", cloned);
  if (!(before instanceof ArrayBuffer) || !(after instanceof ArrayBuffer)) {
    throw new Error("expected raw exports");
  }
  expect(new Uint8Array(after)).toEqual(new Uint8Array(before));
}

async function expectClonedAsymmetricKey(key: CryptoKey): Promise<void> {
  const cloned = structuredClone({ key }).key;
  expect(cloned).not.toBe(key);
  expect(cloned instanceof CryptoKey).toBe(true);
  expect(cloned.type).toBe(key.type);
  expect(cloned.extractable).toBe(key.extractable);
  expect(cloned.usages).toEqual(key.usages);
  expect(cloned.algorithm.name).toBe(key.algorithm.name);
  expect(await crypto.subtle.exportKey("jwk", cloned)).toEqual(
    await crypto.subtle.exportKey("jwk", key),
  );
}

beforeAll(() => {
  installWebCryptoCompat(globalThis);
});

describe("CryptoKey structured cloning", () => {
  it("clones AES-CBC, AES-GCM and HMAC keys", async () => {
    await expectClonedSymmetricKey(await generateAesCbc());
    await expectClonedSymmetricKey(await generateAesGcm());
    await expectClonedSymmetricKey(await generateHmac());
  });

  it("clones ECDSA, ECDH and RSA keys", async () => {
    const ecdsa = await generateEcdsaPair();
    await expectClonedAsymmetricKey(ecdsa.publicKey);
    await expectClonedAsymmetricKey(ecdsa.privateKey);
    const ecdh = await generateEcdhPair();
    await expectClonedAsymmetricKey(ecdh.publicKey);
    const rsa = await generateRsaOaepPair();
    await expectClonedAsymmetricKey(rsa.publicKey);
  });

  it("clones non-extractable AES-GCM keys and keeps them usable", async () => {
    const key = await generateAesGcm(false);
    const cloned = structuredClone({ key }).key;
    expect(cloned.extractable).toBe(false);
    const iv = new Uint8Array(12);
    const data = new TextEncoder().encode("hello");
    const cipher = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, cloned, data);
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, cloned, cipher);
    expect(new TextDecoder().decode(plain)).toBe("hello");
  });

  it("clones non-extractable HMAC keys for sign and verify", async () => {
    const key = await generateHmac(false);
    const cloned = structuredClone({ key }).key;
    const data = new TextEncoder().encode("payload");
    const signature = await crypto.subtle.sign({ name: "HMAC" }, cloned, data);
    expect(await crypto.subtle.verify({ name: "HMAC" }, cloned, signature, data)).toBe(true);
  });

  it("preserves shared references and cycles", async () => {
    const key = await generateAesCbc();
    const cyclic: { key: CryptoKey; self?: unknown; list: unknown[] } = { key, list: [key] };
    cyclic.self = cyclic;
    const out = structuredClone({
      map: new Map([["k", key]]),
      set: new Set([key]),
      cyclic,
    });
    const mapped = out.map.get("k");
    const setValue = Array.from(out.set)[0];
    expect(mapped).not.toBe(key);
    expect(mapped).toBe(out.cyclic.key);
    expect(setValue).toBe(out.cyclic.key);
    expect(out.cyclic.list[0]).toBe(out.cyclic.key);
    expect(out.cyclic.self).toBe(out.cyclic);
  });

  it("clones a CryptoKeyPair", async () => {
    const pair = await generateEcdsaPair();
    const out = structuredClone({ pair }).pair;
    expect(out.publicKey).not.toBe(pair.publicKey);
    expect(out.privateKey).not.toBe(pair.privateKey);
    expect(out.publicKey instanceof CryptoKey).toBe(true);
    expect(out.privateKey.usages).toEqual(pair.privateKey.usages);
  });

  it("unwraps cloned ECDH public keys in deriveBits", async () => {
    const alice = await generateEcdhPair();
    const bob = await generateEcdhPair();
    const clonedBobPublic = structuredClone({ key: bob.publicKey }).key;
    const clonedAlicePrivate = structuredClone({ key: alice.privateKey }).key;

    const nativeParams: { name: string; public: CryptoKey } = {
      name: "ECDH",
      public: bob.publicKey,
    };
    const clonedParams: { name: string; public: CryptoKey } = {
      name: "ECDH",
      public: clonedBobPublic,
    };
    const expected = await crypto.subtle.deriveBits(nativeParams, alice.privateKey, 256);
    const actual = await crypto.subtle.deriveBits(clonedParams, clonedAlicePrivate, 256);
    expect(new Uint8Array(actual)).toEqual(new Uint8Array(expected));
  });

  it("maps cloned handles back to their native keys", async () => {
    const key = await generateAesCbc();
    const clone = createClonedCryptoKey(key, CryptoKey.prototype);
    expect(clone).not.toBe(key);
    expect(clone instanceof CryptoKey).toBe(true);
    expect(Object.prototype.toString.call(clone)).toBe("[object CryptoKey]");
    expect(unwrapCryptoKey(clone)).toBe(key);
    expect(unwrapCryptoKey(5)).toBe(5);
    expect(clone.type).toBe(key.type);
  });

  it("round-trips the sentinel encode and decode passes", async () => {
    const key = await generateAesCbc();
    const ctx: CryptoKeyCloneContext = { keys: new Map(), clones: new Map() };
    try {
      const encoded = encodeCryptoKeys({ key }, ctx) as { key: unknown };
      expect(ctx.keys.size).toBe(1);
      const cloned = decodeCryptoKeys(nativeStructuredClone(encoded), ctx, CryptoKey.prototype) as {
        key: CryptoKey;
      };
      expect(cloned.key instanceof CryptoKey).toBe(true);
      expect(unwrapCryptoKey(cloned.key)).toBe(key);
    } finally {
      ctx.keys.clear();
      ctx.clones.clear();
    }
  });

  it("wraps an arbitrary structuredClone implementation", async () => {
    const key = await generateAesCbc();
    const wrapped = wrapStructuredCloneForCryptoKey(nativeStructuredClone, CryptoKey);
    const out = wrapped({ key }) as { key: CryptoKey };
    expect(out.key).not.toBe(key);
    expect(unwrapCryptoKey(out.key)).toBe(key);
  });

  it("detects keys in nested graphs", async () => {
    const key = await generateAesCbc();
    expect(containsCryptoKey(key)).toBe(true);
    expect(containsCryptoKey({ a: [new Map([[key, 1]])] })).toBe(true);
    expect(containsCryptoKey({ a: 1, b: new Date() })).toBe(false);
    expect(containsCryptoKey(5)).toBe(false);
  });
});

describe("CryptoKey negative controls", () => {
  it("passes keyless graphs through unchanged", () => {
    const date = new Date(0);
    const pattern = /x/g;
    const bytes = new Uint8Array([1, 2, 3]);
    const out = structuredClone({
      plain: { a: 1 },
      list: [1, 2],
      date,
      pattern,
      bytes,
      map: new Map([[1, 2]]),
      set: new Set([3]),
    });
    expect(out.plain).toEqual({ a: 1 });
    expect(out.list).toEqual([1, 2]);
    expect(out.date.getTime()).toBe(0);
    expect(out.date).not.toBe(date);
    expect(out.pattern.source).toBe("x");
    expect(out.pattern).not.toBe(pattern);
    expect(Array.from(out.bytes)).toEqual([1, 2, 3]);
    expect(out.bytes).not.toBe(bytes);
    expect(out.map.get(1)).toBe(2);
    expect(out.set.has(3)).toBe(true);
  });

  it("keeps transfer options on the fast path", () => {
    const buffer = new ArrayBuffer(8);
    const out = structuredClone({ buffer }, { transfer: [buffer] });
    expect(out.buffer.byteLength).toBe(8);
    expect(buffer.byteLength).toBe(0);
  });

  it("preserves the CryptoKey brand check", () => {
    const descriptor = Object.getOwnPropertyDescriptor(CryptoKey.prototype, "type");
    if (descriptor === undefined) {
      // workerd keeps the members as own data properties on each key, so the
      // install adds no prototype accessor that could weaken the brand check.
      expect("type" in CryptoKey.prototype).toBe(false);
      return;
    }
    const getter = descriptor.get;
    if (typeof getter !== "function") throw new Error("type getter missing");
    expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
  });

  it("does not forge CryptoKey handles from plain objects carrying the legacy sentinel name", async () => {
    const key = await generateAesCbc();
    const out = structuredClone({
      realKey: key,
      spoofed: { __ksCryptoKeyCloneId__: 0 },
    }) as { realKey: CryptoKey; spoofed: Record<string, unknown> };
    expect(out.realKey).not.toBe(key);
    expect(unwrapCryptoKey(out.realKey)).toBe(key);
    expect(out.spoofed).toEqual({ __ksCryptoKeyCloneId__: 0 });
    expect(Object.getPrototypeOf(out.spoofed)).toBe(Object.prototype);
    expect(out.spoofed).not.toBe(out.realKey);
  });

  it("installs idempotently", () => {
    const exportKey = crypto.subtle.exportKey;
    const getter = Object.getOwnPropertyDescriptor(CryptoKey.prototype, "type")?.get;
    installWebCryptoCompat(globalThis);
    expect(crypto.subtle.exportKey).toBe(exportKey);
    expect(Object.getOwnPropertyDescriptor(CryptoKey.prototype, "type")?.get).toBe(getter);
  });
});
