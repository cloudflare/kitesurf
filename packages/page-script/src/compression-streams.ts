// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wraps native CompressionStream and DecompressionStream with spec-compliant WebIDL shape
// and BufferSource chunk validation across page and dedicated-worker realms.

type BufferBridge = (value: unknown) => Uint8Array | undefined;

type NativeCodecStream = {
  readonly readable: ReadableStream<Uint8Array>;
  readonly writable: WritableStream<Uint8Array>;
};

type NativeCodecConstructor = new (format: string) => NativeCodecStream;

type StreamController = {
  enqueue(chunk: Uint8Array): void;
};

type CodecTransformer = {
  transform(chunk: unknown, controller: StreamController): Promise<void>;
  flush(controller: StreamController): Promise<void>;
  cancel(reason?: unknown): void;
};

type NativeTransformStreamCtor = new (
  transformer: CodecTransformer,
) => TransformStream<unknown, Uint8Array>;

const NativeUint8Array = Uint8Array;
const NativeArrayBuffer = ArrayBuffer;
const isArrayBufferView = ArrayBuffer.isView;
const NativeSharedArrayBuffer = typeof SharedArrayBuffer === "function" ? SharedArrayBuffer : null;

const installedConstructors = new WeakSet<object>();

function getNativeCodecCtor(target: object, name: string): NativeCodecConstructor | null {
  const value = Reflect.get(target, name);
  return typeof value === "function" ? (value as NativeCodecConstructor) : null;
}

function getNativeTransformCtor(target: object): NativeTransformStreamCtor | null {
  const value = Reflect.get(target, "TransformStream");
  return typeof value === "function" ? (value as NativeTransformStreamCtor) : null;
}

function toCompressionFormat(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// Validates WebIDL non-shared BufferSource and copies bytes synchronously so detaching the
// caller's buffer mid-stream cannot corrupt an in-flight transform.
function extractBufferSourceBytes(chunk: unknown, bridgeBufferBytes?: BufferBridge): Uint8Array {
  if (chunk instanceof NativeArrayBuffer) {
    if (chunk.byteLength === 0) return new NativeUint8Array(0);
    const copy = new NativeUint8Array(chunk.byteLength);
    copy.set(new NativeUint8Array(chunk));
    return copy;
  }
  if (isArrayBufferView(chunk)) {
    if (NativeSharedArrayBuffer !== null && chunk.buffer instanceof NativeSharedArrayBuffer) {
      throw new TypeError("The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
    }
    if (chunk.byteLength === 0) return new NativeUint8Array(0);
    const copy = new NativeUint8Array(chunk.byteLength);
    copy.set(new NativeUint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength));
    return copy;
  }
  if (bridgeBufferBytes && typeof chunk === "object" && chunk !== null) {
    const bridged = bridgeBufferBytes(chunk);
    if (bridged !== undefined) return bridged;
  }
  throw new TypeError("The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
}

function createWrappedCodecStream(
  NativeTransformStream: NativeTransformStreamCtor,
  NativeCodec: NativeCodecConstructor,
  format: string,
  bridgeBufferBytes?: BufferBridge,
): TransformStream<unknown, Uint8Array> {
  const inner = new NativeCodec(format);
  let innerWriter: WritableStreamDefaultWriter<Uint8Array> | null = null;
  let innerReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  let pumpPromise: Promise<void> | null = null;
  let pumpError: unknown = null;
  let hasPumpError = false;

  const ensurePump = (controller: StreamController): void => {
    if (pumpPromise !== null) return;
    const writer = inner.writable.getWriter();
    const reader = inner.readable.getReader();
    innerWriter = writer;
    innerReader = reader;
    pumpPromise = (async () => {
      try {
        let step = await reader.read();
        while (!step.done) {
          if (step.value && step.value.byteLength > 0) {
            controller.enqueue(step.value);
          }
          step = await reader.read();
        }
      } catch (err) {
        hasPumpError = true;
        pumpError = err;
      }
    })();
  };

  const cleanup = (reason?: unknown): void => {
    if (innerReader !== null) {
      innerReader.cancel(reason).catch(() => {});
    }
    if (innerWriter !== null) {
      innerWriter.abort(reason).catch(() => {});
    }
  };

  return new NativeTransformStream({
    async transform(chunk: unknown, controller: StreamController): Promise<void> {
      const bytes = extractBufferSourceBytes(chunk, bridgeBufferBytes);
      if (bytes.byteLength === 0) return;
      if (hasPumpError) throw pumpError;
      ensurePump(controller);
      try {
        await innerWriter!.write(bytes);
      } catch (err) {
        await pumpPromise?.catch(() => {});
        throw err instanceof TypeError ? err : hasPumpError ? pumpError : err;
      }
      if (hasPumpError) throw pumpError;
    },
    async flush(controller: StreamController): Promise<void> {
      ensurePump(controller);
      try {
        await innerWriter!.close();
        await pumpPromise;
      } catch (err) {
        await pumpPromise?.catch(() => {});
        throw err;
      }
      if (hasPumpError) throw pumpError;
    },
    cancel(reason?: unknown): void {
      cleanup(reason);
    },
  });
}

function installGenericTransformAccessors(
  ctor: { readonly prototype: object },
  name: string,
  streams: WeakMap<object, TransformStream<unknown, Uint8Array>>,
): void {
  Object.defineProperty(ctor, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(ctor.prototype, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const accessors = {
    get readable(this: unknown): ReadableStream<Uint8Array> {
      const stream = typeof this === "object" && this !== null ? streams.get(this) : undefined;
      if (!stream) throw new TypeError("Illegal invocation");
      return stream.readable;
    },
    get writable(this: unknown): WritableStream<unknown> {
      const stream = typeof this === "object" && this !== null ? streams.get(this) : undefined;
      if (!stream) throw new TypeError("Illegal invocation");
      return stream.writable;
    },
  };
  const readableGet = Object.getOwnPropertyDescriptor(accessors, "readable")?.get;
  if (readableGet) {
    Object.defineProperty(ctor.prototype, "readable", {
      get: readableGet,
      enumerable: true,
      configurable: true,
    });
  }
  const writableGet = Object.getOwnPropertyDescriptor(accessors, "writable")?.get;
  if (writableGet) {
    Object.defineProperty(ctor.prototype, "writable", {
      get: writableGet,
      enumerable: true,
      configurable: true,
    });
  }
}

export function installCompressionStreams(target: object, bridgeBufferBytes?: BufferBridge): void {
  const NativeTransformStream = getNativeTransformCtor(target);
  const NativeCompressionStream = getNativeCodecCtor(target, "CompressionStream");
  const NativeDecompressionStream = getNativeCodecCtor(target, "DecompressionStream");
  if (!NativeTransformStream || !NativeCompressionStream || !NativeDecompressionStream) return;
  if (installedConstructors.has(NativeCompressionStream)) return;

  const compressionStreams = new WeakMap<object, TransformStream<unknown, Uint8Array>>();
  const decompressionStreams = new WeakMap<object, TransformStream<unknown, Uint8Array>>();

  class KsCompressionStream {
    constructor(format: unknown) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'CompressionStream': 1 argument required, but only 0 present.",
        );
      }
      const fmt = toCompressionFormat(format);
      compressionStreams.set(
        this,
        createWrappedCodecStream(
          NativeTransformStream,
          NativeCompressionStream,
          fmt,
          bridgeBufferBytes,
        ),
      );
    }
  }

  class KsDecompressionStream {
    constructor(format: unknown) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'DecompressionStream': 1 argument required, but only 0 present.",
        );
      }
      const fmt = toCompressionFormat(format);
      decompressionStreams.set(
        this,
        createWrappedCodecStream(
          NativeTransformStream,
          NativeDecompressionStream,
          fmt,
          bridgeBufferBytes,
        ),
      );
    }
  }

  installGenericTransformAccessors(KsCompressionStream, "CompressionStream", compressionStreams);
  installGenericTransformAccessors(
    KsDecompressionStream,
    "DecompressionStream",
    decompressionStreams,
  );

  installedConstructors.add(KsCompressionStream);
  installedConstructors.add(KsDecompressionStream);

  Object.defineProperty(target, "CompressionStream", {
    value: KsCompressionStream,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(target, "DecompressionStream", {
    value: KsDecompressionStream,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}
