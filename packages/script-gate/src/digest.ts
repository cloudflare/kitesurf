// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hashes UTF-16 script-source code units for baked-script identity checks.

import {
  awaitable,
  captureSubtleDigest,
  NativeUint8Array,
  NativeUint16Array,
  stringCharAt,
  stringCharCodeAt,
} from "./intrinsics.ts";

const HEX_DIGITS = "0123456789abcdef";
const subtleDigest = captureSubtleDigest();

export async function scriptSourceDigest(source: string): Promise<string> {
  if (subtleDigest === null) {
    throw new TypeError("script-gate: SubtleCrypto.prototype.digest unavailable at load");
  }
  const units = new NativeUint16Array(source.length);
  for (let codeUnitIndex = 0; codeUnitIndex < source.length; codeUnitIndex++) {
    units[codeUnitIndex] = stringCharCodeAt(source, codeUnitIndex);
  }
  const hash = new NativeUint8Array(await awaitable(subtleDigest("SHA-256", units)));
  let hex = "";
  for (let byteIndex = 0; byteIndex < hash.length; byteIndex++) {
    const byte = hash[byteIndex] ?? 0;
    hex += stringCharAt(HEX_DIGITS, byte >> 4) + stringCharAt(HEX_DIGITS, byte & 0xf);
  }
  return hex;
}
