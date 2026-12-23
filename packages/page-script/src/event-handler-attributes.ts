// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML event handler IDL attributes (on<type>) for realm EventTargets: a handler lives in a
// per-receiver slot and, unless the EventTarget already calls a callable on<type> property during
// dispatch, is registered as a listener too.

type ListenerTarget = {
  addEventListener(type: string, listener: unknown): void;
  removeEventListener(type: string, listener: unknown): void;
  dispatchEvent(event: unknown): boolean;
};
export interface HandlerTargetClass {
  new (): ListenerTarget;
}
type Slot = { fn: unknown; wrapper: ((event: Event) => unknown) | null };
const slotsByReceiver = new WeakMap<object, Map<string, Slot>>();
const probes = new WeakMap<HandlerTargetClass, boolean>();

// Probed once per EventTarget class. A runtime that invokes the property itself must not also get
// a listener, or the handler would run twice.
export function runtimeInvokesHandlerProperties(EventTargetClass: HandlerTargetClass): boolean {
  let invokes = probes.get(EventTargetClass);
  if (invokes !== undefined) return invokes;
  invokes = false;
  try {
    const probe = new EventTargetClass();
    const handler = (): void => {
      invokes = true;
    };
    Object.defineProperty(probe, "onksprobe", { configurable: true, get: () => handler });
    probe.dispatchEvent(new Event("ksprobe"));
  } catch {
    // A realm whose EventTarget rejects the probe answers no.
  }
  probes.set(EventTargetClass, invokes);
  return invokes;
}

export function hasEventHandlerSlots(receiver: object): boolean {
  return (slotsByReceiver.get(receiver)?.size ?? 0) > 0;
}

// Installs the on<type> accessors. Replacement keeps the slot and the listener position.
export function defineEventHandlerAttributes(options: {
  proto: object;
  types: readonly string[];
  EventTarget: HandlerTargetClass;
  /** Brand-checks the receiver and returns it, throwing Illegal invocation otherwise. */
  requireReceiver: (receiver: unknown) => object;
  /** Called after an on<type> handler is set or cleared. */
  onHandlerChange?: (receiver: object) => void;
}): void {
  const { proto, types, EventTarget: EventTargetClass, requireReceiver, onHandlerChange } = options;
  const asListener = !runtimeInvokesHandlerProperties(EventTargetClass);
  const listenerFor =
    (receiver: object, type: string) =>
    (event: Event): unknown => {
      const current = slotsByReceiver.get(receiver)?.get(type)?.fn;
      if (typeof current !== "function") return undefined;
      const result: unknown = Reflect.apply(current, receiver, [event]);
      // HTML's event handler processing cancels the event when the handler returns false.
      if (result === false) event.preventDefault();
      return result;
    };
  for (const type of types) {
    const name = "on" + type;
    const descriptor: PropertyDescriptor = {
      configurable: true,
      enumerable: true,
      get(this: unknown): unknown {
        return slotsByReceiver.get(requireReceiver(this))?.get(type)?.fn ?? null;
      },
      set(this: unknown, value: unknown): void {
        const receiver = requireReceiver(this);
        const slots = slotsByReceiver.get(receiver);
        const slot = slots?.get(type);
        if (value === null || (typeof value !== "object" && typeof value !== "function")) {
          if (!slot || !slots) return;
          slots.delete(type);
          if (slot.wrapper) (receiver as ListenerTarget).removeEventListener(type, slot.wrapper);
          onHandlerChange?.(receiver);
          return;
        }
        if (slot) {
          slot.fn = value;
          onHandlerChange?.(receiver);
          return;
        }
        const wrapper = asListener ? listenerFor(receiver, type) : null;
        if (wrapper) (receiver as ListenerTarget).addEventListener(type, wrapper);
        if (slots) slots.set(type, { fn: value, wrapper });
        else slotsByReceiver.set(receiver, new Map([[type, { fn: value, wrapper }]]));
        onHandlerChange?.(receiver);
      },
    };
    Object.defineProperty(descriptor.get, "name", { value: "get " + name, configurable: true });
    Object.defineProperty(descriptor.set, "name", { value: "set " + name, configurable: true });
    Object.defineProperty(proto, name, descriptor);
  }
}
