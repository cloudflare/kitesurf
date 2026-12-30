// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Ambient declarations live in .ts because skipLibCheck skips declaration files.

declare module "cloudflare:workers" {
  export function abortIsolate(reason?: unknown): void;
}

declare module "*.wasm" {
  const wasmModule: WebAssembly.Module;
  export default wasmModule;
}
