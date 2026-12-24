// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebMessaging compatibility patches for the page realm: MessageEvent validation and
// window.postMessage delivery. structuredClone itself lives in structured-clone-compat.ts.

import { state } from "./state.ts";
import { cloneWithTransfer, installStructuredCloneCompat } from "./structured-clone-compat.ts";

const INSTALLED = Symbol.for("kitesurf.webMessagingCompat");
const EMPTY_PORTS: readonly unknown[] = Object.freeze([]);

type RealmGlobal = Record<PropertyKey, unknown>;
type Callable = (...args: unknown[]) => unknown;

/** The realm the patches install into and the hooks they need from it. */
export interface WebMessagingCompatEnv {
  /** Target global object (globalThis in page-script or a test realm object). */
  readonly global: RealmGlobal;
  /** The Window instance whose postMessage should be enhanced (defaults to global.window). */
  readonly window?: object | null;
  /** Returns the current document origin ("null" when opaque). */
  readonly getOrigin: () => string;
  /** Task scheduler for window.postMessage delivery. */
  readonly queueTask: (task: () => void) => void;
}

interface CompatContext {
  readonly env: WebMessagingCompatEnv;
  readonly frozenPorts: WeakMap<object, readonly unknown[]>;
  readonly userActivations: WeakMap<object, unknown>;
  readonly undefinedDataEvents: WeakSet<object>;
  readonly queueTask: (task: () => void) => void;
  readonly getOrigin: () => string;
}

function callableOf(value: unknown): Callable | null {
  return typeof value === "function" ? (value as Callable) : null;
}

function prototypeOf(ctor: unknown): object | null {
  if (typeof ctor !== "function") return null;
  const prototype: unknown = Reflect.get(ctor, "prototype");
  return typeof prototype === "object" && prototype !== null ? prototype : null;
}

function isInstanceOf(value: unknown, ctor: unknown): boolean {
  if (typeof ctor !== "function") return false;
  if (value === null || (typeof value !== "object" && typeof value !== "function")) return false;
  return value instanceof ctor;
}

function setGlobal(target: RealmGlobal, name: string, value: unknown): void {
  try {
    Object.defineProperty(target, name, {
      value,
      writable: true,
      configurable: true,
    });
  } catch {
    Reflect.set(target, name, value);
  }
}

function createDomException(ctx: CompatContext, message: string, name: string): Error {
  const ctor = ctx.env.global.DOMException;
  if (typeof ctor === "function") {
    return Reflect.construct(ctor, [message, name]) as Error;
  }
  const error = new Error(message);
  error.name = name;
  return error;
}

function isMessagePort(ctx: CompatContext, value: unknown): value is object {
  return isInstanceOf(value, ctx.env.global.MessagePort);
}

function sequenceOf(raw: unknown): Iterable<unknown> | null {
  if (raw === null || (typeof raw !== "object" && typeof raw !== "function")) return null;
  const iterator: unknown = Reflect.get(raw, Symbol.iterator);
  return typeof iterator === "function" ? (raw as Iterable<unknown>) : null;
}

function convertMessagePorts(ctx: CompatContext, raw: unknown, label: string): readonly unknown[] {
  if (raw === undefined) return EMPTY_PORTS;
  const iterable = sequenceOf(raw);
  if (iterable === null) {
    throw new TypeError(
      `Failed to read the 'ports' property from '${label}': The provided value cannot be converted to a sequence.`,
    );
  }
  const ports: unknown[] = [];
  for (const item of iterable) {
    if (!isMessagePort(ctx, item)) {
      throw new TypeError(
        `Failed to read the 'ports' property from '${label}': The provided value is not of type 'MessagePort'.`,
      );
    }
    ports.push(item);
  }
  return Object.freeze(ports);
}

function validateMessageSource(ctx: CompatContext, source: unknown): unknown {
  if (source === undefined || source === null) return null;
  if (typeof source !== "object" && typeof source !== "function") {
    throw new TypeError(
      "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventSource'.",
    );
  }
  if (source === ctx.env.window || source === ctx.env.global) return source;
  if (isMessagePort(ctx, source)) return source;
  if (isInstanceOf(source, ctx.env.global.Window)) return source;
  if (typeof Reflect.get(source, "postMessage") === "function") return source;
  throw new TypeError(
    "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventSource'.",
  );
}

function installInitMessageEvent(
  ctx: CompatContext,
  Base: unknown,
  prototype: object,
  original: Function,
): void {
  const compat = function initMessageEvent(this: object, ...args: unknown[]): void {
    if (!isInstanceOf(this, Base)) throw new TypeError("Illegal invocation");
    if (args.length < 1) {
      throw new TypeError(
        "Failed to execute 'initMessageEvent' on 'MessageEvent': 1 argument required, but only 0 present.",
      );
    }
    const ports = convertMessagePorts(ctx, args[7], "initMessageEvent");
    Reflect.apply(original, this, args);
    if (Reflect.get(this, "eventPhase") === 0) ctx.frozenPorts.set(this, ports);
  };
  Object.defineProperty(compat, "length", { value: 1, configurable: true });
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "initMessageEvent");
  if (descriptor === undefined) return;
  Object.defineProperty(prototype, "initMessageEvent", { ...descriptor, value: compat });
}

function installMessageEventPrototype(ctx: CompatContext, Base: unknown, prototype: object): void {
  const dataDescriptor = Object.getOwnPropertyDescriptor(prototype, "data");
  const originalData = dataDescriptor?.get ?? null;
  if (originalData !== null) {
    Object.defineProperty(prototype, "data", {
      get: function data(this: object): unknown {
        if (ctx.undefinedDataEvents.has(this)) return undefined;
        return originalData.call(this);
      },
      enumerable: true,
      configurable: true,
    });
  }
  const portsDescriptor = Object.getOwnPropertyDescriptor(prototype, "ports");
  const originalPorts = portsDescriptor?.get ?? null;
  Object.defineProperty(prototype, "ports", {
    get: function ports(this: object): readonly unknown[] {
      const frozen = ctx.frozenPorts.get(this);
      if (frozen !== undefined) return frozen;
      if (originalPorts !== null) return originalPorts.call(this);
      throw new TypeError("Illegal invocation");
    },
    enumerable: true,
    configurable: true,
  });
  Object.defineProperty(prototype, "userActivation", {
    get: function userActivation(this: object): unknown {
      if (!isInstanceOf(this, Base)) throw new TypeError("Illegal invocation");
      return ctx.userActivations.get(this) ?? null;
    },
    enumerable: true,
    configurable: true,
  });
  const originalInit: unknown = Reflect.get(prototype, "initMessageEvent");
  if (typeof originalInit === "function") {
    installInitMessageEvent(ctx, Base, prototype, originalInit);
  }
}

function installMessageEvent(ctx: CompatContext): void {
  const Base = ctx.env.global.MessageEvent;
  if (typeof Base !== "function") return;
  const prototype = prototypeOf(Base);
  if (prototype === null) return;
  installMessageEventPrototype(ctx, Base, prototype);
  const wrapped = new Proxy(Base, {
    construct(target, args, newTarget): object {
      if (args.length < 1) {
        throw new TypeError(
          "Failed to construct 'MessageEvent': 1 argument required, but only 0 present.",
        );
      }
      const init = args[1];
      if (
        init !== undefined &&
        init !== null &&
        typeof init !== "object" &&
        typeof init !== "function"
      ) {
        throw new TypeError(
          "Failed to construct 'MessageEvent': The provided value is not of type 'MessageEventInit'.",
        );
      }
      const initSource = init ?? {};
      const dictionary = {
        bubbles: Reflect.get(initSource, "bubbles"),
        cancelable: Reflect.get(initSource, "cancelable"),
        composed: Reflect.get(initSource, "composed"),
        data: Reflect.get(initSource, "data"),
        origin: Reflect.get(initSource, "origin"),
        lastEventId: Reflect.get(initSource, "lastEventId"),
        source: validateMessageSource(ctx, Reflect.get(initSource, "source")),
        ports: convertMessagePorts(ctx, Reflect.get(initSource, "ports"), "MessageEventInit"),
      };
      const userActivation = Reflect.get(initSource, "userActivation");
      const event: object = Reflect.construct(target, [args[0], dictionary], newTarget);
      ctx.frozenPorts.set(event, dictionary.ports);
      ctx.userActivations.set(event, userActivation ?? null);
      return event;
    },
  });
  Object.defineProperty(prototype, "constructor", {
    value: wrapped,
    writable: true,
    configurable: true,
  });
  Object.defineProperty(wrapped, "length", { value: 1, configurable: true });
  Object.defineProperty(wrapped, "name", { value: "MessageEvent", configurable: true });
  setGlobal(ctx.env.global, "MessageEvent", wrapped);
}

function checkTargetOrigin(ctx: CompatContext, raw: unknown): string {
  const origin = raw === undefined ? "/" : String(raw);
  if (origin === "*" || origin === "/") return origin;
  try {
    return new URL(origin).origin;
  } catch {
    throw createDomException(
      ctx,
      `Failed to execute 'postMessage' on 'Window': Invalid target origin '${origin}'.`,
      "SyntaxError",
    );
  }
}

function convertTransfer(ctx: CompatContext, raw: unknown): object[] {
  if (raw === undefined) return [];
  const iterable = sequenceOf(raw);
  if (iterable === null) {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
    );
  }
  const items: object[] = [];
  for (const item of iterable) {
    if (typeof item !== "object" || item === null) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'Window': The provided value is not of type 'object'.",
      );
    }
    items.push(item);
  }
  return items;
}

function parsePostMessageArgs(
  ctx: CompatContext,
  args: readonly unknown[],
): { message: unknown; targetOrigin: string; transfer: object[] } {
  if (args.length === 0) {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.",
    );
  }
  const second = args[1];
  const dictionary =
    args.length < 3 &&
    (second === undefined ||
      second === null ||
      typeof second === "object" ||
      typeof second === "function");
  const options = second ?? {};
  const rawOrigin = dictionary ? Reflect.get(options, "targetOrigin") : second;
  const rawTransfer = dictionary ? Reflect.get(options, "transfer") : args[2];
  return {
    message: args[0],
    targetOrigin: checkTargetOrigin(ctx, rawOrigin),
    transfer: convertTransfer(ctx, rawTransfer),
  };
}

function markTrusted(event: object): void {
  const descriptor = Object.getOwnPropertyDescriptor(event, "isTrusted");
  if (descriptor !== undefined && descriptor.configurable === false) return;
  try {
    Object.defineProperty(event, "isTrusted", {
      value: true,
      enumerable: true,
      configurable: false,
    });
  } catch {}
}

function dispatchTrusted(target: object, event: object): void {
  try {
    Reflect.apply(state.dispatchTrustedEvent, undefined, [target, event]);
    return;
  } catch {
    const fallback = callableOf(Reflect.get(target, "dispatchEvent"));
    if (fallback !== null) fallback.call(target, event);
  }
}

function installWindowPostMessage(ctx: CompatContext): void {
  const win = ctx.env.window;
  if (win === null || win === undefined) return;
  if (typeof Reflect.get(win, "postMessage") !== "function") return;
  const compat = function postMessage(this: unknown, ...args: unknown[]): void {
    const call = parsePostMessageArgs(ctx, args);
    const serialized = cloneWithTransfer(ctx.env.global, call.message, call.transfer);
    const origin = ctx.getOrigin();
    if (call.targetOrigin !== "*" && call.targetOrigin !== "/" && call.targetOrigin !== origin) {
      return;
    }
    const data = serialized.value;
    const ports = serialized.ports;
    ctx.queueTask((): void => {
      const Ctor = ctx.env.global.MessageEvent;
      if (typeof Ctor !== "function") return;
      const event: object = Reflect.construct(Ctor, [
        "message",
        { data, origin, source: win, ports },
      ]);
      if (data === undefined) ctx.undefinedDataEvents.add(event);
      markTrusted(event);
      dispatchTrusted(win, event);
    });
  };
  Object.defineProperty(compat, "length", { value: 1, configurable: true });
  Reflect.set(win, "postMessage", compat);
  if (ctx.env.global !== win) Reflect.set(ctx.env.global, "postMessage", compat);
}

function portTransferItems(args: readonly unknown[]): unknown[] {
  const options = args[1];
  if (options === undefined || options === null) return [];
  if (typeof options !== "object" && typeof options !== "function") return [];
  const iterator = Reflect.get(options, Symbol.iterator);
  if (typeof iterator === "function") return Array.from(options as Iterable<unknown>);
  const iterable = sequenceOf(Reflect.get(options, "transfer"));
  return iterable === null ? [] : Array.from(iterable);
}

function installPortPostMessage(ctx: CompatContext): void {
  const prototype = prototypeOf(ctx.env.global.MessagePort);
  if (prototype === null) return;
  const native: unknown = Reflect.get(prototype, "postMessage");
  if (typeof native !== "function") return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "postMessage");
  if (descriptor === undefined) return;
  const compat = function postMessage(this: unknown, ...args: unknown[]): void {
    if (!isMessagePort(ctx, this)) {
      Reflect.apply(native, this, args);
      return;
    }
    const closed = Reflect.get(this, "_closed") === true || Reflect.get(this, "_detached") === true;
    if (!closed) {
      Reflect.apply(native, this, args);
      return;
    }
    // The closed port still validates and serializes, then drops the message before
    // transferring its ports, so the detach step is repeated here.
    Reflect.apply(native, this, args);
    for (const item of portTransferItems(args)) {
      if (isMessagePort(ctx, item) && Reflect.get(item, "_detached") !== true) {
        const transfer: unknown = Reflect.get(item, "__ksTransfer");
        if (typeof transfer === "function") Reflect.apply(transfer, item, []);
      }
    }
  };
  Object.defineProperty(compat, "length", { value: 1, configurable: true });
  Object.defineProperty(prototype, "postMessage", { ...descriptor, value: compat });
}

/** Installs the WebMessaging and structuredClone patches for one realm: MessageEvent validation
 * and userActivation, structuredClone, window.postMessage delivery, and closed-port
 * detachment. Idempotent per target global. */
export function installWebMessagingCompat(env: WebMessagingCompatEnv): void {
  if (Reflect.get(env.global, INSTALLED) === true) return;
  const ctx: CompatContext = {
    env,
    frozenPorts: new WeakMap(),
    userActivations: new WeakMap(),
    undefinedDataEvents: new WeakSet(),
    queueTask: env.queueTask,
    getOrigin: env.getOrigin,
  };
  installMessageEvent(ctx);
  installStructuredCloneCompat(env.global);
  installWindowPostMessage(ctx);
  installPortPostMessage(ctx);
  Reflect.set(env.global, INSTALLED, true);
}
