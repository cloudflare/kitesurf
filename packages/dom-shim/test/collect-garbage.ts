// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect } from "vitest";

let collections = 0;
const collected = new FinalizationRegistry(() => {
  collections++;
});

// Allocates until a collection has done what `done` waits for, which must not read a WeakRef: the
// read keeps its target for the job that allocates. The timers let finalizers run.
export async function collectUntil(done: () => boolean): Promise<void> {
  const kept: object[][] = [];
  for (let round = 0; round < 200 && !done(); round++) {
    const batch: object[] = [];
    for (let i = 0; i < 300_000; i++) batch.push({ i, nested: [i] });
    kept.push(batch);
    if (kept.length > 3) kept.shift();
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

export async function collectGarbage(): Promise<void> {
  const before = collections;
  collected.register({}, undefined);
  await collectUntil(() => collections > before);
  expect(collections).toBeGreaterThan(before);
  await new Promise((resolve) => setTimeout(resolve, 20));
}
