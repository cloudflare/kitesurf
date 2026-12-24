// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the WebIDL shape of AbortController and AbortSignal over the realm's natives.
// Reparenting AbortSignal.prototype to the shim EventTarget drops workerd's own listener store,
// so the bridge forwards native signals to the methods captured before the reparent.

type Listener = EventListenerOrEventListenerObject;
type ListenerOptions = EventTargetAddEventListenerOptions | boolean | undefined;

interface LazySignal {
  readonly aborted: boolean;
  readonly reason: unknown;
  onabort: ((event: { type: string; target: unknown }) => unknown) | null;
  throwIfAborted(): void;
  addEventListener(type: string, listener: Listener | null, options?: ListenerOptions): void;
  removeEventListener(type: string, listener: Listener | null): void;
  dispatchEvent(event: Event): boolean;
}

const LAZY_MARKER = Symbol.for("ks.lazyAbortController");
const lazyInstalledRealms = new WeakSet<object>();

function makeAbortError(): DOMException {
  return new DOMException("The operation was aborted.", "AbortError");
}

// The native controller is built on first use: constructing one in module scope is refused.
export function installLazyAbortController(targetGlobal: object = globalThis): void {
  if (lazyInstalledRealms.has(targetGlobal)) return;
  const candidate = Reflect.get(targetGlobal, "AbortController");
  if (typeof candidate !== "function") return;
  if (Reflect.get(candidate, LAZY_MARKER) === true) {
    lazyInstalledRealms.add(targetGlobal);
    return;
  }
  const Controller = candidate as { new (): AbortController };

  class LazyAbortController {
    #real: AbortController | null = null;
    #aborted = false;
    #reason: unknown = undefined;
    #listeners: Array<[string, Listener, ListenerOptions]> = [];
    #fake: LazySignal | null = null;

    #ensure(): AbortController | null {
      if (this.#real) return this.#real;
      let controller: AbortController;
      try {
        controller = new Controller();
      } catch {
        return null;
      }
      for (const [type, listener, options] of this.#listeners) {
        try {
          controller.signal.addEventListener(type, listener, options);
        } catch {}
      }
      this.#listeners.length = 0;
      if (this.#aborted) {
        try {
          controller.abort(this.#reason);
        } catch {}
      }
      this.#real = controller;
      return controller;
    }

    #fakeSignal(): LazySignal {
      if (this.#fake) return this.#fake;
      const owner = this;
      const signal: LazySignal = {
        get aborted() {
          return owner.#aborted;
        },
        get reason() {
          return owner.#reason;
        },
        onabort: null,
        throwIfAborted() {
          if (!owner.#aborted) return;
          throw owner.#reason === undefined ? makeAbortError() : owner.#reason;
        },
        addEventListener(type, listener, options) {
          if (listener === null) return;
          owner.#listeners.push([type, listener, options]);
          if (!owner.#real) return;
          try {
            owner.#real.signal.addEventListener(type, listener, options);
          } catch {}
        },
        removeEventListener(type, listener) {
          owner.#listeners = owner.#listeners.filter(([t, l]) => t !== type || l !== listener);
          if (!owner.#real || listener === null) return;
          try {
            owner.#real.signal.removeEventListener(type, listener);
          } catch {}
        },
        dispatchEvent() {
          return false;
        },
      };
      this.#fake = signal;
      return signal;
    }

    #fireAbort(): void {
      const signal = this.#fake;
      for (const [type, listener] of this.#listeners) {
        if (type !== "abort") continue;
        const event = { type: "abort", target: signal };
        try {
          if (typeof listener === "function") Reflect.apply(listener, signal, [event]);
          else Reflect.apply(listener.handleEvent, listener, [event]);
        } catch {}
      }
      if (!signal || typeof signal.onabort !== "function") return;
      try {
        Reflect.apply(signal.onabort, signal, [{ type: "abort", target: signal }]);
      } catch {}
    }

    get signal(): AbortSignal | LazySignal {
      const real = this.#ensure();
      return real ? real.signal : this.#fakeSignal();
    }

    abort(reason: unknown = undefined): void {
      if (this.#real) {
        // Forward the call as received: abort(null) keeps a null reason.
        if (arguments.length === 0) this.#real.abort();
        else this.#real.abort(reason);
        return;
      }
      if (this.#aborted) return;
      this.#aborted = true;
      this.#reason = reason === undefined ? makeAbortError() : reason;
      this.#fireAbort();
    }
  }

  Object.defineProperty(LazyAbortController, "name", {
    value: "AbortController",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(LazyAbortController, LAZY_MARKER, { value: true });
  Object.defineProperty(LazyAbortController.prototype, Symbol.toStringTag, {
    value: "AbortController",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  // Class members are non-enumerable; the IDL lists signal and abort as enumerable members.
  for (const name of ["signal", "abort"] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(LazyAbortController.prototype, name);
    if (descriptor) {
      Object.defineProperty(LazyAbortController.prototype, name, {
        ...descriptor,
        enumerable: true,
      });
    }
  }
  Object.defineProperty(targetGlobal, "AbortController", {
    value: LazyAbortController,
    writable: true,
    configurable: true,
    enumerable: false,
  });
  lazyInstalledRealms.add(targetGlobal);
}

export { patchAbortSignalInterface } from "./abort-signal-idl.ts";
