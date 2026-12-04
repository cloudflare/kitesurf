// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Debug-only memory readings at fixed points of a navigation, on with KITESURF_MEMORY_PROBE=1.
// Each reading lands in the navigate phases as `mem.<point>.wasmBytes` and `.liveBytes`, and
// pauses a turn so an inspector client attached to this isolate can read the JS heap there.

import { ks_swap_alloc_stats } from "./wasm-glue.js";
import { nativeSleep } from "./native-scheduling.ts";
import { getCoreWasmMemoryBytes, startupMemoryProbe } from "./startup-probe.ts";

// Long enough for an inspector's Runtime.getHeapUsage to reach this idle isolate.
const MEMORY_PROBE_PAUSE_MS = 50;

export const memoryProbeEnabled: boolean = startupMemoryProbe === true;

function allocatorLiveBytes(): number {
  try {
    const stats: unknown = JSON.parse(ks_swap_alloc_stats());
    if (typeof stats === "object" && stats !== null && "liveBytes" in stats) {
      return Number(stats.liveBytes) || 0;
    }
  } catch {}
  return 0;
}

/** Records the wasm memory at `point` into `phases`. Await it only when memoryProbeEnabled. */
export async function probeNavigateMemory(
  phases: Record<string, number>,
  point: string,
): Promise<void> {
  const wasmBytes = getCoreWasmMemoryBytes();
  const liveBytes = allocatorLiveBytes();
  phases[`mem.${point}.wasmBytes`] = wasmBytes;
  phases[`mem.${point}.liveBytes`] = liveBytes;
  console.log(`[kitesurf-memory] ${point} wasmBytes=${wasmBytes} liveBytes=${liveBytes}`);
  await nativeSleep(MEMORY_PROBE_PAUSE_MS);
}
