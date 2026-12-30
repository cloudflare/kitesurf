// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// FIPS 180-4 SHA-256 for the synchronous wasm byte-match path, which cannot
// await crypto.subtle. Input size is bounded by the wasm bake byte budget.

import { sha2Hex } from "@kitesurf/script-gate/sha2";

export function sha256HexSync(bytes: Uint8Array): string {
  return sha2Hex("sha256", bytes);
}
