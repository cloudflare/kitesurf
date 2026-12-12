// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";

// Stands in for the wasm handle: flushSlotAssignments recomputes dirty slots into the signal
// queue, and drainSignalSlots flushes and takes them, the way DomHandle does.
const shimDom = vi.hoisted(() => {
  const dirty = new Set<number>();
  const signaled: number[] = [];
  const counts = { flushes: 0, drains: 0 };
  return {
    dirty,
    counts,
    flushSlotAssignments(): void {
      counts.flushes++;
      for (const id of dirty) signaled.push(id);
      dirty.clear();
    },
    drainSignalSlots(): number[] {
      counts.drains++;
      this.flushSlotAssignments();
      return signaled.splice(0);
    },
    reset(): void {
      dirty.clear();
      signaled.length = 0;
      counts.flushes = 0;
      counts.drains = 0;
    },
  };
});

const dispatched = vi.hoisted(() => [] as Array<{ slotId: number; type: string }>);

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: shimDom,
  nodeFor: (nodeId: number) => (nodeId === 7 ? { _id: 7, dispatchEvent: () => true } : null),
}));

// Dispatch itself is covered elsewhere; this records what slotchange.ts hands it.
vi.mock("../src/events/dispatch.js", async (original) => ({
  ...(await original<typeof import("../src/events/dispatch.js")>()),
  dispatchTrustedOnKey: (slotId: number, event: { type: string }) => {
    dispatched.push({ slotId, type: event.type });
    return true;
  },
}));

import { maybeScheduleSlotchange } from "../src/events/slotchange.js";

// Delivery is a microtask; a timer callback runs only after the microtask queue drains.
function afterDelivery(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

afterEach(() => {
  shimDom.reset();
  dispatched.length = 0;
});

it("dispatches a slotchange at each signaled slot after the batch is delivered", async () => {
  shimDom.dirty.add(7);
  maybeScheduleSlotchange(7);
  // The assignment is not recomputed and no event fires inside the mutation.
  expect(shimDom.counts.flushes).toBe(0);
  expect(dispatched).toEqual([]);
  await afterDelivery();
  expect(dispatched).toEqual([{ slotId: 7, type: "slotchange" }]);
  expect(shimDom.counts.drains).toBe(1);
});

it("flushes slot assignments once per microtask, not once per mutation", async () => {
  for (let i = 0; i < 100; i++) maybeScheduleSlotchange(i);
  expect(shimDom.counts.flushes).toBe(0);
  expect(shimDom.counts.drains).toBe(0);
  await afterDelivery();
  expect(shimDom.counts.flushes).toBe(1);
  expect(shimDom.counts.drains).toBe(1);
});
