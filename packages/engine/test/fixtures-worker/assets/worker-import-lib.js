// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Imported by worker-imports.js; its top-level declarations become worker globals.
var importOrder = ["lib"];
var libValue = 41;
function libAdd(n) {
  return n + 1;
}
importScripts("worker-import-nested.js");
