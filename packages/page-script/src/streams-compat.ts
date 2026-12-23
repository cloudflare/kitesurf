// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Translates stream queuing strategies for workerd, whose highWaterMark is a signed 32-bit
// integer, and reports Infinity desiredSize for streams whose spec highWaterMark is infinite.

const INSTALLED = Symbol.for("kitesurf.streamsCompat");

// Workerd stores a stream's highWaterMark in a signed 32-bit integer; this is its largest value.
const WORKERD_MAX_HWM = 0x7fffffff;

type NativeConstructor = Function & { readonly prototype: object };

interface NativeStrategy {
  readonly nativeHighWaterMark: number | undefined;
  readonly size: ((chunk: unknown) => unknown) | undefined;
}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function readConstructor(
  target: Record<PropertyKey, unknown>,
  name: string,
): NativeConstructor | undefined {
  const value: unknown = Reflect.get(target, name);
  return typeof value === "function" ? (value as NativeConstructor) : undefined;
}

function extractStrategy(strategy: unknown, defaultHwm: number): NativeStrategy {
  if (strategy === undefined || strategy === null) {
    return { nativeHighWaterMark: undefined, size: undefined };
  }
  if (!isObjectLike(strategy)) {
    throw new TypeError("The provided value is not of type 'QueuingStrategy'.");
  }
  const rawHwm: unknown = Reflect.get(strategy, "highWaterMark");
  const parsedHwm = rawHwm === undefined ? defaultHwm : Number(rawHwm);
  const rawSize: unknown = Reflect.get(strategy, "size");
  // An invalid size must win over an invalid highWaterMark (bad-strategies.any.js).
  if (rawSize !== undefined && typeof rawSize !== "function") {
    throw new TypeError("The strategy's size property must be a function.");
  }
  if (Number.isNaN(parsedHwm) || parsedHwm < 0) {
    throw new RangeError("Invalid highWaterMark");
  }
  const size = rawSize === undefined ? undefined : (rawSize as (chunk: unknown) => unknown);
  if (rawHwm === undefined) return { nativeHighWaterMark: undefined, size };
  if (parsedHwm === Infinity || parsedHwm > WORKERD_MAX_HWM) {
    return { nativeHighWaterMark: WORKERD_MAX_HWM, size };
  }
  return {
    nativeHighWaterMark: Number.isInteger(parsedHwm) ? parsedHwm : Math.ceil(parsedHwm),
    size,
  };
}

function strategyArg(strategy: NativeStrategy): {
  highWaterMark: number | undefined;
  size: unknown;
} {
  return { highWaterMark: strategy.nativeHighWaterMark, size: strategy.size };
}

function constructWithStrategy(nativeCtor: Function, args: unknown[], newTarget: Function): object {
  const strategy = extractStrategy(args[1], 1);
  if (args[1] === undefined || args[1] === null) {
    return Reflect.construct(nativeCtor, args, newTarget);
  }
  return Reflect.construct(nativeCtor, [args[0], strategyArg(strategy)], newTarget);
}

function constructTransformStream(
  nativeCtor: Function,
  args: unknown[],
  newTarget: Function,
): object {
  const writableArg =
    args[1] === undefined || args[1] === null
      ? undefined
      : strategyArg(extractStrategy(args[1], 1));
  const readableArg =
    args[2] === undefined || args[2] === null
      ? undefined
      : strategyArg(extractStrategy(args[2], 0));
  if (writableArg === undefined && readableArg === undefined) {
    return Reflect.construct(nativeCtor, args, newTarget);
  }
  return Reflect.construct(nativeCtor, [args[0], writableArg, readableArg], newTarget);
}

function repointConstructor(nativeCtor: NativeConstructor, shim: Function): void {
  try {
    Object.defineProperty(nativeCtor.prototype, "constructor", {
      value: shim,
      configurable: true,
      writable: true,
    });
  } catch {
    // A non-configurable constructor property keeps pointing at the native class.
  }
}

function installStreamConstructor(
  target: Record<PropertyKey, unknown>,
  name: string,
  construct: (nativeCtor: Function, args: unknown[], newTarget: Function) => object,
): void {
  const nativeCtor = readConstructor(target, name);
  if (nativeCtor === undefined) return;
  const shim = new Proxy(nativeCtor, {
    construct(_constructTarget, args, newTarget) {
      return construct(nativeCtor, args, newTarget);
    },
  });
  target[name] = shim;
  repointConstructor(nativeCtor, shim);
}

function overrideDesiredSize(ctor: NativeConstructor | undefined): void {
  if (ctor === undefined) return;
  const prototype: object = ctor.prototype;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "desiredSize");
  if (descriptor === undefined || descriptor.get === undefined) return;
  const nativeGetter = descriptor.get;
  // Only an empty infinite stream reports the native 32-bit maximum; once a chunk is queued
  // the native getter returns a large finite value, which is passed through unchanged.
  Object.defineProperty(prototype, "desiredSize", {
    configurable: true,
    enumerable: descriptor.enumerable,
    get(this: object): number | null {
      const value = nativeGetter.call(this);
      // Workerd caps an infinite highWaterMark at its 32-bit maximum.
      return value === WORKERD_MAX_HWM ? Infinity : value;
    },
  });
}

function installDesiredSizeOverrides(target: Record<PropertyKey, unknown>): void {
  for (const name of [
    "ReadableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "TransformStreamDefaultController",
  ]) {
    overrideDesiredSize(readConstructor(target, name));
  }
}

/** Installs Streams API highWaterMark translation and desiredSize reporting on target.
 * Idempotent per target. */
export function installStreamsCompat(target: Record<PropertyKey, unknown>): void {
  if (Reflect.get(target, INSTALLED) === true) return;
  Object.defineProperty(target, INSTALLED, { value: true, configurable: false });
  installStreamConstructor(target, "ReadableStream", constructWithStrategy);
  installStreamConstructor(target, "WritableStream", constructWithStrategy);
  installStreamConstructor(target, "TransformStream", constructTransformStream);
  installDesiredSizeOverrides(target);
}
