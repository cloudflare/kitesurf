// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wraps native CompressionStream and DecompressionStream with spec-compliant WebIDL shape,
// BufferSource chunk validation, and trailing-bytes prefix recovery across page and worker realms.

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

type PrefixProbeResult =
  | { readonly status: "ok"; readonly output: Uint8Array }
  | { readonly status: "trailing" | "incomplete" };

const NativeUint8Array = Uint8Array;
const NativeArrayBuffer = ArrayBuffer;
const isArrayBufferView = ArrayBuffer.isView;
const NativeSharedArrayBuffer = typeof SharedArrayBuffer === "function" ? SharedArrayBuffer : null;

const MAX_REPLAY_BYTES = 8 * 1024 * 1024;
const TRAILING_BYTES_RE = /trailing bytes/i;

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

function concatByteChunks(chunks: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.byteLength;
  const combined = new NativeUint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return combined;
}

async function probeDecompressPrefix(
  NativeDecompression: NativeCodecConstructor,
  format: string,
  bytes: Uint8Array,
): Promise<PrefixProbeResult> {
  const probe = new NativeDecompression(format);
  const writer = probe.writable.getWriter();
  const reader = probe.readable.getReader();
  const out: Uint8Array[] = [];
  const readPromise = (async () => {
    let step = await reader.read();
    while (!step.done) {
      if (step.value && step.value.byteLength > 0) out.push(step.value);
      step = await reader.read();
    }
  })();
  const writePromise = (async () => {
    await writer.write(bytes);
    await writer.close();
  })();
  try {
    await Promise.all([writePromise, readPromise]);
    return { status: "ok", output: concatByteChunks(out) };
  } catch (err) {
    await readPromise.catch(() => {});
    await writePromise.catch(() => {});
    const message = err instanceof Error ? err.message : String(err);
    return { status: TRAILING_BYTES_RE.test(message) ? "trailing" : "incomplete" };
  }
}

// Finds the exact end of the compressed stream before trailing bytes so the decoded prefix can be
// enqueued before propagating the trailing-bytes TypeError per the Compression Standard.
async function recoverPrefixOutput(
  NativeDecompression: NativeCodecConstructor,
  format: string,
  recordedChunks: readonly Uint8Array[],
): Promise<Uint8Array | null> {
  const combined = concatByteChunks(recordedChunks);
  if (combined.byteLength < 2) return null;
  let lo = 1;
  let hi = combined.byteLength - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const probe = await probeDecompressPrefix(
      NativeDecompression,
      format,
      combined.subarray(0, mid),
    );
    if (probe.status === "ok") return probe.output;
    if (probe.status === "trailing") {
      hi = mid - 1;
    } else {
      lo = mid + 1;
    }
  }
  return null;
}

function createWrappedCodecStream(
  NativeTransformStream: NativeTransformStreamCtor,
  NativeCodec: NativeCodecConstructor,
  format: string,
  handleTrailingBytes: boolean,
  bridgeBufferBytes?: BufferBridge,
): TransformStream<unknown, Uint8Array> {
  const inner = new NativeCodec(format);
  let innerWriter: WritableStreamDefaultWriter<Uint8Array> | null = null;
  let innerReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  let pumpPromise: Promise<void> | null = null;
  let pumpError: unknown = null;
  let hasPumpError = false;
  let emittedBytes = 0;
  let recordedChunks: Uint8Array[] | null = handleTrailingBytes ? [] : null;
  let recordedBytes = 0;

  const ensurePump = (controller: StreamController): WritableStreamDefaultWriter<Uint8Array> => {
    if (innerWriter !== null) return innerWriter;
    const writer = inner.writable.getWriter();
    const reader = inner.readable.getReader();
    innerWriter = writer;
    innerReader = reader;
    pumpPromise = (async () => {
      try {
        let step = await reader.read();
        while (!step.done) {
          if (step.value && step.value.byteLength > 0) {
            emittedBytes += step.value.byteLength;
            controller.enqueue(step.value);
          }
          step = await reader.read();
        }
      } catch (err) {
        hasPumpError = true;
        pumpError = err;
      }
    })();
    return writer;
  };

  const maybeEnqueueTrailingPrefix = async (
    err: unknown,
    controller: StreamController,
  ): Promise<void> => {
    const chunks = recordedChunks;
    recordedChunks = null;
    if (!handleTrailingBytes || chunks === null) return;
    if (!(err instanceof TypeError) || !TRAILING_BYTES_RE.test(err.message)) return;
    const recovered = await recoverPrefixOutput(NativeCodec, format, chunks);
    if (recovered !== null && recovered.byteLength > emittedBytes) {
      controller.enqueue(recovered.subarray(emittedBytes));
      emittedBytes = recovered.byteLength;
    }
  };

  const recordInputChunk = (bytes: Uint8Array): void => {
    if (recordedChunks === null) return;
    if (recordedBytes + bytes.byteLength <= MAX_REPLAY_BYTES) {
      recordedChunks.push(bytes);
      recordedBytes += bytes.byteLength;
    } else {
      recordedChunks = null;
    }
  };

  const cleanup = (reason?: unknown): void => {
    recordedChunks = null;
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
      if (hasPumpError) {
        await maybeEnqueueTrailingPrefix(pumpError, controller);
        throw pumpError;
      }
      recordInputChunk(bytes);
      const writer = ensurePump(controller);
      try {
        await writer.write(bytes);
      } catch (err) {
        await pumpPromise?.catch(() => {});
        const finalErr = err instanceof TypeError ? err : hasPumpError ? pumpError : err;
        await maybeEnqueueTrailingPrefix(finalErr, controller);
        throw finalErr;
      }
      if (hasPumpError) {
        await pumpPromise?.catch(() => {});
        await maybeEnqueueTrailingPrefix(pumpError, controller);
        throw pumpError;
      }
    },
    async flush(controller: StreamController): Promise<void> {
      const writer = ensurePump(controller);
      try {
        await writer.close();
        await pumpPromise;
      } catch (err) {
        await pumpPromise?.catch(() => {});
        const finalErr = err instanceof TypeError ? err : hasPumpError ? pumpError : err;
        await maybeEnqueueTrailingPrefix(finalErr, controller);
        throw finalErr;
      }
      if (hasPumpError) {
        await maybeEnqueueTrailingPrefix(pumpError, controller);
        throw pumpError;
      }
      recordedChunks = null;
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
    get readable(): ReadableStream<Uint8Array> {
      const stream = typeof this === "object" && this !== null ? streams.get(this) : undefined;
      if (!stream) throw new TypeError("Illegal invocation");
      return stream.readable;
    },
    get writable(): WritableStream<unknown> {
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
  const rawTransformStream = getNativeTransformCtor(target);
  const rawCompressionStream = getNativeCodecCtor(target, "CompressionStream");
  const rawDecompressionStream = getNativeCodecCtor(target, "DecompressionStream");
  if (!rawTransformStream || !rawCompressionStream || !rawDecompressionStream) return;
  if (installedConstructors.has(rawCompressionStream)) return;
  const NativeTransformStream: NativeTransformStreamCtor = rawTransformStream;
  const NativeCompressionStream: NativeCodecConstructor = rawCompressionStream;
  const NativeDecompressionStream: NativeCodecConstructor = rawDecompressionStream;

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
          false,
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
          true,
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
