// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The texts of the linked sheets that the page may read. The cascade needs none of them after the
// parse, but `cssRules` and DevTools can ask for any at any time, and `cssRules` cannot wait.

import { ZlibTextDecoder, ZlibTextEncoder } from "./wasm-glue.js";

// Most pages have fewer sheets, and those pay for no compression. The sheets past this number are
// kept compressed, the oldest first.
const RECENT_MAX = 32;
const READ_CHUNK_BYTES = 256 * 1024;

interface PackedText {
  bytes: Uint8Array;
  // The size of the text, or null if the bytes are the text itself. A short text can grow when it
  // is compressed.
  size: number | null;
}

// UTF-8 as it came from the network. A decoded string would cost a pass over every sheet, and
// twice the space for one with a single character outside Latin-1.
const recent = new Map<string, Uint8Array>();
const older = new Map<string, PackedText>();

// The text replaces the one of an earlier load: the same URL can bring other rules after the link
// was disabled or left the page.
export function keepSheetText(url: string, utf8: Uint8Array): void {
  older.delete(url);
  recent.delete(url);
  recent.set(url, utf8);
  if (recent.size <= RECENT_MAX) return;
  for (const [oldest, bytes] of recent) {
    recent.delete(oldest);
    older.set(oldest, pack(bytes));
    return;
  }
}

// Undefined if the sheet never arrived, which is not the same as an empty sheet: that one takes
// rules from scripts.
export function sheetText(url: string): string | undefined {
  const bytes = recent.get(url);
  if (bytes) return new TextDecoder("utf-8").decode(bytes);
  const packed = older.get(url);
  return packed && unpack(packed);
}

function pack(utf8: Uint8Array): PackedText {
  const encoder = new ZlibTextEncoder();
  try {
    encoder.push(utf8);
    const bytes = encoder.finish();
    if (bytes.length < utf8.length) return { bytes, size: utf8.length };
  } catch {
  } finally {
    encoder.free();
  }
  return { bytes: utf8, size: null };
}

function unpack({ bytes, size }: PackedText): string {
  const text = new TextDecoder("utf-8");
  if (size === null) return text.decode(bytes);
  const decoder = new ZlibTextDecoder(bytes, size);
  try {
    let out = "";
    for (;;) {
      const chunk = decoder.readChunk(READ_CHUNK_BYTES);
      if (chunk.length === 0) return out + text.decode();
      out += text.decode(chunk, { stream: true });
    }
  } finally {
    decoder.free();
  }
}
