// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page shares its global with our bundles and can replace a built-in there. These bindings
// of the module keep the original for our own code.
export const CAPTURED_BUILTINS = ["Array", "ArrayBuffer", "Object", "Proxy"]
  .map((name) => `const ${name} = globalThis.${name};\n`)
  .join("");
