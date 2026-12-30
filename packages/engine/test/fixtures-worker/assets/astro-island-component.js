// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Only a module that V8 runs comes from the engine's bundle.
export const native = new Error().stack.includes('file:///bundle/');
