// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CryptoKey structured serialization and structuredClone walk coverage.

import { beforeAll, describe, expect, it } from "vitest";
import { installWebCryptoCompat } from "../../page-script/src/webcrypto-compat.js";

function keyOf(value: CryptoKey | CryptoKeyPair): CryptoKey {
  if (value instanceof CryptoKey) return value;
  throw new Error("expected a CryptoKey");
}

function pairOf(value: CryptoKey | CryptoKeyPair): CryptoKeyPair {
  if (value instanceof CryptoKey) throw new Error("expected a CryptoKeyPair");
  return value;
}

async function generateAesGcm(extractable = true): Promise<CryptoKey> {
  return keyOf(
    await crypto.subtle.generateKey({ name: "AES-GCM", length: 128 }, extractable, [
      "encrypt",
      "decrypt",
    ]),
  );
}

async function generateHmac(extractable = true): Promise<CryptoKey> {
  return keyOf(
    await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, extractable, [
      "sign",
      "verify",
    ]),
  );
}

async function generateEcPair(name: "ECDSA" | "ECDH", usages: string[]): Promise<CryptoKeyPair> {
  return pairOf(await crypto.subtle.generateKey({ name, namedCurve: "P-256" }, true, usages));
}

async function generateRsaPair(): Promise<CryptoKeyPair> {
  return pairOf(
    await crypto.subtle.generateKey(
      {
        name: "RSA-OAEP",
        modulusLength: 2048,
        publicExponent: new Uint8Array([1, 0, 1]),
        hash: "SHA-256",
      },
      true,
      ["encrypt", "decrypt"],
    ),
  );
}

async function rawBytes(key: CryptoKey): Promise<Uint8Array> {
  const raw = await crypto.subtle.exportKey("raw", key);
  if (!(raw instanceof ArrayBuffer)) throw new Error("expected raw export");
  return new Uint8Array(raw);
}

async function expectClonedKey(key: CryptoKey): Promise<void> {
  const cloned = structuredClone({ key }).key;
  expect(cloned).not.toBe(key);
  expect(cloned instanceof CryptoKey).toBe(true);
  expect(cloned.type).toBe(key.type);
  expect(cloned.extractable).toBe(key.extractable);
  expect(cloned.usages).toEqual(key.usages);
  expect(cloned.algorithm).toEqual(key.algorithm);
  if (key.type === "secret") {
    expect(await rawBytes(cloned)).toEqual(await rawBytes(key));
  } else {
    expect(await crypto.subtle.exportKey("jwk", cloned)).toEqual(
      await crypto.subtle.exportKey("jwk", key),
    );
  }
}

beforeAll(() => {
  installWebCryptoCompat(globalThis);
});

describe("CryptoKey structured cloning", () => {
  it("keeps extractable, usages and algorithm from symmetric and asymmetric keys", async () => {
    const ecdsa = await generateEcPair("ECDSA", ["sign", "verify"]);
    const ecdh = await generateEcPair("ECDH", ["deriveBits"]);
    const rsa = await generateRsaPair();
    for (const key of [
      await generateAesGcm(),
      await generateHmac(),
      ecdsa.publicKey,
      ecdsa.privateKey,
      ecdh.publicKey,
      ecdh.privateKey,
      rsa.publicKey,
      rsa.privateKey,
    ]) {
      await expectClonedKey(key);
    }
  });

  it("keeps non-extractable keys usable and does not let the page make them extractable", async () => {
    const aes = structuredClone({ key: await generateAesGcm(false) }).key;
    expect(aes.extractable).toBe(false);
    expect(Reflect.set(aes, "extractable", true)).toBe(false);
    expect(() => Object.defineProperty(aes, "extractable", { value: true })).toThrow(TypeError);
    expect(aes.extractable).toBe(false);
    const iv = new Uint8Array(12);
    const data = new TextEncoder().encode("hello");
    const cipher = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aes, data);
    const plain = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, aes, cipher);
    expect(new TextDecoder().decode(plain)).toBe("hello");

    const hmac = structuredClone({ key: await generateHmac(false) }).key;
    const payload = new TextEncoder().encode("payload");
    const signature = await crypto.subtle.sign({ name: "HMAC" }, hmac, payload);
    expect(await crypto.subtle.verify({ name: "HMAC" }, hmac, signature, payload)).toBe(true);
  });

  it("preserves shared references, cycles and CryptoKeyPair", async () => {
    const key = await generateAesGcm();
    const cyclic: { key: CryptoKey; self?: unknown; list: unknown[] } = { key, list: [key] };
    cyclic.self = cyclic;
    const out = structuredClone({ map: new Map([["k", key]]), set: new Set([key]), cyclic });
    expect(out.map.get("k")).not.toBe(key);
    expect(out.map.get("k")).toBe(out.cyclic.key);
    expect(Array.from(out.set)[0]).toBe(out.cyclic.key);
    expect(out.cyclic.list[0]).toBe(out.cyclic.key);
    expect(out.cyclic.self).toBe(out.cyclic);

    const pair = await generateEcPair("ECDSA", ["sign", "verify"]);
    const cloned = structuredClone({ pair }).pair;
    expect(cloned.publicKey).not.toBe(pair.publicKey);
    expect(cloned.privateKey).not.toBe(pair.privateKey);
    expect(cloned.publicKey instanceof CryptoKey).toBe(true);
    expect(cloned.privateKey.usages).toEqual(pair.privateKey.usages);
  });

  it("unwraps cloned ECDH public keys in deriveBits", async () => {
    const alice = await generateEcPair("ECDH", ["deriveBits"]);
    const bob = await generateEcPair("ECDH", ["deriveBits"]);
    const clonedBobPublic = structuredClone({ key: bob.publicKey }).key;
    const clonedAlicePrivate = structuredClone({ key: alice.privateKey }).key;
    const expectedAlgorithm = { name: "ECDH", public: bob.publicKey };
    const expected = await crypto.subtle.deriveBits(expectedAlgorithm, alice.privateKey, 256);
    const actualAlgorithm = { name: "ECDH", public: clonedBobPublic };
    const actual = await crypto.subtle.deriveBits(actualAlgorithm, clonedAlicePrivate, 256);
    expect(new Uint8Array(actual)).toEqual(new Uint8Array(expected));
  });
});

describe("structuredClone walk", () => {
  it("runs a page getter once per clone", () => {
    let reads = 0;
    const value = {
      get field(): number {
        reads++;
        return 1;
      },
    };
    const out = structuredClone(value);
    expect(out.field).toBe(1);
    expect(reads).toBe(1);
  });

  it("reads nested getters depth-first in property order", () => {
    const order: string[] = [];
    const value = {
      get first() {
        order.push("first");
        return {
          get inner() {
            order.push("first.inner");
            return 1;
          },
        };
      },
      get second() {
        order.push("second");
        return {
          get inner() {
            order.push("second.inner");
            return 2;
          },
        };
      },
    };
    const out = structuredClone(value);
    expect(out.first.inner).toBe(1);
    expect(out.second.inner).toBe(2);
    expect(order).toEqual(["first", "first.inner", "second", "second.inner"]);
  });

  it("keeps an own __proto__ property without running Object.prototype setters", () => {
    const original = Object.getOwnPropertyDescriptor(Object.prototype, "__proto__");
    let setterRan = false;
    Object.defineProperty(Object.prototype, "__proto__", {
      configurable: true,
      get: original?.get,
      set() {
        setterRan = true;
      },
    });
    try {
      const value = JSON.parse('{"__proto__":{"x":1}}') as Record<string, unknown>;
      const clone = structuredClone(value);
      expect(Object.getOwnPropertyDescriptor(clone, "__proto__")?.value).toEqual({ x: 1 });
      expect(Object.getPrototypeOf(clone)).toBe(Object.prototype);
      expect(setterRan).toBe(false);
    } finally {
      if (original) Object.defineProperty(Object.prototype, "__proto__", original);
    }
  });

  it("clones deep objects without recursion", () => {
    let deep: Record<string, unknown> = { leaf: 1 };
    for (let index = 0; index < 500; index++) deep = { child: deep };
    let cloned = structuredClone(deep) as Record<string, unknown>;
    for (let index = 0; index < 500; index++) {
      cloned = cloned.child as Record<string, unknown>;
    }
    expect(cloned.leaf).toBe(1);
  });

  it("clones a large plain payload in one extra traversal", () => {
    const large = Array.from({ length: 100_000 }, (_, index) => ({ index }));
    const copied = structuredClone(large);
    expect(copied).toHaveLength(100_000);
    expect(copied[0]?.index).toBe(0);
    expect(copied[99_999]?.index).toBe(99_999);
  });

  it("keeps Error, Date, RegExp and typed arrays working", () => {
    const date = new Date(0);
    const pattern = /x/g;
    const bytes = new Uint8Array([1, 2, 3]);
    const error = new Error("boom");
    const out = structuredClone({
      date,
      pattern,
      bytes,
      error,
      map: new Map([[1, 2]]),
      set: new Set([3]),
    });
    expect(out.date.getTime()).toBe(0);
    expect(out.date).not.toBe(date);
    expect(out.pattern.source).toBe("x");
    expect(out.bytes).not.toBe(bytes);
    expect(Array.from(out.bytes)).toEqual([1, 2, 3]);
    expect(out.error.message).toBe("boom");
    expect(out.map.get(1)).toBe(2);
    expect(out.set.has(3)).toBe(true);
  });

  it("does not forge CryptoKey handles from plain marker data", async () => {
    const key = await generateAesGcm();
    const out = structuredClone({
      realKey: key,
      spoofed: { __ksCryptoKeyCloneId__: 0 },
    });
    expect(out.realKey).not.toBe(key);
    expect(out.realKey instanceof CryptoKey).toBe(true);
    expect(out.spoofed).toEqual({ __ksCryptoKeyCloneId__: 0 });
    expect(Object.getPrototypeOf(out.spoofed)).toBe(Object.prototype);
  });

  it("passes transfer options through and installs idempotently", () => {
    const buffer = new ArrayBuffer(8);
    const transferred = structuredClone({ buffer }, { transfer: [buffer] });
    expect(transferred.buffer.byteLength).toBe(8);
    expect(buffer.byteLength).toBe(0);
    const exportKey = crypto.subtle.exportKey;
    installWebCryptoCompat(globalThis);
    expect(crypto.subtle.exportKey).toBe(exportKey);
  });
});
