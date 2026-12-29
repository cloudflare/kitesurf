// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Native V8/workerd base64 helpers shared across wave-wind modules.

declare global {
  interface Uint8ArrayConstructor {
    fromBase64(value: string): Uint8Array<ArrayBuffer>;
  }

  interface Uint8Array<TArrayBuffer extends ArrayBufferLike = ArrayBufferLike> {
    toBase64(): string;
  }
}

export function bytesToBase64(bytes: Uint8Array): string {
  return bytes.toBase64();
}

export function base64ToBytes(str: string): Uint8Array<ArrayBuffer> {
  return str ? Uint8Array.fromBase64(str) : new Uint8Array(0);
}
