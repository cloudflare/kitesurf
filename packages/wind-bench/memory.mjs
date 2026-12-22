// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Attributes Wasm allocations to functions, from the hooks that memprof-rewriter adds to a build.

const INTERVAL_BYTES = 256 * 1024;
const FRAMES = 48;

/** Samples one allocation per INTERVAL_BYTES, so that a sample stands for that many bytes.
 * @returns {{imports: object, report: () => object}} */
export function allocationSampler() {
  const live = new Map();
  const stacks = new Map();
  let untilSample = INTERVAL_BYTES;
  let liveBytes = 0;
  let peakBytes = 0;
  let peak = [];

  function allocated(size, pointer) {
    untilSample -= size;
    if (untilSample > 0) return;
    const bytes = INTERVAL_BYTES - untilSample;
    untilSample = INTERVAL_BYTES;
    const { stackTraceLimit } = Error;
    Error.stackTraceLimit = FRAMES;
    const key = new Error().stack;
    Error.stackTraceLimit = stackTraceLimit;
    let site = stacks.get(key);
    if (!site) stacks.set(key, (site = { total: 0, live: 0 }));
    site.total += bytes;
    site.live += bytes;
    live.set(pointer, { site, bytes });
    liveBytes += bytes;
    // Copying every stack at every new maximum would be quadratic in a growing heap.
    if (liveBytes > peakBytes * 1.05) {
      peakBytes = liveBytes;
      peak = [...stacks].filter(([, { live }]) => live > 0).map(([key, { live }]) => [key, live]);
    }
  }
  function freed(pointer) {
    const sample = live.get(pointer);
    if (!sample) return;
    live.delete(pointer);
    sample.site.live -= sample.bytes;
    liveBytes -= sample.bytes;
  }

  // The rewriter names a hook after the allocator symbol, whose mangling changes with rustc.
  const imports = new Proxy(
    {},
    {
      get(_, hook) {
        if (hook.includes("rust_dealloc")) return (pointer) => freed(pointer);
        if (hook.includes("rust_realloc")) {
          return (pointer, _size, _align, size, moved) => {
            freed(pointer);
            allocated(size, moved);
          };
        }
        return (size, _align, pointer) => allocated(size, pointer);
      },
    },
  );
  const frames = (stack) =>
    [...stack.matchAll(/^\s+at (?:(.+) \()?wasm:/gm)].map((match) => match[1] ?? "(unnamed)");
  return {
    imports,
    report: () => ({
      peakBytes,
      total: [...stacks].map(([stack, { total }]) => ({ stack: frames(stack), weight: total })),
      peak: peak.map(([stack, bytes]) => ({ stack: frames(stack), weight: bytes })),
    }),
  };
}
