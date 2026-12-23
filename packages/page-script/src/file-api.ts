// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// File API shims shared by Window (page-script) and DedicatedWorker (worker-script).

import { getBlobMimeType, normalizeBlobType, setBlobMimeType } from "./mime-type.ts";
import { ksGlobal, ksGlobalByKey } from "./state.ts";

type BlobPartValue = Blob | ArrayBuffer | ArrayBufferView | string;

interface ParsedBlobOptions {
  endings: "transparent" | "native";
  type: string;
}

interface ParsedFileOptions extends ParsedBlobOptions {
  lastModified?: number;
}

const NativeTextDecoder = ksGlobal.TextDecoder;

function isObjectLike(value: unknown): value is object {
  return value !== null && (typeof value === "object" || typeof value === "function");
}

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// WebIDL USVString: replace lone UTF-16 surrogates with U+FFFD while preserving valid pairs.
function toUsvString(input: string): string {
  const len = input.length;
  let result = "";
  let sliceStart = 0;
  for (let i = 0; i < len; i++) {
    const code = input.charCodeAt(i);
    if (code < 0xd800 || code > 0xdfff) continue;
    if (code <= 0xdbff && i + 1 < len) {
      const next = input.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        i++;
        continue;
      }
    }
    result += input.slice(sliceStart, i) + "\ufffd";
    sliceStart = i + 1;
  }
  return sliceStart === 0 ? input : result + input.slice(sliceStart);
}

function toNumberChecked(value: unknown): number {
  if (typeof value === "symbol" || typeof value === "bigint") {
    throw new TypeError("Cannot convert value to a number");
  }
  return Number(value);
}

// WebIDL `long long` conversion (truncate toward zero, NaN/Infinity -> 0, wrap mod 2^64).
function toWebIdlLongLong(value: unknown): number {
  const num = toNumberChecked(value);
  if (!Number.isFinite(num) || num === 0) return 0;
  const truncated = Math.trunc(num);
  if (truncated >= -Number.MAX_SAFE_INTEGER && truncated <= Number.MAX_SAFE_INTEGER) {
    return truncated === 0 ? 0 : truncated;
  }
  return Number(BigInt.asIntN(64, BigInt(truncated)));
}

// WebIDL `[Clamp] long long` conversion (round ties to even, clamp extremes).
function clampLongLong(value: unknown): number {
  const num = toNumberChecked(value);
  if (Number.isNaN(num)) return 0;
  if (num <= -Number.MAX_SAFE_INTEGER) return -Number.MAX_SAFE_INTEGER;
  if (num >= Number.MAX_SAFE_INTEGER) return Number.MAX_SAFE_INTEGER;
  const floor = Math.floor(num);
  const diff = num - floor;
  if (diff < 0.5) return floor === 0 ? 0 : floor;
  if (diff > 0.5) return floor + 1 === 0 ? 0 : floor + 1;
  const rounded = floor % 2 === 0 ? floor : floor + 1;
  return rounded === 0 ? 0 : rounded;
}

function convertBlobPart(item: unknown, nativeBlob: typeof Blob): BlobPartValue {
  if (item instanceof nativeBlob) return item;
  if (item instanceof ArrayBuffer) {
    return item.detached ? new Uint8Array(0) : item;
  }
  if (ArrayBuffer.isView(item)) {
    if (item.buffer instanceof ArrayBuffer && item.buffer.detached) {
      return new Uint8Array(0);
    }
    return item;
  }
  return toUsvString(toDomString(item));
}

// WebIDL `sequence<BlobPart>`: iterate via @@iterator and convert each element before advancing.
function convertBlobParts(
  input: unknown,
  ctorName: string,
  nativeBlob: typeof Blob,
): BlobPartValue[] {
  if (!isObjectLike(input)) {
    throw new TypeError(
      `Failed to construct '${ctorName}': The provided value cannot be converted to a sequence.`,
    );
  }
  const iterMethod: unknown = Reflect.get(input, Symbol.iterator, input);
  if (typeof iterMethod !== "function") {
    throw new TypeError(
      `Failed to construct '${ctorName}': The object must have a callable @@iterator property.`,
    );
  }
  const iterator: unknown = Reflect.apply(iterMethod, input, []);
  if (!isObjectLike(iterator)) {
    throw new TypeError(`Failed to construct '${ctorName}': Iterator is not an object.`);
  }
  const nextMethod: unknown = Reflect.get(iterator, "next", iterator);
  if (typeof nextMethod !== "function") {
    throw new TypeError(
      `Failed to construct '${ctorName}': Iterator has no callable next method.`,
    );
  }
  const parts: BlobPartValue[] = [];
  let done = false;
  while (!done) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (!isObjectLike(step)) {
      throw new TypeError(
        `Failed to construct '${ctorName}': Iterator result is not an object.`,
      );
    }
    done = Boolean(Reflect.get(step, "done", step));
    if (!done) {
      parts.push(convertBlobPart(Reflect.get(step, "value", step), nativeBlob));
    }
  }
  return parts;
}

function parseEndings(rawEndings: unknown, ctorName: string): "transparent" | "native" {
  if (rawEndings === undefined) return "transparent";
  const endings = toDomString(rawEndings);
  if (endings === "transparent" || endings === "native") return endings;
  throw new TypeError(
    `Failed to construct '${ctorName}': The provided value '${endings}' is not a valid enum value of type EndingType.`,
  );
}

function parseBlobOptions(options: unknown, ctorName: string): ParsedBlobOptions {
  if (options === undefined || options === null) {
    return { endings: "transparent", type: "" };
  }
  if (!isObjectLike(options)) {
    throw new TypeError(`Failed to construct '${ctorName}': parameter 2 is not an object.`);
  }
  // WebIDL dictionary members are read in lexicographic order: endings, then type.
  const endings = parseEndings(Reflect.get(options, "endings", options), ctorName);
  const rawType: unknown = Reflect.get(options, "type", options);
  const type = rawType === undefined ? "" : normalizeBlobType(toDomString(rawType));
  return { endings, type };
}

function parseFileOptions(options: unknown): ParsedFileOptions {
  if (options === undefined || options === null) {
    return { endings: "transparent", type: "" };
  }
  if (!isObjectLike(options)) {
    throw new TypeError("Failed to construct 'File': parameter 3 is not an object.");
  }
  // WebIDL dictionary members are read in lexicographic order: endings, lastModified, type.
  const endings = parseEndings(Reflect.get(options, "endings", options), "File");
  const rawLastModified: unknown = Reflect.get(options, "lastModified", options);
  const lastModified =
    rawLastModified === undefined ? undefined : toWebIdlLongLong(rawLastModified);
  const rawType: unknown = Reflect.get(options, "type", options);
  const type = rawType === undefined ? "" : normalizeBlobType(toDomString(rawType));
  if (lastModified !== undefined) {
    return { endings, lastModified, type };
  }
  return { endings, type };
}

function definePrototypeConstructor(prototype: object, ctor: object, interfaceName: string): void {
  try {
    Object.defineProperty(prototype, "constructor", {
      value: ctor,
      configurable: true,
      writable: true,
    });
  } catch (error) {
    console.warn("[kitesurf-blob] failed to set prototype constructor", {
      interfaceName,
      error,
    });
  }
}

export function installBlobShim(): void {
  const nativeBlob = ksGlobal.Blob;
  if (typeof nativeBlob !== "function") return;
  const nativeFile = ksGlobal.File;

  for (const ctor of [nativeBlob, nativeFile]) {
    if (typeof ctor !== "function") continue;
    const descriptor = Object.getOwnPropertyDescriptor(ctor.prototype, "type");
    const getType = descriptor?.get;
    if (getType && descriptor?.configurable) {
      Object.defineProperty(ctor.prototype, "type", {
        ...descriptor,
        get(this: object): string {
          const mimeType = getBlobMimeType(this);
          if (mimeType !== undefined) return mimeType;
          return normalizeBlobType(String(Reflect.apply(getType, this, [])));
        },
      });
    }
  }

  const nativeSlice = nativeBlob.prototype.slice;
  const sliceDescriptor = Object.getOwnPropertyDescriptor(nativeBlob.prototype, "slice");
  if (sliceDescriptor?.configurable && typeof nativeSlice === "function") {
    Object.defineProperty(nativeBlob.prototype, "slice", {
      ...sliceDescriptor,
      value: function slice(
        this: Blob,
        start: unknown = undefined,
        end: unknown = undefined,
        contentType: unknown = undefined,
      ): Blob {
        if (!(this instanceof nativeBlob)) {
          throw new TypeError("Illegal invocation");
        }
        const clampedStart = start === undefined ? undefined : clampLongLong(start);
        const clampedEnd = end === undefined ? undefined : clampLongLong(end);
        const normalizedType =
          contentType === undefined ? "" : normalizeBlobType(toDomString(contentType));
        const sliced: Blob = Reflect.apply(nativeSlice, this, [
          clampedStart,
          clampedEnd,
          normalizedType,
        ]);
        setBlobMimeType(sliced, normalizedType);
        return sliced;
      },
    });
  }

  const nativeArrayBuffer = nativeBlob.prototype.arrayBuffer;
  const textDescriptor = Object.getOwnPropertyDescriptor(nativeBlob.prototype, "text");
  if (textDescriptor?.configurable && typeof nativeArrayBuffer === "function") {
    Object.defineProperty(nativeBlob.prototype, "text", {
      ...textDescriptor,
      value: async function text(this: Blob): Promise<string> {
        const buffer: ArrayBuffer = await Reflect.apply(nativeArrayBuffer, this, []);
        return new NativeTextDecoder("utf-8").decode(buffer);
      },
    });
  }

  const blobProxy = new Proxy(nativeBlob, {
    construct(target, args, newTarget): Blob {
      const parts =
        args.length >= 1 && args[0] !== undefined
          ? convertBlobParts(args[0], "Blob", nativeBlob)
          : [];
      const options = parseBlobOptions(args[1], "Blob");
      const instance: Blob = Reflect.construct(target, [parts, options], newTarget);
      setBlobMimeType(instance, options.type);
      return instance;
    },
  });
  definePrototypeConstructor(nativeBlob.prototype, blobProxy, "Blob");
  ksGlobalByKey["Blob"] = blobProxy;

  if (typeof nativeFile === "function") {
    const fileProxy = new Proxy(nativeFile, {
      construct(target, args, newTarget): File {
        if (args.length < 2) {
          throw new TypeError(
            `Failed to construct 'File': 2 arguments required, but only ${args.length} present.`,
          );
        }
        const parts = convertBlobParts(args[0], "File", nativeBlob);
        const fileName = toUsvString(toDomString(args[1]));
        const options = parseFileOptions(args[2]);
        const instance: File = Reflect.construct(target, [parts, fileName, options], newTarget);
        setBlobMimeType(instance, options.type);
        return instance;
      },
    });
    definePrototypeConstructor(nativeFile.prototype, fileProxy, "File");
    ksGlobalByKey["File"] = fileProxy;
  }
}
