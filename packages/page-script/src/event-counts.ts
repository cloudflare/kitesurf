// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// performance.eventCounts: the EventCounts maplike of dispatched event types to counts. RUM
// libraries read it on their event-timing path, and crash or skip it when it is undefined.

import type { KitesurfInternals } from "./internal-state.js";

// The Event Timing spec seeds performance.eventCounts with every event type the UA supports from
// the §1.4 list. Only these types are counted; other dispatched events are ignored.
// https://w3c.github.io/event-timing/#sec-events-exposed
const EVENT_TYPES = [
  "auxclick",
  "click",
  "contextmenu",
  "dblclick",
  "mousedown",
  "mouseenter",
  "mouseleave",
  "mouseout",
  "mouseover",
  "mouseup",
  "pointerover",
  "pointerenter",
  "pointerdown",
  "pointerup",
  "pointercancel",
  "pointerout",
  "pointerleave",
  "gotpointercapture",
  "lostpointercapture",
  "touchstart",
  "touchend",
  "touchcancel",
  "keydown",
  "keypress",
  "keyup",
  "beforeinput",
  "input",
  "compositionstart",
  "compositionupdate",
  "compositionend",
  "dragstart",
  "dragend",
  "dragenter",
  "dragleave",
  "dragover",
  "drop",
] as const;

export function installEventCounts(perf: object, internals: KitesurfInternals): void {
  const data = new WeakMap<object, Map<string, number>>();
  // Only the installer's own construction may populate the WeakMap: page code that calls
  // `new EventCounts()` must throw like Chrome's, which has no exposed constructor.
  let constructible = false;
  class EventCounts {
    constructor() {
      if (!constructible) throw new TypeError("Illegal constructor");
      data.set(this, new Map(EVENT_TYPES.map((type) => [type, 0])));
    }
    get size() {
      return data.get(this)?.size ?? 0;
    }
    get(type: string) {
      return data.get(this)?.get(String(type));
    }
    has(type: string) {
      return data.get(this)?.has(String(type)) ?? false;
    }
    entries() {
      return (data.get(this) ?? new Map()).entries();
    }
    keys() {
      return (data.get(this) ?? new Map()).keys();
    }
    values() {
      return (data.get(this) ?? new Map()).values();
    }
    forEach(cb: (value: number, key: string, map: EventCounts) => void, thisArg?: unknown) {
      data.get(this)?.forEach((value, key) => cb.call(thisArg, value, key, this));
    }
    [Symbol.iterator]() {
      return (data.get(this) ?? new Map())[Symbol.iterator]();
    }
  }
  Object.defineProperty(EventCounts.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "EventCounts",
  });
  constructible = true;
  const counts = new EventCounts();
  constructible = false;
  const perfProto = Object.getPrototypeOf(perf);
  if (perfProto && perfProto !== Object.prototype) {
    Object.defineProperty(perfProto, "eventCounts", {
      get() {
        return counts;
      },
      configurable: true,
      enumerable: true,
    });
  } else {
    Object.defineProperty(perf, "eventCounts", {
      value: counts,
      writable: false,
      configurable: true,
      enumerable: false,
    });
  }
  if (typeof (globalThis as Record<string, unknown>).EventCounts === "undefined") {
    Object.defineProperty(globalThis, "EventCounts", {
      value: EventCounts,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
  internals.recordEventCount = (type: string) => {
    const map = data.get(counts);
    if (!map || !map.has(type)) return;
    map.set(type, (map.get(type) ?? 0) + 1);
  };
}
