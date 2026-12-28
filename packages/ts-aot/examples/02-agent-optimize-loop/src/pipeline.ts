// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Realistic TypeScript pipeline with deliberate Tier 2/3 downgrades so `aot-report.json`
// emits actionable diagnostics for the Phase 4 agent optimization loop:
//   1. `delete item.tmp` -> OPEN_OBJECT_SHAPE
//   2. `(raw as number)` -> UNSAFE_CAST
//   3. `return arr[idx]` -> UNCHECKED_ARRAY_INDEX

export interface Item {
  score: number;
  tmp?: number;
}

export function cleanItem(item: Item): number {
  delete item.tmp;
  return item.score;
}

export function coerceScore(raw: unknown): number {
  return (raw as number) + 1;
}

export function pickAt(arr: Int32Array, idx: number): number | undefined {
  return arr[idx];
}

export function runPipeline(): string {
  const buf = new Int32Array([10, 20, 30, 40]);
  const a: number = cleanItem({ score: 41, tmp: 99 });
  const b: number = coerceScore(a);
  const c: number = pickAt(buf, 2) ?? 0;
  return `${a}:${b}:${c}`;
}

runPipeline();
