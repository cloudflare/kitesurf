// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ImageData construction and its WebIDL overload/pixel-format validation.

import type * as Idl from "./idl/types.generated.js";
import { domExc, isRecord, MAX_IMAGE_DATA_PIXELS, type Float16Pixels } from "./canvas2d-shared.js";

export const VALID_COLOR_SPACES: ReadonlySet<string> = new Set([
  "srgb",
  "srgb-linear",
  "display-p3",
  "display-p3-linear",
]);
const VALID_PIXEL_FORMATS: ReadonlySet<string> = new Set(["rgba-unorm8", "rgba-float16"]);

const SharedArrayBufferCtor: typeof SharedArrayBuffer | undefined =
  typeof SharedArrayBuffer === "function" ? SharedArrayBuffer : undefined;

// WebIDL `unsigned long`: plain ToUint32, so `'width'` is 0 and 2**31 stays
// 2**31; only BigInt and Symbol throw.
function toUint32(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("expected a number");
  }
  return Number(value) >>> 0;
}

function isSharedBuffer(value: unknown): boolean {
  return SharedArrayBufferCtor !== undefined && value instanceof SharedArrayBufferCtor;
}

interface ImageDataState {
  width: number;
  height: number;
  data: Uint8ClampedArray | Float16Pixels;
  colorSpace: Idl.PredefinedColorSpace;
  pixelFormat: Idl.ImageDataPixelFormat;
}

// ImageData has no usable constructor and its attributes are prototype
// getters, so the pixels live beside the instance. The bound accessors keep a
// page-replaced WeakMap.prototype.get from observing them.
const imageDataStates = new WeakMap<object, ImageDataState>();
const imageDataStatesGet = imageDataStates.get.bind(imageDataStates);
const imageDataStatesSet = imageDataStates.set.bind(imageDataStates);

function imageDataState(self: unknown): ImageDataState {
  const state = typeof self === "object" && self !== null ? imageDataStatesGet(self) : undefined;
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// Float16Array is not in the ES2022 lib, so the constructor is read from the
// global the runtime may or may not provide.
const rawFloat16Ctor: unknown = Reflect.get(globalThis, "Float16Array");
const Float16ArrayCtor =
  typeof rawFloat16Ctor === "function" ? (rawFloat16Ctor as new (length: number) => object) : null;

function isFloat16ArrayInstance(value: unknown): value is Float16Pixels {
  return Float16ArrayCtor !== null && value instanceof Float16ArrayCtor;
}

// Without Float16Array the pixels keep the 0..1 float component range in a
// Float32Array, which is the same shape every float16 reader accepts.
function allocateFloat16Pixels(length: number): Float16Pixels {
  if (Float16ArrayCtor) {
    try {
      const pixels: unknown = Reflect.construct(Float16ArrayCtor, [length]);
      return pixels as Float16Pixels;
    } catch {}
  }
  return new Float32Array(length);
}

function validateImageDataSettings(settings: unknown): {
  colorSpace: Idl.PredefinedColorSpace;
  pixelFormat: Idl.ImageDataPixelFormat | undefined;
} {
  if (settings === undefined || settings === null) {
    return { colorSpace: "srgb", pixelFormat: undefined };
  }
  if (typeof settings !== "object" && typeof settings !== "function") {
    throw new TypeError("ImageData settings must be an ImageDataSettings");
  }
  const read = (name: string, allowed: ReadonlySet<string>): string | undefined => {
    const raw = Reflect.get(settings, name);
    if (raw === undefined) return undefined;
    const value = String(raw);
    if (!allowed.has(value)) throw new TypeError(`invalid ${name}: ${value}`);
    return value;
  };
  const colorSpace = read("colorSpace", VALID_COLOR_SPACES) ?? "srgb";
  const pixelFormat = read("pixelFormat", VALID_PIXEL_FORMATS);
  return {
    colorSpace: colorSpace as Idl.PredefinedColorSpace,
    pixelFormat: pixelFormat as Idl.ImageDataPixelFormat | undefined,
  };
}

function resolveImageDataArgs(args: ArrayLike<unknown>): ImageDataState {
  if (args.length < 2) {
    throw new TypeError("Failed to construct 'ImageData': 2 arguments required");
  }
  const first = args[0];
  const isClamped = first instanceof Uint8ClampedArray;
  const isFloat16 = isFloat16ArrayInstance(first);
  if (isClamped || isFloat16) {
    const data = first;
    const buffer: unknown = Reflect.get(data, "buffer");
    if (isSharedBuffer(buffer)) {
      throw new TypeError("SharedArrayBuffer is not allowed for ImageData");
    }
    if (isRecord(buffer) && Reflect.get(buffer, "detached") === true) {
      throw domExc("The input data buffer is detached.", "InvalidStateError");
    }
    const sw = toUint32(args[1]);
    const sh = args.length >= 3 && args[2] !== undefined ? toUint32(args[2]) : undefined;
    const settings = validateImageDataSettings(args[3]);
    const expectedFormat: Idl.ImageDataPixelFormat = isFloat16 ? "rgba-float16" : "rgba-unorm8";
    const requestedFormat = settings.pixelFormat ?? "rgba-unorm8";
    if (requestedFormat !== expectedFormat) {
      throw domExc("pixelFormat does not match data array type.", "InvalidStateError");
    }
    const length = data.length;
    if (length === 0 || length % 4 !== 0) {
      throw domExc("The input data length is not a positive multiple of 4.", "InvalidStateError");
    }
    if (sw === 0) throw domExc("The source width is zero.", "IndexSizeError");
    const totalPixels = length / 4;
    if (totalPixels % sw !== 0) {
      throw domExc("The input data length is not a multiple of (4 * width).", "IndexSizeError");
    }
    const height = totalPixels / sw;
    if (sh !== undefined && (sh === 0 || sh !== height)) {
      throw domExc("The input data length does not match width * height * 4.", "IndexSizeError");
    }
    return {
      width: sw,
      height,
      data,
      colorSpace: settings.colorSpace,
      pixelFormat: expectedFormat,
    };
  }
  const third = args[2];
  if (
    args.length >= 3 &&
    third !== undefined &&
    third !== null &&
    typeof third !== "object" &&
    typeof third !== "function"
  ) {
    throw new TypeError("Failed to construct 'ImageData': invalid arguments");
  }
  const sw = toUint32(first);
  const sh = toUint32(args[1]);
  const settings = validateImageDataSettings(args[2]);
  if (sw === 0 || sh === 0) {
    throw domExc("The source width or height is zero.", "IndexSizeError");
  }
  if (sw * sh > MAX_IMAGE_DATA_PIXELS) {
    throw domExc("ImageData size exceeds the supported range.", "IndexSizeError");
  }
  const pixelFormat: Idl.ImageDataPixelFormat = settings.pixelFormat ?? "rgba-unorm8";
  const length = sw * sh * 4;
  const data =
    pixelFormat === "rgba-float16" ? allocateFloat16Pixels(length) : new Uint8ClampedArray(length);
  return { width: sw, height: sh, data, colorSpace: settings.colorSpace, pixelFormat };
}

export interface ImageDataImpl {
  readonly width: number;
  readonly height: number;
  readonly data: Uint8ClampedArray | Float16Pixels;
  readonly colorSpace: Idl.PredefinedColorSpace;
  readonly pixelFormat: Idl.ImageDataPixelFormat;
}

export class ImageDataImpl implements Idl.ImageData {
  constructor(_dataOrSw: unknown, _swOrSh: unknown, ..._rest: unknown[]) {
    // eslint-disable-next-line prefer-rest-params -- overload selection follows arguments.length.
    imageDataStatesSet(this, resolveImageDataArgs(arguments));
  }
}

for (const name of ["width", "height", "data", "colorSpace", "pixelFormat"] as const) {
  const getter = function (this: unknown): unknown {
    return imageDataState(this)[name];
  };
  Object.defineProperty(ImageDataImpl.prototype, name, {
    get: getter,
    enumerable: true,
    configurable: true,
  });
}
