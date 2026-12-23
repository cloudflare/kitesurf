// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes and evaluates javascript: URLs per HTML's evaluate a javascript: URL algorithm.

import { ks_eval_page } from "./wasm-glue.js";

const NativeTextEncoder = TextEncoder;
const NativeTextDecoder = TextDecoder;
const nativeIndirectEval: (source: string) => unknown = globalThis.eval;

const JAVASCRIPT_SCHEME = "javascript:";

function hexDigitValue(byte: number): number {
  if (byte >= 0x30 && byte <= 0x39) return byte - 0x30;
  if (byte >= 0x41 && byte <= 0x46) return byte - 0x41 + 10;
  if (byte >= 0x61 && byte <= 0x66) return byte - 0x61 + 10;
  return -1;
}

// Percent-decodes UTF-8 bytes without throwing on stray `%` sequences, then decodes without BOM.
function percentDecodeUtf8(input: string): string {
  const bytes = new NativeTextEncoder().encode(input);
  const out = new Uint8Array(bytes.length);
  let len = 0;
  for (let i = 0; i < bytes.length; i++) {
    const byte = bytes[i];
    if (byte === 0x25 && i + 2 < bytes.length) {
      const hi = hexDigitValue(bytes[i + 1]);
      const lo = hexDigitValue(bytes[i + 2]);
      if (hi >= 0 && lo >= 0) {
        out[len++] = (hi << 4) | lo;
        i += 2;
        continue;
      }
    }
    out[len++] = byte;
  }
  return new NativeTextDecoder("utf-8", { fatal: false, ignoreBOM: true }).decode(
    out.subarray(0, len),
  );
}

// Extracts the script body of an already-parsed javascript: URL: drop any fragment, strip the
// leading "javascript:", and UTF-8 decode the percent-decoded remainder.
export function decodeJavascriptUrl(url: string): string | null {
  if (url.slice(0, JAVASCRIPT_SCHEME.length).toLowerCase() !== JAVASCRIPT_SCHEME) {
    return null;
  }
  const hashIndex = url.indexOf("#");
  const withoutFragment = hashIndex >= 0 ? url.slice(0, hashIndex) : url;
  return percentDecodeUtf8(withoutFragment.slice(JAVASCRIPT_SCHEME.length));
}

export function evalJavascriptUrlSource(source: string): unknown {
  try {
    return nativeIndirectEval(source);
  } catch (err) {
    if (
      err instanceof Error &&
      err.name === "EvalError" &&
      err.message.includes("Code generation from strings disallowed")
    ) {
      return ks_eval_page(source);
    }
    throw err;
  }
}
