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

/**
 * Queues the coalesced delivery; nothing flushes per mutation, so N mutations
 * recompute assignments once.
 */
export function maybeScheduleSlotchange(_nodeId?: number): void {
  scheduleSlotchangeDelivery();
}

const extraSignalSlots = new Set<number>();

// Removing a slot from its shadow root drops it from Rust's shadow-tree walk in
// flush_slot_assignments; queue it here if it held assigned nodes so its
// `slotchange` event still fires.
export function noteRemovedSlot(slot: {
  nodeType?: unknown;
  localName?: unknown;
  _id?: number;
}): void {
  if (slot.nodeType !== 1 || slot.localName !== "slot") return;
  const id = slot._id;
  if (typeof id !== "number" || id < 0) return;
  try {
    if (dom.assignedNodesOf(id).length > 0) {
      extraSignalSlots.add(id);
      scheduleSlotchangeDelivery();
    }
  } catch {}
}

// Flushes pending slot assignments and takes the slots whose assignees changed.
// MutationObserver delivery takes this after its callbacks, so an assignment made
// inside one signals in a later delivery.
export function takeSignalSlots(): number[] {
  let slots: number[];
  try {
    slots = Array.from(dom.drainSignalSlots());
  } catch {
    slots = [];
  }
  if (extraSignalSlots.size > 0) {
    const seen = new Set(slots);
    for (const id of extraSignalSlots) {
      if (!seen.has(id)) slots.push(id);
    }
    extraSignalSlots.clear();
  }
  return slots;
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
