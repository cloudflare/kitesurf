// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tracks Blob MIME labels in the page realm; parsing lives in @kitesurf/script-gate/mime.

const blobMimeTypes = new WeakMap<object, string>();

export function getBlobMimeType(blob: object): string | undefined {
  return blobMimeTypes.get(blob);
}

export function setBlobMimeType(blob: object, mimeType: string): void {
  blobMimeTypes.set(blob, mimeType);
}
