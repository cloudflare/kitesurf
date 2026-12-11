// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Compact storage for rarely-read engine strings; wasm.ts registers the zlib codec so callers
// stay wasm-free and never trigger lazy wasm initialization.

export interface CompressedText {
  readonly bytes: Uint8Array;
  // Tight upper bound on UTF-8 byte length (3 bytes per UTF-16 unit) for bounded decompression.
  readonly maxUtf8Bytes: number;
}

export type RetainedText = string | CompressedText;

export interface TextCodec {
  compress(text: string): Uint8Array | null;
  decompress(bytes: Uint8Array, maxUtf8Bytes: number): string;
}

let activeCodec: TextCodec | null = null;

export function setTextCodec(codec: TextCodec | null): void {
  activeCodec = codec;
}

export function isCompressedText(value: RetainedText): value is CompressedText {
  return typeof value !== "string";
}

// Compresses `text` only when a codec is ready, the text is well-formed UTF-16 (lossless UTF-8
// round-trip), and the compressed payload is smaller than the raw character count.
export function compressText(text: string, minChars: number): CompressedText | null {
  const codec = activeCodec;
  if (codec === null || text.length < minChars) return null;
  if (!text.isWellFormed()) return null;
  let bytes: Uint8Array | null;
  try {
    bytes = codec.compress(text);
  } catch {
    return null;
  }
  if (bytes === null || bytes.byteLength >= text.length) return null;
  return { bytes, maxUtf8Bytes: text.length * 3 };
}

export function decompressText(compressed: CompressedText): string {
  const codec = activeCodec;
  if (codec === null) {
    throw new Error("decompressText called without an active text codec");
  }
  return codec.decompress(compressed.bytes, compressed.maxUtf8Bytes);
}

export function retainText(text: string, minChars: number): RetainedText {
  return compressText(text, minChars) ?? text;
}

export function readRetainedText(stored: RetainedText): string {
  return typeof stored === "string" ? stored : decompressText(stored);
}

export function retainedTextBytes(stored: RetainedText): number {
  return typeof stored === "string" ? stored.length * 2 : stored.bytes.byteLength;
}
