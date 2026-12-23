// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Streams API conformance shims: strategy conversion, Infinity highWaterMark, ReadableStream.from,
// the async iterator prototype and WebIDL lengths, all while every constructed stream stays a
// native workerd stream. The page-script module loads through vi.importActual because engine's
// tsconfig does not type-check it.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface StreamsCompatModule {
  installStreamsCompat(target: Record<PropertyKey, unknown>): void;
}

interface StrategyInstance {
  readonly highWaterMark: number;
  size(...args: unknown[]): unknown;
}

interface StrategyConstructor {
  new (init: unknown): StrategyInstance;
  readonly prototype: object;
  readonly length: number;
  readonly name: string;
}

const STREAM_GLOBALS = [
  "ReadableStream",
  "ReadableStreamDefaultReader",
  "ReadableStreamBYOBReader",
  "ReadableStreamDefaultController",
  "ReadableByteStreamController",
  "ReadableStreamBYOBRequest",
  "WritableStream",
  "WritableStreamDefaultWriter",
  "WritableStreamDefaultController",
  "TransformStream",
  "TransformStreamDefaultController",
  "CountQueuingStrategy",
  "ByteLengthQueuingStrategy",
] as const;

// Captured before the shim installs: the negative controls compare against the native classes.
const NativeReadableStream = ReadableStream;
const NativeWritableStream = WritableStream;
const NativeTransformStream = TransformStream;

const scope: Record<PropertyKey, unknown> = Object.create(null);
let installStreamsCompat: StreamsCompatModule["installStreamsCompat"];
let ReadableStreamShim: typeof ReadableStream;
let WritableStreamShim: typeof WritableStream;
let TransformStreamShim: typeof TransformStream;
let CountQueuingStrategyShim: StrategyConstructor;
let ByteLengthQueuingStrategyShim: StrategyConstructor;

beforeAll(async () => {
  const module = (await vi.importActual(
    "../../page-script/src/streams-compat.ts",
  )) as StreamsCompatModule;
  installStreamsCompat = module.installStreamsCompat;
  for (const name of STREAM_GLOBALS) scope[name] = Reflect.get(globalThis, name);
  installStreamsCompat(scope);
  ReadableStreamShim = scope.ReadableStream as typeof ReadableStream;
  WritableStreamShim = scope.WritableStream as typeof WritableStream;
  TransformStreamShim = scope.TransformStream as typeof TransformStream;
  CountQueuingStrategyShim = scope.CountQueuingStrategy as StrategyConstructor;
  ByteLengthQueuingStrategyShim = scope.ByteLengthQueuingStrategy as StrategyConstructor;
});

function thrown(fn: () => unknown): unknown {
  try {
    fn();
  } catch (error) {
    return error;
  }
  return undefined;
}

// Reflect.construct keeps the shims' own argument checks under test; `new` would narrow them.
function constructReadable(source?: unknown, strategy?: unknown): ReadableStream {
  return Reflect.construct(ReadableStreamShim, [source, strategy]) as ReadableStream;
}

function constructWritable(sink?: unknown, strategy?: unknown): WritableStream {
  return Reflect.construct(WritableStreamShim, [sink, strategy]) as WritableStream;
}

function constructTransform(
  transformer?: unknown,
  writableStrategy?: unknown,
  readableStrategy?: unknown,
): TransformStream {
  return Reflect.construct(TransformStreamShim, [
    transformer,
    writableStrategy,
    readableStrategy,
  ]) as TransformStream;
}

function valuesIterator(stream: ReadableStream): object {
  return Reflect.apply(Reflect.get(stream, "values"), stream, []) as object;
}

function readableFrom(value: unknown): ReadableStream {
  return Reflect.apply(Reflect.get(ReadableStreamShim, "from"), ReadableStreamShim, [
    value,
  ]) as ReadableStream;
}

describe("queuing strategies", () => {
  it("requires a highWaterMark and reports the WebIDL constructor length", () => {
    for (const ctor of [CountQueuingStrategyShim, ByteLengthQueuingStrategyShim]) {
      expect(ctor.length).toBe(1);
      expect(thrown(() => Reflect.construct(ctor, []))).toBeInstanceOf(TypeError);
      expect(thrown(() => Reflect.construct(ctor, [null]))).toBeInstanceOf(TypeError);
      expect(thrown(() => Reflect.construct(ctor, [true]))).toBeInstanceOf(TypeError);
      expect(thrown(() => Reflect.construct(ctor, [5]))).toBeInstanceOf(TypeError);
      expect(thrown(() => Reflect.construct(ctor, [{}]))).toBeInstanceOf(TypeError);

      const error = new Error("wow");
      const throwing = {
        get highWaterMark(): number {
          throw error;
        },
      };
      expect(thrown(() => Reflect.construct(ctor, [throwing]))).toBe(error);
      expect(new ctor({ highWaterMark: 4 }).highWaterMark).toBe(4);
    }
  });

  it("converts highWaterMark as an unrestricted double", () => {
    const conversions: ReadonlyArray<readonly [unknown, number]> = [
      [-Infinity, -Infinity],
      [-5, -5],
      [false, 0],
      [true, 1],
      [NaN, NaN],
      ["foo", NaN],
      ["0", 0],
      [{}, NaN],
      [() => {}, NaN],
    ];
    for (const ctor of [CountQueuingStrategyShim, ByteLengthQueuingStrategyShim]) {
      for (const [input, expected] of conversions) {
        expect(new ctor({ highWaterMark: input }).highWaterMark).toBe(expected);
      }
    }
  });

  it("shares one non-constructible size function per class", () => {
    for (const [ctor, length] of [
      [CountQueuingStrategyShim, 0],
      [ByteLengthQueuingStrategyShim, 1],
    ] as const) {
      const first = new ctor({ highWaterMark: 5 }).size;
      const second = new ctor({ highWaterMark: 10 }).size;
      expect(first).toBe(second);
      expect(first.name).toBe("size");
      expect(first.length).toBe(length);
      expect("prototype" in first).toBe(false);
      expect(thrown(() => Reflect.construct(first, [{ byteLength: 1024 }]))).toBeInstanceOf(
        TypeError,
      );
    }
  });

  it("validates ByteLengthQueuingStrategy.size chunks", () => {
    const size = new ByteLengthQueuingStrategyShim({ highWaterMark: 5 }).size;
    expect(thrown(() => Reflect.apply(size, undefined, []))).toBeInstanceOf(TypeError);
    expect(thrown(() => Reflect.apply(size, undefined, [null]))).toBeInstanceOf(TypeError);
    expect(Reflect.apply(size, undefined, ["potato"])).toBeUndefined();
    expect(Reflect.apply(size, undefined, [{}])).toBeUndefined();
    expect(Reflect.apply(size, undefined, [{ byteLength: 1024 }])).toBe(1024);

    const error = new Error("wow");
    const throwingChunk = {
      get byteLength(): number {
        throw error;
      },
    };
    expect(thrown(() => Reflect.apply(size, undefined, [throwingChunk]))).toBe(error);
  });

  it("returns 1 from CountQueuingStrategy.size for any chunk", () => {
    const size = new CountQueuingStrategyShim({ highWaterMark: 5 }).size;
    const throwingChunk = {
      get byteLength(): number {
        throw new Error("wow");
      },
    };
    for (const chunk of [undefined, null, "potato", {}, { byteLength: 1024 }, throwingChunk]) {
      expect(Reflect.apply(size, undefined, [chunk])).toBe(1);
    }
  });

  it("keeps subclass overrides working", () => {
    class SubClass extends CountQueuingStrategyShim {
      override size(): number {
        return 2;
      }
    }
    const strategy = new SubClass({ highWaterMark: 77 });
    expect(strategy.constructor.name).toBe("SubClass");
    expect(strategy.highWaterMark).toBe(77);
    expect(strategy.size()).toBe(2);
  });
});

describe("highWaterMark limits", () => {
  it("accepts Infinity on readable, writable and transform streams", async () => {
    expect(constructReadable({}, { highWaterMark: Infinity })).toBeInstanceOf(NativeReadableStream);
    expect(constructWritable({}, { highWaterMark: Infinity })).toBeInstanceOf(NativeWritableStream);

    let readableSeen: number | null = null;
    constructReadable(
      {
        start(controller: ReadableStreamDefaultController) {
          readableSeen = controller.desiredSize;
        },
      },
      { highWaterMark: Infinity },
    );
    expect(readableSeen).toBe(Infinity);

    let transformSeen: number | null = null;
    constructTransform(
      {
        start(controller: TransformStreamDefaultController) {
          transformSeen = controller.desiredSize;
        },
      },
      undefined,
      { highWaterMark: Infinity },
    );
    expect(transformSeen).toBe(Infinity);

    const transform = new TransformStreamShim(
      {
        transform(chunk: unknown, controller: TransformStreamDefaultController) {
          controller.enqueue(chunk);
        },
      },
      undefined,
      { highWaterMark: Infinity },
    );
    const writer = transform.writable.getWriter();
    await writer.write("a");
    const read = await transform.readable.getReader().read();
    expect(read.value).toBe("a");
  });

  it("reports Infinity desiredSize for an infinite writable stream", async () => {
    const stream = constructWritable({}, { highWaterMark: Infinity, size: () => 0 });
    const writer = stream.getWriter();
    expect(writer.desiredSize).toBe(Infinity);
    await writer.close();
    expect(writer.desiredSize).toBe(0);
  });

  it("keeps a finite highWaterMark intact", () => {
    let readableSize: number | null = null;
    constructReadable(
      {
        start(controller: ReadableStreamDefaultController) {
          readableSize = controller.desiredSize;
        },
      },
      { highWaterMark: 5 },
    );
    expect(readableSize).toBe(5);
    expect(constructWritable({}, { highWaterMark: 5 }).getWriter().desiredSize).toBe(5);
  });

  it("rejects negative and non-numeric highWaterMark with RangeError", () => {
    for (const highWaterMark of [-1, -Infinity, NaN, "foo", {}]) {
      expect(thrown(() => constructReadable({}, { highWaterMark }))).toBeInstanceOf(RangeError);
      expect(thrown(() => constructWritable({}, { highWaterMark }))).toBeInstanceOf(RangeError);
      expect(thrown(() => constructTransform(undefined, { highWaterMark }))).toBeInstanceOf(
        RangeError,
      );
      expect(
        thrown(() => constructTransform(undefined, undefined, { highWaterMark })),
      ).toBeInstanceOf(RangeError);
    }
  });

  it("rejects an invalid size before an invalid highWaterMark", () => {
    const error = thrown(() =>
      constructReadable({}, { size: "not a function", highWaterMark: NaN }),
    );
    expect(error).toBeInstanceOf(TypeError);
    expect(
      thrown(() => constructWritable({}, { size: "not a function", highWaterMark: NaN })),
    ).toBeInstanceOf(TypeError);
  });

  it("errors the stream when size returns an invalid number", async () => {
    for (const size of [NaN, -1, Infinity, -Infinity]) {
      const readable = constructReadable(
        {
          start(controller: ReadableStreamDefaultController) {
            controller.enqueue("hi");
          },
        },
        { size: () => size, highWaterMark: 5 },
      );
      const reader = readable.getReader();
      await expect(reader.closed).rejects.toBeInstanceOf(RangeError);
      await expect(reader.read()).rejects.toBeInstanceOf(RangeError);

      const writable = constructWritable({}, { size: () => size, highWaterMark: 5 });
      await expect(writable.getWriter().write("a")).rejects.toBeInstanceOf(RangeError);
    }
  });
});

describe("constructor argument conversion", () => {
  it("converts the strategy before reading the underlying source", () => {
    const sourceError = new Error("source");
    const strategyError = new Error("strategy");
    const source = {
      get start(): never {
        throw sourceError;
      },
    };
    const strategy = {
      highWaterMark: 0,
      get size(): never {
        throw strategyError;
      },
    };
    expect(thrown(() => constructReadable(source, strategy))).toBe(strategyError);
  });

  it("converts the strategy before reading the underlying sink", () => {
    const sinkError = new Error("sink");
    const strategyError = new Error("strategy");
    const sink = {
      get start(): never {
        throw sinkError;
      },
    };
    const strategy = {
      highWaterMark: 0,
      get size(): never {
        throw strategyError;
      },
    };
    expect(thrown(() => constructWritable(sink, strategy))).toBe(strategyError);
  });

  it("rejects a WritableStream type member with RangeError", () => {
    expect(thrown(() => constructWritable({ type: "bytes" }))).toBeInstanceOf(RangeError);
  });

  it("rejects readableType and writableType on a transformer", () => {
    expect(thrown(() => constructTransform({ readableType: "bytes" }))).toBeInstanceOf(RangeError);
    expect(thrown(() => constructTransform({ writableType: "bytes" }))).toBeInstanceOf(RangeError);
  });

  it("rejects a size strategy on a byte source", () => {
    const error = thrown(() =>
      constructReadable({ type: "bytes" }, { size: () => 1, highWaterMark: 1 }),
    );
    expect(error).toBeInstanceOf(TypeError);
  });
});

describe("ReadableStream.from", () => {
  it("rejects primitives and non-iterables with TypeError", () => {
    for (const value of [
      null,
      undefined,
      0,
      NaN,
      true,
      Symbol("x"),
      "ab",
      {},
      Object.create(null),
    ]) {
      expect(thrown(() => readableFrom(value))).toBeInstanceOf(TypeError);
    }
  });

  it("accepts iterables and async iterables", async () => {
    function* syncGenerator(): Generator<string> {
      yield "a";
      yield "b";
    }
    async function* asyncGenerator(): AsyncGenerator<string> {
      yield "a";
      yield "b";
    }
    const iterables = [
      ["a", "b"],
      new Set(["a", "b"]),
      syncGenerator(),
      asyncGenerator(),
      constructReadable({
        start(controller: ReadableStreamDefaultController) {
          controller.enqueue("a");
          controller.enqueue("b");
          controller.close();
        },
      }),
    ];
    for (const iterable of iterables) {
      const stream = readableFrom(iterable);
      expect(stream).toBeInstanceOf(NativeReadableStream);
      const reader = stream.getReader();
      expect(await reader.read()).toEqual({ value: "a", done: false });
      expect(await reader.read()).toEqual({ value: "b", done: false });
      expect((await reader.read()).done).toBe(true);
      await reader.closed;
    }
  });
});

describe("async iterator and WebIDL lengths", () => {
  it("exposes only next and return on the iterator prototype", () => {
    const iterator = valuesIterator(new ReadableStreamShim());
    const prototype = Object.getPrototypeOf(iterator) as object;
    expect(Object.getOwnPropertyNames(prototype).sort()).toEqual(["next", "return"]);

    const next = Reflect.get(prototype, "next");
    const returned = Reflect.get(prototype, "return");
    expect(next.length).toBe(0);
    expect(returned.length).toBe(1);
    expect(Reflect.get(iterator, "throw")).toBeUndefined();
    for (const method of [next, returned]) {
      const descriptor = Object.getOwnPropertyDescriptor(
        prototype,
        method === next ? "next" : "return",
      );
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.writable).toBe(true);
    }
  });

  it("reports the WebIDL lengths", () => {
    expect(ReadableStreamShim.length).toBe(0);
    expect(Reflect.get(ReadableStreamShim, "from").length).toBe(1);
    expect(ReadableStreamShim.prototype.pipeTo.length).toBe(1);
    expect(ReadableStreamShim.prototype.pipeThrough.length).toBe(1);
    expect(ReadableStreamDefaultReader.length).toBe(1);
    expect(ReadableStreamBYOBReader.length).toBe(1);
    expect(WritableStreamDefaultWriter.length).toBe(1);
    expect(ReadableStreamBYOBReader.prototype.read.length).toBe(1);
    expect(ReadableByteStreamController.prototype.enqueue.length).toBe(1);
    expect(ReadableStreamBYOBRequest.prototype.respond.length).toBe(1);
    expect(ReadableStreamBYOBRequest.prototype.respondWithNewView.length).toBe(1);
  });
});

describe("native stream preservation", () => {
  it("keeps constructed streams native and usable by Response", async () => {
    const stream = new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue(new Uint8Array([65]));
        controller.close();
      },
    });
    expect(stream).toBeInstanceOf(NativeReadableStream);
    expect(stream.constructor).toBe(ReadableStreamShim);
    expect(await new Response(stream).text()).toBe("A");

    expect(new WritableStreamShim()).toBeInstanceOf(NativeWritableStream);
    expect(new TransformStreamShim()).toBeInstanceOf(NativeTransformStream);

    // A subclass only changes newTarget, so its prototype must still chain to the native one.
    function SubStream(): void {}
    SubStream.prototype = Object.create(ReadableStreamShim.prototype) as object;
    const sub = Reflect.construct(ReadableStreamShim, [], SubStream);
    expect(sub).toBeInstanceOf(NativeReadableStream);
    expect(Object.getPrototypeOf(sub)).toBe(SubStream.prototype);
  });

  it("keeps byte streams and BYOB readers native", async () => {
    const stream = constructReadable({
      type: "bytes",
      start(controller: ReadableByteStreamController) {
        controller.enqueue(new Uint8Array([1, 2]));
        controller.close();
      },
    });
    expect(stream).toBeInstanceOf(NativeReadableStream);
    const reader = stream.getReader({ mode: "byob" });
    const read = await reader.read(new Uint8Array(4));
    expect(Array.from(read.value ?? [])).toEqual([1, 2]);
  });

  it("keeps pipeTo, pipeThrough, tee and for await working", async () => {
    const written: unknown[] = [];
    await new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue("x");
        controller.close();
      },
    }).pipeTo(
      new WritableStreamShim({
        write(chunk: unknown) {
          written.push(chunk);
        },
      }),
    );
    expect(written).toEqual(["x"]);

    const piped = new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue("y");
        controller.close();
      },
    }).pipeThrough(
      new TransformStreamShim({
        transform(chunk: unknown, controller: TransformStreamDefaultController) {
          controller.enqueue(chunk);
        },
      }),
    );
    expect((await piped.getReader().read()).value).toBe("y");

    const [first, second] = new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue(1);
        controller.enqueue(2);
        controller.close();
      },
    }).tee();
    expect((await first.getReader().read()).value).toBe(1);
    expect((await second.getReader().read()).value).toBe(1);

    const chunks: unknown[] = [];
    for await (const chunk of new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue("z");
        controller.close();
      },
    })) {
      chunks.push(chunk);
    }
    expect(chunks).toEqual(["z"]);
  });

  it("is idempotent per target", async () => {
    const shim = scope.ReadableStream;
    installStreamsCompat(scope);
    expect(scope.ReadableStream).toBe(shim);
    const stream = new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue(new Uint8Array([66]));
        controller.close();
      },
    });
    expect(stream).toBeInstanceOf(NativeReadableStream);
    expect(await new Response(stream).text()).toBe("B");
  });
});
