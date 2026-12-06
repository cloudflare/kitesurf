// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A classic worker that imports a script by a relative URL. That script imports
// another one, whose relative URL also resolves against this worker's URL.
importScripts("worker-import-lib.js");
self.postMessage({ lib: libAdd(libValue), nested: typeof nestedValue, order: importOrder });
