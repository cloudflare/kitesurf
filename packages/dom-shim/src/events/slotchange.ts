// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Collects the wasm slot-change signal queue and dispatches trusted `slotchange` events.

import { dom, nodeFor } from "../state.js";
import { scheduleMoDelivery } from "../mutations/observer.js";
import { KsEvent } from "./event.js";
import { dispatchTrustedOnKey } from "./dispatch.js";

// Delivery rides the MutationObserver microtask, so slotchange always follows
// the records for the mutation that changed the assignment.
export function scheduleSlotchangeDelivery(): void {
  scheduleMoDelivery();
}

const pendingManualSignalSlots = new Set<number>();

/**
 * Queues the coalesced delivery; nothing flushes per mutation, so N mutations
 * recompute assignments once.
 */
export function maybeScheduleSlotchange(_nodeId?: number): void {
  scheduleSlotchangeDelivery();
}

/** Queues a manual-assignment slot for the next slotchange microtask delivery. */
export function queueManualSignalSlot(slotId: number): void {
  pendingManualSignalSlots.add(slotId);
  scheduleSlotchangeDelivery();
}

// Flushes pending slot assignments and takes the slots whose assignees changed.
// MutationObserver delivery takes this after its callbacks, so an assignment made
// inside one signals in a later delivery.
export function takeSignalSlots(): number[] {
  const out: number[] = [];
  const seen = new Set<number>();
  try {
    for (const id of dom.drainSignalSlots()) {
      if (!seen.has(id)) {
        seen.add(id);
        out.push(id);
      }
    }
  } catch {}
  for (const id of pendingManualSignalSlots) {
    if (!seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  pendingManualSignalSlots.clear();
  return out;
}

/**
 * Dispatches a trusted `slotchange` at each slot in `slotIds`, skipping slots whose
 * wrapper is gone. A listener that assigns slots again queues its own delivery.
 */
export function dispatchSignalSlots(slotIds: number[]): void {
  for (const slotId of slotIds) {
    const slot = nodeFor(slotId);
    if (!slot || typeof slot.dispatchEvent !== "function") continue;
    try {
      dispatchTrustedOnKey(
        slotId,
        new KsEvent("slotchange", {
          bubbles: true,
          cancelable: false,
        }),
      );
    } catch {}
  }
}
