// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Attributes Wasm allocations to functions, from the hooks that memprof-rewriter adds to a build.

const DEFAULT_INTERVAL_BYTES = 256 * 1024;
const FRAMES = 48;
const PEAK_STEP = 1.01;
const SIZE_CLASS_LABELS = [
  "<=16",
  "17-32",
  "33-64",
  "65-128",
  "129-256",
  "257-512",
  "513-1024",
  "1K-4K",
  "4K-64K",
  ">64K",
];
const LIFETIME_LABELS = ["ephemeral<=16", "short17-256", "medium257-8192", "long>8192", "immortal"];

function sampleInterval() {
  const parsed = Number(process.env.WIND_MEMPROF_INTERVAL ?? "");
  return Number.isSafeInteger(parsed) && parsed >= 1 ? parsed : DEFAULT_INTERVAL_BYTES;
}

function sizeClass(size) {
  if (size <= 64) return size <= 16 ? 0 : size <= 32 ? 1 : 2;
  if (size <= 512) return size <= 128 ? 3 : size <= 256 ? 4 : 5;
  if (size <= 4096) return size <= 1024 ? 6 : 7;
  return size <= 65536 ? 8 : 9;
}

function lifetimeBucket(age) {
  if (age <= 16) return 0;
  if (age <= 256) return 1;
  return age <= 8192 ? 2 : 3;
}

/** Samples one allocation per WIND_MEMPROF_INTERVAL bytes (default 256 KiB), so a sample
 * stands for that many bytes. Exact counters cover every hook without a stack.
 * @returns {{imports: object, report: () => object}} */
export function allocationSampler() {
  const interval = sampleInterval();
  const exactOnly = process.env.WIND_MEMPROF_EXACT_ONLY === "1";
  const live = new Map();
  const stacks = new Map();
  const classCounts = new Float64Array(10),
    classBytes = new Float64Array(10);
  const lifetimeCounts = new Float64Array(LIFETIME_LABELS.length);
  const lifetimeBytes = new Float64Array(LIFETIME_LABELS.length);
  let untilSample = interval;
  let liveBytes = 0,
    peakBytes = 0,
    peak = [];
  let allocSeq = 0,
    allocCount = 0,
    allocBytes = 0;
  let freeCount = 0,
    freeBytes = 0,
    exactLiveBytes = 0,
    exactPeakBytes = 0;
  let exactLiveCount = 0,
    exactPeakLiveCount = 0,
    exactPeakAtAllocSeq = 0,
    exactPeakAtAllocBytes = 0;
  let reallocCount = 0,
    reallocMovedCount = 0,
    reallocCopiedBytes = 0,
    reallocGrownBytes = 0;
  let reallocShrinkCount = 0,
    reallocShrinkMovedCount = 0,
    reallocShrinkCopiedBytes = 0;
  let zeroedAllocCount = 0,
    zeroedAllocBytes = 0,
    overAlignedCount = 0,
    overAlignedBytes = 0;
  let immediateReuseCount = 0,
    immediateReuseBytes = 0,
    lastFreedSize = -1;

  // Rust's allocator ABI passes the layout size to dealloc and realloc, so exact
  // byte accounting needs no pointer-size map.
  function countAlloc(size, align, zeroed) {
    allocSeq++;
    allocCount++;
    allocBytes += size;
    exactLiveCount++;
    if (exactLiveCount > exactPeakLiveCount) exactPeakLiveCount = exactLiveCount;
    exactLiveBytes += size;
    if (exactLiveBytes > exactPeakBytes) {
      exactPeakBytes = exactLiveBytes;
      exactPeakAtAllocSeq = allocSeq;
      exactPeakAtAllocBytes = allocBytes;
    }
    if (zeroed) {
      zeroedAllocCount++;
      zeroedAllocBytes += size;
    }
    if (align > 8) {
      overAlignedCount++;
      overAlignedBytes += size;
    }
    const bucket = sizeClass(size);
    classCounts[bucket]++;
    classBytes[bucket] += size;
  }
  function countFree(size) {
    freeCount++;
    freeBytes += size;
    exactLiveBytes -= size;
    exactLiveCount--;
  }
  function checkReuse(size) {
    if (size > 0 && size === lastFreedSize) {
      immediateReuseCount++;
      immediateReuseBytes += size;
    }
    lastFreedSize = -1;
  }

  function allocated(size, pointer, copied = 0, shrinkCopied = 0) {
    if (exactOnly) return null;
    untilSample -= size;
    if (untilSample > 0) return null;
    const bytes = interval - untilSample;
    untilSample = interval;
    const { stackTraceLimit } = Error;
    Error.stackTraceLimit = FRAMES;
    const key = new Error().stack;
    Error.stackTraceLimit = stackTraceLimit;
    let site = stacks.get(key);
    if (!site) {
      site = {
        total: 0,
        rawBytes: 0,
        live: 0,
        count: 0,
        reallocMovedBytes: 0,
        shrinkMovedBytes: 0,
        ephemeralCount: 0,
      };
      stacks.set(key, site);
    }
    site.total += bytes;
    site.rawBytes += size;
    site.live += bytes;
    site.count++;
    site.reallocMovedBytes += copied;
    site.shrinkMovedBytes += shrinkCopied;
    live.set(pointer, { site, bytes, bornSeq: allocSeq });
    liveBytes += bytes;
    // Copying every stack at every new maximum would be quadratic in a growing heap.
    if (liveBytes > peakBytes * PEAK_STEP) {
      peakBytes = liveBytes;
      peak = [...stacks].filter(([, { live }]) => live > 0).map(([key, { live }]) => [key, live]);
    }
    return site;
  }
  function freed(pointer) {
    if (exactOnly) return null;
    const sample = live.get(pointer);
    if (!sample) return null;
    live.delete(pointer);
    sample.site.live -= sample.bytes;
    liveBytes -= sample.bytes;
    const bucket = lifetimeBucket(allocSeq - sample.bornSeq);
    lifetimeCounts[bucket]++;
    lifetimeBytes[bucket] += sample.bytes;
    if (bucket === 0) sample.site.ephemeralCount++;
    return sample.site;
  }

  // The rewriter names a hook after the allocator symbol, whose mangling changes with rustc.
  const imports = new Proxy(
    {},
    {
      get(_, hook) {
        if (hook.includes("rust_dealloc")) {
          return (pointer, size) => {
            countFree(size);
            if (size > 0) lastFreedSize = size;
            freed(pointer);
          };
        }
        if (hook.includes("rust_realloc")) {
          return (pointer, oldSize, align, size, moved) => {
            const movedPointer = moved !== pointer;
            const copied = movedPointer ? Math.min(oldSize, size) : 0;
            const shrinking = size < oldSize;
            countFree(oldSize);
            countAlloc(size, align, false);
            lastFreedSize = -1;
            reallocCount++;
            if (movedPointer) reallocMovedCount++;
            reallocCopiedBytes += copied;
            reallocGrownBytes += Math.max(0, size - oldSize);
            if (shrinking) {
              reallocShrinkCount++;
              if (movedPointer) {
                reallocShrinkMovedCount++;
                reallocShrinkCopiedBytes += copied;
              }
            }
            const previous = freed(pointer);
            const shrinkCopied = shrinking && movedPointer ? copied : 0;
            const site = allocated(size, moved, copied, shrinkCopied);
            if (!site && copied > 0 && previous) {
              previous.reallocMovedBytes += copied;
              if (shrinkCopied > 0) previous.shrinkMovedBytes += shrinkCopied;
            }
          };
        }
        const zeroed = hook.includes("alloc_zeroed");
        return (size, align, pointer) => {
          checkReuse(size);
          countAlloc(size, align, zeroed);
          allocated(size, pointer);
        };
      },
    },
  );
  const frames = (stack) =>
    [...stack.matchAll(/^\s+at (?:(.+) \()?wasm:/gm)].map((match) => match[1] ?? "(unnamed)");
  return {
    imports,
    report: () => ({
      peakBytes: exactOnly ? exactPeakBytes : peakBytes,
      total: [...stacks].map(([stack, { total }]) => ({ stack: frames(stack), weight: total })),
      peak: peak.map(([stack, bytes]) => ({ stack: frames(stack), weight: bytes })),
      endLive: [...stacks]
        .filter(([, { live }]) => live > 0)
        .map(([stack, { live }]) => ({ stack: frames(stack), weight: live })),
      reallocs: [...stacks]
        .filter(([, { reallocMovedBytes }]) => reallocMovedBytes > 0)
        .map(([stack, site]) => ({ stack: frames(stack), weight: site.reallocMovedBytes })),
      shrinkMoves: [...stacks]
        .filter(([, { shrinkMovedBytes }]) => shrinkMovedBytes > 0)
        .map(([stack, site]) => ({ stack: frames(stack), weight: site.shrinkMovedBytes })),
      smallSites: [...stacks]
        .filter(([, site]) => site.count > 0 && site.rawBytes / site.count <= 64)
        .sort((a, b) => b[1].count - a[1].count)
        .map(([stack, site]) => ({
          stack: frames(stack),
          count: site.count,
          bytes: site.total,
          avg: site.rawBytes / site.count,
        })),
      lifetimeBuckets: LIFETIME_LABELS.map((label, i) => ({
        label,
        count: i === 4 ? live.size : lifetimeCounts[i],
        bytes: i === 4 ? liveBytes : lifetimeBytes[i],
      })),
      exact: {
        allocCount,
        allocBytes,
        freeCount,
        freeBytes,
        liveBytes: exactLiveBytes,
        peakBytes: exactPeakBytes,
        endLiveBytes: exactLiveBytes,
        liveCount: exactLiveCount,
        peakLiveCount: exactPeakLiveCount,
        endLiveCount: exactLiveCount,
        reallocCount,
        reallocMovedCount,
        reallocCopiedBytes,
        reallocGrownBytes,
        reallocShrinkCount,
        reallocShrinkMovedCount,
        reallocShrinkCopiedBytes,
        zeroedAllocCount,
        zeroedAllocBytes,
        overAlignedCount,
        overAlignedBytes,
        immediateReuseCount,
        immediateReuseBytes,
        peakAtAllocSeq: exactPeakAtAllocSeq,
        peakAtAllocBytes: exactPeakAtAllocBytes,
        sizeClasses: SIZE_CLASS_LABELS.map((label, i) => ({
          label,
          count: classCounts[i],
          bytes: classBytes[i],
        })),
      },
    }),
  };
}
