// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Streams API conformance shims. Workerd's Response, Request, fetch, Blob.stream(), the encoding
// and compression streams, and Workers RPC accept only workerd's own stream objects, so every
// shim below wraps a native constructor and returns its native instances. Only argument
// conversion, WebIDL lengths and desiredSize reporting change.

const INSTALLED = Symbol.for("kitesurf.streamsCompat");

// Workerd stores a stream's highWaterMark in a signed 32-bit integer; this is its largest value.
const WORKERD_MAX_HWM = 0x7fffffff;

const ILLEGAL_INVOCATION = "Illegal invocation";

type NativeConstructor = Function & { readonly prototype: object };

interface NormalizedStrategy {
  /** The spec highWaterMark, which may be Infinity or fractional. */
  readonly specHighWaterMark: number;
  /** The safe integer workerd accepts, or undefined when the default applies. */
  readonly nativeHighWaterMark: number | undefined;
  /** The validated size callback, or undefined. */
  readonly size: ((chunk: unknown) => unknown) | undefined;
  /** Whether the spec highWaterMark is Infinity or above workerd's 32-bit ceiling. */
  readonly isInfiniteHwm: boolean;
  /** Whether the strategy needs a size wrapper or a desiredSize override. */
  readonly needsCompatLayer: boolean;
}

interface NativeStrategy {
  readonly highWaterMark: number | undefined;
  readonly size: ((chunk: unknown) => number) | undefined;
}

interface ControllerBox {
  controller: object | undefined;
}

/** Controllers, writers and stream objects whose spec desiredSize is Infinity. */
const infiniteHwmStreams = new WeakSet<object>();

/** Native prototypes already carrying the desiredSize getter override. */
const patchedDesiredSizePrototypes = new WeakSet<object>();

const DEFAULT_HWM_ONE: NormalizedStrategy = {
  specHighWaterMark: 1,
  nativeHighWaterMark: undefined,
  size: undefined,
  isInfiniteHwm: false,
  needsCompatLayer: false,
};

const DEFAULT_HWM_ZERO: NormalizedStrategy = {
  specHighWaterMark: 0,
  nativeHighWaterMark: undefined,
  size: undefined,
  isInfiniteHwm: false,
  needsCompatLayer: false,
};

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

/** WebIDL QueuingStrategy conversion plus workerd's highWaterMark limits (§4.3). */
function extractStrategy(strategy: unknown, defaultHwm: number): NormalizedStrategy {
  if (strategy === undefined || strategy === null) {
    return defaultHwm === 0 ? DEFAULT_HWM_ZERO : DEFAULT_HWM_ONE;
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
  if (rawHwm === undefined) {
    return {
      specHighWaterMark: defaultHwm,
      nativeHighWaterMark: undefined,
      size,
      isInfiniteHwm: false,
      needsCompatLayer: size !== undefined,
    };
  }
  if (parsedHwm === Infinity || parsedHwm > WORKERD_MAX_HWM) {
    return {
      specHighWaterMark: parsedHwm,
      nativeHighWaterMark: WORKERD_MAX_HWM,
      size,
      isInfiniteHwm: true,
      needsCompatLayer: true,
    };
  }
  const isFractional = !Number.isInteger(parsedHwm);
  return {
    specHighWaterMark: parsedHwm,
    nativeHighWaterMark: isFractional ? Math.ceil(parsedHwm) : parsedHwm,
    size,
    isInfiniteHwm: false,
    needsCompatLayer: isFractional || size !== undefined,
  };
}

function errorController(box: ControllerBox, error: RangeError): void {
  const controller = box.controller;
  if (controller === undefined) return;
  try {
    Reflect.apply(Reflect.get(controller, "error"), controller, [error]);
  } catch {
    // A size callback that already errored the controller keeps that first error; the native
    // stream reports it, and the RangeError below is what the enqueueing caller sees.
  }
}

/** Wraps a page size callback with the spec validation and workerd's integer return. */
function wrapSize(
  size: (chunk: unknown) => unknown,
  box: ControllerBox | undefined,
): (chunk: unknown) => number {
  return (chunk: unknown): number => {
    const amount = Number(size(chunk));
    if (!Number.isFinite(amount) || amount < 0) {
      const error = new RangeError("Chunk size is invalid");
      if (box !== undefined) errorController(box, error);
      throw error;
    }
    return amount > WORKERD_MAX_HWM ? WORKERD_MAX_HWM : Math.ceil(amount);
  };
}

function nativeStrategyOf(
  strategy: NormalizedStrategy,
  box: ControllerBox | undefined,
): NativeStrategy {
  const size = strategy.size;
  return {
    highWaterMark: strategy.nativeHighWaterMark,
    size: size === undefined ? undefined : wrapSize(size, box),
  };
}

interface KnownType {
  readonly value: unknown;
}

// Proxies an underlying source, sink or transformer so the controller workerd passes to a
// callback is recorded. Wrapper functions are cached per callback, so a property read once per
// chunk allocates nothing. `knownType` replays an already-converted `type` member.
function wrapSourceMethods(
  source: object,
  methods: ReadonlyArray<readonly [string, number]>,
  box: ControllerBox,
  infiniteHwm: boolean,
  knownType?: KnownType,
): object {
  const wrappers = new Map<string, Function>();
  const target: object = Object.create(null);
  return new Proxy(target, {
    get(_target, property) {
      if (knownType !== undefined && property === "type") return knownType.value;
      const value: unknown = Reflect.get(source, property, source);
      if (typeof property !== "string") return value;
      const controllerIndex = methodControllerIndex(methods, property);
      if (controllerIndex === undefined || typeof value !== "function") return value;
      const cached = wrappers.get(property);
      if (cached !== undefined) return cached;
      const wrapper = (...callArgs: unknown[]): unknown => {
        const controller = callArgs[controllerIndex];
        if (isObjectLike(controller)) {
          box.controller = controller;
          // desiredSize is read inside start and pull, before construction returns.
          if (infiniteHwm) infiniteHwmStreams.add(controller);
        }
        return Reflect.apply(value, source, callArgs);
      };
      wrappers.set(property, wrapper);
      return wrapper;
    },
  });
}

function methodControllerIndex(
  methods: ReadonlyArray<readonly [string, number]>,
  property: string,
): number | undefined {
  for (const [name, index] of methods) {
    if (name === property) return index;
  }
  return undefined;
}

const READABLE_SOURCE_METHODS: ReadonlyArray<readonly [string, number]> = [
  ["start", 0],
  ["pull", 0],
];

const WRITABLE_SINK_METHODS: ReadonlyArray<readonly [string, number]> = [
  ["start", 0],
  ["write", 1],
];

const TRANSFORMER_METHODS: ReadonlyArray<readonly [string, number]> = [
  ["start", 0],
  ["transform", 1],
  ["flush", 0],
];

/**
 * Installs Streams API WebIDL and spec-parity shims on `target` (page or worker globalThis)
 * while preserving workerd's native stream instances and prototypes. Idempotent per target.
 */
export function installStreamsCompat(target: Record<PropertyKey, unknown>): void {
  if (Reflect.get(target, INSTALLED) === true) return;
  Object.defineProperty(target, INSTALLED, {
    value: true,
    configurable: false,
    enumerable: false,
    writable: false,
  });

  const nativeReadable = readConstructor(target, "ReadableStream");
  const nativeWritable = readConstructor(target, "WritableStream");
  const nativeTransform = readConstructor(target, "TransformStream");

  if (nativeReadable !== undefined) installReadableStream(target, nativeReadable);
  if (nativeWritable !== undefined) installWritableStream(target, nativeWritable);
  if (nativeTransform !== undefined) installTransformStream(target, nativeTransform);

  installQueuingStrategies(target);
  if (nativeReadable !== undefined) installAsyncIteratorPrototype(nativeReadable);
  installDesiredSizeOverrides(target);
  installWebIdlLengths(target);
}

function installReadableStream(
  target: Record<PropertyKey, unknown>,
  nativeCtor: NativeConstructor,
): void {
  const shim = new Proxy(nativeCtor, {
    construct(constructTarget, args, newTarget) {
      return constructReadableStream(constructTarget, args, newTarget);
    },
  });
  target.ReadableStream = shim;
  repointConstructor(nativeCtor, shim);
  installFrom(shim, nativeCtor);
}

function constructReadableStream(
  nativeCtor: Function,
  args: unknown[],
  newTarget: Function,
): object {
  const underlyingSource: unknown = args[0];
  const rawStrategy: unknown = args[1];
  const strategy = extractStrategy(rawStrategy, 1);
  const source = isObjectLike(underlyingSource) ? underlyingSource : undefined;

  let typeValue: unknown;
  let typeKnown = false;
  if (source !== undefined && strategy.size !== undefined) {
    typeValue = Reflect.get(source, "type");
    typeKnown = true;
    if (typeValue === "bytes") {
      throw new TypeError("A byte source cannot have a size strategy.");
    }
  }

  if (!strategy.needsCompatLayer) {
    const passesStrategy = rawStrategy !== undefined && rawStrategy !== null;
    const nativeArgs = passesStrategy
      ? [underlyingSource, nativeStrategyOf(strategy, undefined)]
      : args;
    return Reflect.construct(nativeCtor, nativeArgs, newTarget);
  }

  const box: ControllerBox = { controller: undefined };
  const wrappedSource =
    source === undefined
      ? underlyingSource
      : wrapSourceMethods(
          source,
          READABLE_SOURCE_METHODS,
          box,
          strategy.isInfiniteHwm,
          typeKnown ? { value: typeValue } : undefined,
        );
  const stream = Reflect.construct(
    nativeCtor,
    [wrappedSource, nativeStrategyOf(strategy, box)],
    newTarget,
  );
  if (strategy.isInfiniteHwm && box.controller !== undefined) {
    infiniteHwmStreams.add(box.controller);
  }
  return stream;
}

function installWritableStream(
  target: Record<PropertyKey, unknown>,
  nativeCtor: NativeConstructor,
): void {
  const shim = new Proxy(nativeCtor, {
    construct(constructTarget, args, newTarget) {
      return constructWritableStream(constructTarget, args, newTarget);
    },
  });
  target.WritableStream = shim;
  repointConstructor(nativeCtor, shim);
  installWriterRegistration(nativeCtor);
}

function constructWritableStream(
  nativeCtor: Function,
  args: unknown[],
  newTarget: Function,
): object {
  const underlyingSink: unknown = args[0];
  const rawStrategy: unknown = args[1];
  const strategy = extractStrategy(rawStrategy, 1);
  const sink = isObjectLike(underlyingSink) ? underlyingSink : undefined;
  if (sink !== undefined && Reflect.get(sink, "type") !== undefined) {
    throw new RangeError("WritableStream does not support a 'type' property.");
  }

  if (!strategy.needsCompatLayer) {
    const passesStrategy = rawStrategy !== undefined && rawStrategy !== null;
    const nativeArgs = passesStrategy
      ? [underlyingSink, nativeStrategyOf(strategy, undefined)]
      : args;
    return Reflect.construct(nativeCtor, nativeArgs, newTarget);
  }

  const box: ControllerBox = { controller: undefined };
  const wrappedSink =
    sink === undefined
      ? underlyingSink
      : wrapSourceMethods(sink, WRITABLE_SINK_METHODS, box, false);
  const stream = Reflect.construct(
    nativeCtor,
    [wrappedSink, nativeStrategyOf(strategy, box)],
    newTarget,
  );
  if (strategy.isInfiniteHwm) infiniteHwmStreams.add(stream);
  return stream;
}

function installTransformStream(
  target: Record<PropertyKey, unknown>,
  nativeCtor: NativeConstructor,
): void {
  const shim = new Proxy(nativeCtor, {
    construct(constructTarget, args, newTarget) {
      return constructTransformStream(constructTarget, args, newTarget);
    },
  });
  target.TransformStream = shim;
  repointConstructor(nativeCtor, shim);
}

function constructTransformStream(
  nativeCtor: Function,
  args: unknown[],
  newTarget: Function,
): object {
  const transformer: unknown = args[0];
  const writableStrategy = extractStrategy(args[1], 1);
  const readableStrategy = extractStrategy(args[2], 0);
  const source = isObjectLike(transformer) ? transformer : undefined;
  if (
    source !== undefined &&
    (Reflect.get(source, "readableType") !== undefined ||
      Reflect.get(source, "writableType") !== undefined)
  ) {
    throw new RangeError("TransformStream does not support 'readableType' or 'writableType'.");
  }

  const box: ControllerBox | undefined = readableStrategy.needsCompatLayer
    ? { controller: undefined }
    : undefined;
  const wrappedTransformer =
    source !== undefined && box !== undefined
      ? wrapSourceMethods(source, TRANSFORMER_METHODS, box, readableStrategy.isInfiniteHwm)
      : transformer;
  const writableArg =
    args[1] === undefined || args[1] === null
      ? undefined
      : nativeStrategyOf(writableStrategy, undefined);
  const readableArg =
    args[2] === undefined || args[2] === null ? undefined : nativeStrategyOf(readableStrategy, box);
  const nativeArgs =
    writableArg === undefined && readableArg === undefined
      ? args
      : [wrappedTransformer, writableArg, readableArg];
  const stream = Reflect.construct(nativeCtor, nativeArgs, newTarget);

  if (readableStrategy.isInfiniteHwm) {
    infiniteHwmStreams.add(Reflect.get(stream, "readable"));
    if (box !== undefined && box.controller !== undefined) {
      infiniteHwmStreams.add(box.controller);
    }
  }
  if (writableStrategy.isInfiniteHwm) infiniteHwmStreams.add(Reflect.get(stream, "writable"));
  return stream;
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

function installWriterRegistration(nativeCtor: NativeConstructor): void {
  const prototype: object = nativeCtor.prototype;
  const nativeGetWriter: unknown = Reflect.get(prototype, "getWriter");
  if (typeof nativeGetWriter !== "function") return;
  Object.defineProperty(prototype, "getWriter", {
    configurable: true,
    enumerable: true,
    writable: true,
    value(this: object, ...args: unknown[]): unknown {
      const writer: unknown = Reflect.apply(nativeGetWriter, this, args);
      if (infiniteHwmStreams.has(this) && isObjectLike(writer)) {
        infiniteHwmStreams.add(writer);
      }
      return writer;
    },
  });
}

function installFrom(shim: Function, nativeCtor: NativeConstructor): void {
  const nativeFrom: unknown = Reflect.get(nativeCtor, "from");
  if (typeof nativeFrom !== "function") return;
  const from = function (this: unknown, asyncIterable?: unknown): unknown {
    if (
      arguments.length < 1 ||
      asyncIterable === null ||
      (typeof asyncIterable !== "object" && typeof asyncIterable !== "function")
    ) {
      throw new TypeError(
        "Failed to execute 'from' on 'ReadableStream': parameter 1 is not iterable.",
      );
    }
    return Reflect.apply(nativeFrom, this, [asyncIterable]);
  };
  Object.defineProperty(from, "name", { value: "from", configurable: true });
  Object.defineProperty(from, "length", { value: 1, configurable: true });
  Object.defineProperty(shim, "from", { value: from, configurable: true, writable: true });
}

function installAsyncIteratorPrototype(nativeCtor: NativeConstructor): void {
  let iteratorPrototype: object;
  try {
    const probe: object = Reflect.construct(nativeCtor, [], nativeCtor);
    const values: unknown = Reflect.get(probe, "values");
    if (typeof values !== "function") return;
    iteratorPrototype = Object.getPrototypeOf(Reflect.apply(values, probe, [])) as object;
  } catch {
    return;
  }
  // The spec prototype has only next and return; the native one also exposes constructor.
  Reflect.deleteProperty(iteratorPrototype, "constructor");
  alignLength(Reflect.get(iteratorPrototype, "return"), 1);
  alignLength(Reflect.get(iteratorPrototype, "next"), 0);
}

function installDesiredSizeOverrides(target: Record<PropertyKey, unknown>): void {
  overrideDesiredSize(readConstructor(target, "ReadableStreamDefaultController"));
  overrideDesiredSize(readConstructor(target, "WritableStreamDefaultWriter"));
  overrideDesiredSize(readConstructor(target, "TransformStreamDefaultController"));
}

function overrideDesiredSize(ctor: NativeConstructor | undefined): void {
  if (ctor === undefined) return;
  const prototype: object = ctor.prototype;
  if (patchedDesiredSizePrototypes.has(prototype)) return;
  const descriptor = Object.getOwnPropertyDescriptor(prototype, "desiredSize");
  if (descriptor === undefined || descriptor.get === undefined) return;
  const nativeGetter = descriptor.get;
  patchedDesiredSizePrototypes.add(prototype);
  Object.defineProperty(prototype, "desiredSize", {
    configurable: true,
    enumerable: descriptor.enumerable,
    get(this: object): number | null {
      if (!infiniteHwmStreams.has(this)) return nativeGetter.call(this);
      const value = nativeGetter.call(this);
      // A closed or errored stream still reports 0 or null; only a live queue is unbounded.
      return value === null || value === 0 ? value : Infinity;
    },
  });
}

function installWebIdlLengths(target: Record<PropertyKey, unknown>): void {
  alignConstructorLength(target, "ReadableStreamDefaultReader", 1);
  alignConstructorLength(target, "ReadableStreamBYOBReader", 1);
  alignConstructorLength(target, "WritableStreamDefaultWriter", 1);
  alignMethodLength(target, "ReadableStream", "pipeThrough", 1);
  alignMethodLength(target, "ReadableStream", "pipeTo", 1);
  alignMethodLength(target, "ReadableStreamBYOBReader", "read", 1);
  alignMethodLength(target, "ReadableByteStreamController", "enqueue", 1);
  alignMethodLength(target, "ReadableStreamBYOBRequest", "respond", 1);
  alignMethodLength(target, "ReadableStreamBYOBRequest", "respondWithNewView", 1);
}

function alignConstructorLength(
  target: Record<PropertyKey, unknown>,
  name: string,
  length: number,
): void {
  const ctor = readConstructor(target, name);
  if (ctor !== undefined) alignLength(ctor, length);
}

function alignMethodLength(
  target: Record<PropertyKey, unknown>,
  name: string,
  method: string,
  length: number,
): void {
  const ctor = readConstructor(target, name);
  if (ctor === undefined) return;
  alignLength(Reflect.get(ctor.prototype, method), length);
}

function alignLength(fn: unknown, length: number): void {
  if (typeof fn !== "function" || fn.length === length) return;
  const descriptor = Object.getOwnPropertyDescriptor(fn, "length");
  if (descriptor === undefined || descriptor.configurable !== true) return;
  Object.defineProperty(fn, "length", { value: length, configurable: true });
}

const COUNT_SIZE = {
  size(): number {
    return 1;
  },
}.size;

const BYTE_LENGTH_SIZE = {
  size(chunk: { byteLength?: unknown }): unknown {
    return chunk.byteLength;
  },
}.size;

const strategyHighWaterMarks = new WeakMap<object, number>();

function readHighWaterMark(init: unknown, interfaceName: string): number {
  if (!isObjectLike(init)) {
    throw new TypeError(
      `Failed to construct '${interfaceName}': The provided value is not of type 'QueuingStrategyInit'.`,
    );
  }
  const raw: unknown = Reflect.get(init, "highWaterMark");
  if (raw === undefined) {
    throw new TypeError(
      `Failed to construct '${interfaceName}': required member highWaterMark is undefined.`,
    );
  }
  return Number(raw);
}

function highWaterMarkOf(receiver: object): number {
  const value = strategyHighWaterMarks.get(receiver);
  if (value === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return value;
}

class CountQueuingStrategy {
  constructor(init: unknown) {
    strategyHighWaterMarks.set(this, readHighWaterMark(init, "CountQueuingStrategy"));
  }
}

class ByteLengthQueuingStrategy {
  constructor(init: unknown) {
    strategyHighWaterMarks.set(this, readHighWaterMark(init, "ByteLengthQueuingStrategy"));
  }
}

function installQueuingStrategies(target: Record<PropertyKey, unknown>): void {
  defineStrategyPrototype(CountQueuingStrategy, "CountQueuingStrategy", COUNT_SIZE);
  defineStrategyPrototype(ByteLengthQueuingStrategy, "ByteLengthQueuingStrategy", BYTE_LENGTH_SIZE);
  target.CountQueuingStrategy = CountQueuingStrategy;
  target.ByteLengthQueuingStrategy = ByteLengthQueuingStrategy;
}

function defineStrategyPrototype(
  ctor: typeof CountQueuingStrategy | typeof ByteLengthQueuingStrategy,
  name: string,
  size: Function,
): void {
  const prototype: object = ctor.prototype;
  Object.defineProperty(prototype, "highWaterMark", {
    configurable: true,
    enumerable: true,
    get(this: object): number {
      return highWaterMarkOf(this);
    },
  });
  Object.defineProperty(prototype, "size", {
    configurable: true,
    enumerable: true,
    get(this: object): Function {
      highWaterMarkOf(this);
      return size;
    },
  });
  Object.defineProperty(prototype, Symbol.toStringTag, { configurable: true, value: name });
}
