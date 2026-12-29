// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A page Proxy runs its traps on each read; the V8 bridge caches plain data, so the page's
// Proxy constructor records every Proxy it makes. V8 cannot test for one.

import { markNative } from "./native-functions.ts";
import { __ks_wrap_proxy_constructor } from "./wasm-glue.js";

let installed = false;

export function installPageProxies(): void {
  if (installed) return;
  installed = true;
  const wrapped = __ks_wrap_proxy_constructor(Proxy);
  Object.defineProperty(globalThis, "Proxy", { value: wrapped });
  markNative(wrapped, "Proxy");
  markNative(wrapped.revocable, "revocable");
}
