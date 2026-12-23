// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch §4.1 subresource integrity: verify a response's bytes before the page sees them.

import { integrityMatches, parseIntegrity } from "@kitesurf/script-gate/sri";
import {
  NativeUint8Array,
  cancelResponseBody,
  readerCancel,
  readerRead,
  responseBody,
  streamGetReader,
} from "./native-http.ts";

// SRI verification reads a clone into memory; bound it to the inserted-script size class.
// A body over the limit fails the request closed instead of skipping verification.
const MAX_INTEGRITY_BODY_BYTES = 8 * 1024 * 1024;

function concatChunks(chunks: Uint8Array[], total: number): Uint8Array {
  const combinedBytes = new NativeUint8Array(total);
  let outputOffset = 0;
  for (const chunk of chunks) {
    combinedBytes.set(chunk, outputOffset);
    outputOffset += chunk.byteLength;
  }
  return combinedBytes;
}

async function readCappedBody(
  body: ReadableStream<Uint8Array>,
  limit: number,
): Promise<Uint8Array | null> {
  const reader = streamGetReader(body);
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const step = await readerRead(reader);
    if (step.done) return concatChunks(chunks, total);
    const chunk = step.value;
    if (!(chunk instanceof Uint8Array)) continue;
    total += chunk.byteLength;
    if (total > limit) {
      readerCancel(reader, new TypeError("integrity body too large"));
      return null;
    }
    chunks.push(chunk);
  }
}

export async function verifyResponseIntegrity(
  integrity: string,
  response: Response,
  opaque: boolean,
): Promise<void> {
  if (integrity === "") return;
  const metadata = parseIntegrity(integrity);
  if (metadata.length === 0) return;
  // An opaque response exposes no bytes, so non-empty integrity can never be satisfied.
  if (opaque) {
    cancelResponseBody(response);
    throw new TypeError("Failed to fetch");
  }
  const copy = response.clone();
  const body = responseBody(copy);
  const bytes =
    body === null ? new NativeUint8Array(0) : await readCappedBody(body, MAX_INTEGRITY_BODY_BYTES);
  if (bytes === null || !(await integrityMatches(bytes, metadata))) {
    cancelResponseBody(response);
    throw new TypeError("Failed to fetch");
  }
}
