// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drains the wasm slot-change signal queue and dispatches trusted `slotchange` events.

import { dom, nodeFor } from "../state.js";
import { scheduleMoDelivery } from "../mutations/observer.js";
import { KsEvent } from "./event.js";
import { dispatchTrustedOnKey } from "./dispatch.js";

// A slotchange listener can assign slots again; bound the recursive delivery.
const MAX_SLOTCHANGE_DELIVERY_PASSES = 64;

// Delivery rides the MutationObserver microtask, so slotchange always follows
// the records for the mutation that changed the assignment.
export function scheduleSlotchangeDelivery(): void {
  scheduleMoDelivery();
}

/**
 * Recomputes slot assignment after a DOM mutation and queues its slotchange
 * events. The wasm flush is O(1) when nothing is dirty.
 */
export function maybeScheduleSlotchange(_nodeId?: number): void {
  try {
    dom.flushSlotAssignments();
  } catch {}
  scheduleSlotchangeDelivery();
}

export function drainSignalSlots(): void {
  for (let pass = 0; pass < MAX_SLOTCHANGE_DELIVERY_PASSES; pass++) {
    let slotIds: number[];
    try {
      slotIds = Array.from(dom.drainSignalSlots());
    } catch {
      break;
    }
    if (slotIds.length === 0) break;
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
}
