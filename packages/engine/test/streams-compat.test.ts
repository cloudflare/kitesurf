// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Streams highWaterMark translation and desiredSize reporting on workerd's native streams.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface StreamsCompatModule {
  installStreamsCompat(target: Record<PropertyKey, unknown>): void;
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
] as const;

const NativeReadableStream = ReadableStream;
const NativeWritableStream = WritableStream;
const NativeTransformStream = TransformStream;

const scope: Record<PropertyKey, unknown> = Object.create(null);
let installStreamsCompat: StreamsCompatModule["installStreamsCompat"];
let ReadableStreamShim: typeof ReadableStream;
let WritableStreamShim: typeof WritableStream;
let TransformStreamShim: typeof TransformStream;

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
});

function thrown(fn: () => unknown): unknown {
  try {
    fn();
  } catch (error) {
    return error;
  }
  return undefined;
}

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

describe("highWaterMark limits", () => {
  it("accepts Infinity and fractional highWaterMark on native streams", async () => {
    expect(constructReadable({}, { highWaterMark: Infinity })).toBeInstanceOf(NativeReadableStream);
    expect(constructWritable({}, { highWaterMark: 0.5 })).toBeInstanceOf(NativeWritableStream);
    expect(constructTransform({}, undefined, { highWaterMark: Infinity })).toBeInstanceOf(
      NativeTransformStream,
    );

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
    expect((await transform.readable.getReader().read()).value).toBe("a");

    const writable = constructWritable({}, { highWaterMark: Infinity, size: () => 0 });
    const infiniteWriter = writable.getWriter();
    expect(infiniteWriter.desiredSize).toBe(Infinity);
    await infiniteWriter.close();
    expect(infiniteWriter.desiredSize).toBe(0);
  });

  it("keeps finite highWaterMark and rejects invalid values", () => {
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

  it("validates size before highWaterMark", () => {
    const strategyError = new Error("strategy");
    const strategy = {
      highWaterMark: NaN,
      get size(): number {
        throw strategyError;
      },
    };
    expect(thrown(() => constructReadable({}, strategy))).toBe(strategyError);
    expect(thrown(() => constructWritable({}, strategy))).toBe(strategyError);
    expect(
      thrown(() => constructReadable({}, { size: "not a function", highWaterMark: NaN })),
    ).toBeInstanceOf(TypeError);
  });
});

describe("native stream preservation", () => {
  it("keeps native instances and prototypes usable and installs idempotently", async () => {
    const stream = new ReadableStreamShim({
      start(controller: ReadableStreamDefaultController) {
        controller.enqueue(new Uint8Array([65]));
        controller.close();
      },
    });
    expect(stream).toBeInstanceOf(NativeReadableStream);
    expect(stream.constructor).toBe(ReadableStreamShim);
    expect(await new Response(stream).text()).toBe("A");
    const shim = scope.ReadableStream;
    installStreamsCompat(scope);
    expect(scope.ReadableStream).toBe(shim);
  });
});
