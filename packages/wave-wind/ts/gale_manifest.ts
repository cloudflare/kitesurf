// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// @ks-declaration-twin for the runtime-resolved sibling `./gale_manifest.js`.

export interface GaleManifestEntry {
  digest: string;
  inputs: number;
  uniforms: number;
  mod: WebAssembly.Module;
}

declare const galeManifest: readonly GaleManifestEntry[];
export default galeManifest;
