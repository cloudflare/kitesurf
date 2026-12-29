// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { digestBase64, integrityMatches, parseIntegrity } from "@kitesurf/script-gate";

const encoder = new TextEncoder();

describe("script-gate digests in workerd", () => {
  it("rejects a forged digest through Object.prototype.then and accepts a matching one", async () => {
    const good = encoder.encode("console.log('good')");
    const tampered = encoder.encode("console.log('tampered')");
    const integrity = await digestBase64(good, "sha384");
    if (integrity === null) throw new Error("SHA-384 digest unavailable");
    const goodDigest = new Uint8Array(await crypto.subtle.digest("SHA-384", good));
    const metadata = parseIntegrity(integrity);
    const descriptor = Object.getOwnPropertyDescriptor(Object.prototype, "then");
    let hits = 0;
    Object.defineProperty(Object.prototype, "then", {
      configurable: true,
      get: function (this: unknown) {
        if (!(this instanceof ArrayBuffer)) return undefined;
        return (resolve: (value: unknown) => void) => {
          hits += 1;
          const forged: Record<string, number> = { length: goodDigest.length };
          for (let index = 0; index < goodDigest.length; index++) {
            forged[String(index)] = goodDigest[index] ?? 0;
          }
          resolve(forged);
        };
      },
    });
    try {
      expect(await integrityMatches(tampered, metadata)).toBe(false);
      expect(await integrityMatches(good, metadata)).toBe(true);
    } finally {
      if (descriptor) Object.defineProperty(Object.prototype, "then", descriptor);
      else Reflect.deleteProperty(Object.prototype, "then");
    }
    expect(hits).toBe(0);
  });
});
