// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Crypto bridge encoding helpers shared by the wave-wind worker runtime.

import { base64ToBytes, bytesToBase64 } from "./base64.ts";
import type { CryptoKeySession, JsonRecord } from "./types.ts";

export { base64ToBytes, bytesToBase64 };

const MARKER_EXTRA_KEYS = [
  "name",
  "length",
  "hash",
  "modulusLength",
  "publicExponent",
  "namedCurve",
];

export function cryptoKeyValue(value: unknown): CryptoKey | null {
  if (!value || typeof value !== "object") return null;
  if (typeof CryptoKey !== "undefined" && value instanceof CryptoKey) return value;
  const candidate = value as {
    type?: unknown;
    extractable?: unknown;
    algorithm?: unknown;
    usages?: unknown;
  };
  if (
    typeof candidate.type === "string" &&
    typeof candidate.extractable === "boolean" &&
    candidate.algorithm !== null &&
    typeof candidate.algorithm === "object" &&
    Array.isArray(candidate.usages)
  ) {
    return value as CryptoKey;
  }
  return null;
}

export function encodeCryptoMarker(value: unknown, depth?: number): unknown {
  const level = depth || 0;
  if (level > 16) return null;
  if (value === undefined) return { $undefined: true };
  if (value === null) return null;
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
    return value;
  }
  if (value instanceof ArrayBuffer) {
    return { $bytes: bytesToBase64(new Uint8Array(value)) };
  }
  if (ArrayBuffer.isView(value)) {
    return {
      $bytes: bytesToBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
    };
  }
  if (Array.isArray(value)) {
    const items: unknown[] = value;
    return items.map((item) => encodeCryptoMarker(item, level + 1));
  }
  if (typeof value === "object") {
    const record = value as Record<string, unknown>;
    const out: JsonRecord = {};
    for (const key of Object.keys(record)) {
      out[key] = encodeCryptoMarker(record[key], level + 1);
    }
    for (const key of MARKER_EXTRA_KEYS) {
      if (!Object.prototype.hasOwnProperty.call(out, key) && record[key] !== undefined) {
        out[key] = encodeCryptoMarker(record[key], level + 1);
      }
    }
    return out;
  }
  return String(value);
}

export function decodeCryptoArgs(value: unknown, keys: Map<number, CryptoKey>): unknown {
  if (Array.isArray(value)) {
    const items: unknown[] = value;
    return items.map((item) => decodeCryptoArgs(item, keys));
  }
  if (value && typeof value === "object") {
    const record = value as Record<string, unknown>;
    if (typeof record.$bytes === "string") return base64ToBytes(record.$bytes);
    if (typeof record.$key === "number") {
      const key = keys.get(record.$key);
      if (!key) throw new Error("Unknown CryptoKey handle");
      return key;
    }
    if (record.$undefined === true) return undefined;
    const out: JsonRecord = {};
    for (const key of Object.keys(record)) {
      out[key] = decodeCryptoArgs(record[key], keys);
    }
    return out;
  }
  return value;
}

export function encodeCryptoKeyRecord(key: CryptoKey, session: CryptoKeySession): JsonRecord {
  session.cryptoKeySeq += 1;
  const handle = session.cryptoKeySeq;
  session.cryptoKeys.set(handle, key);
  let algorithm: unknown = { name: "" };
  try {
    if (key.algorithm && typeof key.algorithm === "object") algorithm = key.algorithm;
  } catch {}
  return {
    handle,
    type: typeof key.type === "string" && key.type ? key.type : "secret",
    extractable: key.extractable === true,
    usages: Array.isArray(key.usages) ? key.usages.map(String) : [],
    algorithm: encodeCryptoMarker(algorithm, 0),
  };
}

export function encodeCryptoResultValue(value: unknown, session: CryptoKeySession): unknown {
  if (value === undefined) return { kind: "undefined" };
  if (typeof value === "boolean") return { kind: "bool", value };
  if (typeof value === "string") return { kind: "string", value };
  if (value instanceof ArrayBuffer) {
    return { kind: "bytes", base64: bytesToBase64(new Uint8Array(value)) };
  }
  if (ArrayBuffer.isView(value)) {
    return {
      kind: "bytes",
      base64: bytesToBase64(new Uint8Array(value.buffer, value.byteOffset, value.byteLength)),
    };
  }
  const key = cryptoKeyValue(value);
  if (key) {
    return { kind: "key", key: encodeCryptoKeyRecord(key, session) };
  }
  const record: Record<string, unknown> | null =
    value && typeof value === "object" ? (value as Record<string, unknown>) : null;
  const publicKey = record ? cryptoKeyValue(record.publicKey) : null;
  const privateKey = publicKey && record ? cryptoKeyValue(record.privateKey) : null;
  if (publicKey && privateKey) {
    return {
      kind: "keyPair",
      publicKey: encodeCryptoKeyRecord(publicKey, session),
      privateKey: encodeCryptoKeyRecord(privateKey, session),
    };
  }
  try {
    const json = JSON.stringify(value);
    if (typeof json === "string") {
      const parsed: unknown = JSON.parse(json);
      return { kind: "json", value: parsed };
    }
  } catch {}
  return { kind: "undefined" };
}

export function buttonName(button: unknown): string {
  switch (Number(button) || 0) {
    case 1:
      return "middle";
    case 2:
      return "right";
    case 3:
      return "back";
    case 4:
      return "forward";
    default:
      return "left";
  }
}

export function modifiersFromInit(init: JsonRecord | null | undefined): number {
  if (!init) return 0;
  return (
    (init.altKey ? 1 : 0) |
    (init.ctrlKey ? 2 : 0) |
    (init.metaKey ? 4 : 0) |
    (init.shiftKey ? 8 : 0)
  );
}
