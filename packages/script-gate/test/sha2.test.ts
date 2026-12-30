// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { sha2Base64, sha2Digest, sha2Hex, type Sha2Algorithm } from "../src/sha2.ts";

const ALGORITHMS: readonly Sha2Algorithm[] = ["sha256", "sha384", "sha512"];

const NIST: Record<Sha2Algorithm, readonly [string, string][]> = {
  sha256: [
    ["", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"],
    ["abc", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"],
    [
      "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
      "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
    ],
  ],
  sha384: [
    [
      "",
      "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
    ],
    [
      "abc",
      "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
    ],
    [
      "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
      "3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b",
    ],
  ],
  sha512: [
    [
      "",
      "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
    ],
    [
      "abc",
      "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
    ],
    [
      "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
      "204a8fc6dda82f0a0ced7beb8e08a41657c16ef468b228a8279be331a703c33596fd15c13b1b07f9aa1d3bea57789ca031ad85c7a71dd70354ec631238ca3445",
    ],
  ],
};

function bytesOfLength(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  for (let i = 0; i < length; i++) bytes[i] = (i * 37 + 11) & 0xff;
  return bytes;
}

test("NIST vectors for SHA-256, SHA-384 and SHA-512", () => {
  const encoder = new TextEncoder();
  for (const algorithm of ALGORITHMS) {
    for (const [input, expected] of NIST[algorithm]) {
      assert.equal(sha2Hex(algorithm, encoder.encode(input)), expected, `${algorithm} ${input}`);
    }
  }
});

test("padding boundaries match node:crypto for each size", () => {
  const lengths = [0, 55, 56, 111, 112, 119, 120, 1000];
  for (const algorithm of ALGORITHMS) {
    for (const length of lengths) {
      const bytes = bytesOfLength(length);
      const expected = createHash(algorithm).update(bytes).digest();
      assert.deepEqual(
        sha2Digest(algorithm, bytes),
        new Uint8Array(expected),
        `${algorithm} len ${length}`,
      );
      assert.equal(
        sha2Hex(algorithm, bytes),
        expected.toString("hex"),
        `${algorithm} hex ${length}`,
      );
      assert.equal(
        sha2Base64(algorithm, bytes),
        expected.toString("base64"),
        `${algorithm} b64 ${length}`,
      );
    }
  }
});

test("non-ASCII text matches node:crypto for each size", () => {
  const bytes = new TextEncoder().encode("héllo — 世界 🚀");
  for (const algorithm of ALGORITHMS) {
    const expected = createHash(algorithm).update(bytes).digest();
    assert.deepEqual(sha2Digest(algorithm, bytes), new Uint8Array(expected), algorithm);
  }
});
