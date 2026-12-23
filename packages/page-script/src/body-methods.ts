// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch Body mixin shims for Request and Response: bodyUsed tracking, text/json/textStream
// decoding and the shared byte-reading path over the native arrayBuffer().

import { newNativePromise } from "./native-http.ts";

const nativeReflectApply = Reflect.apply;
const NativeUint8ArrayConstructor = Uint8Array;
const MAX_PROTOTYPE_DEPTH = 8;

let requestPrototype: object | null = null;
let responsePrototype: object | null = null;

export function setRequestPrototype(proto: object): void {
  requestPrototype = proto;
}

export function setResponsePrototype(proto: object): void {
  responsePrototype = proto;
}

export function isRequestInstance(value: object): boolean {
  return requestPrototype !== null && requestPrototype.isPrototypeOf(value);
}

export function isResponseInstance(value: object): boolean {
  return responsePrototype !== null && responsePrototype.isPrototypeOf(value);
}

// Fetch's bodyUsed is true once the body is disturbed. Workerd only reports its own disturbance,
// so the shim records the bodies it hands to a reader before the first read lands.
export const disturbedRequests = new WeakSet<object>();
export const disturbedResponses = new WeakSet<object>();

export function isRequestDisturbed(request: object): boolean {
  return disturbedRequests.has(request) || Reflect.get(request, "bodyUsed") === true;
}

export function markBodyDisturbed(receiver: object): void {
  if (isRequestInstance(receiver)) disturbedRequests.add(receiver);
  else if (isResponseInstance(receiver)) disturbedResponses.add(receiver);
}

function isStreamBody(body: unknown): body is ReadableStream<Uint8Array> {
  return typeof ReadableStream === "function" && body instanceof ReadableStream;
}

export function findPropertyDescriptor(
  proto: object,
  name: string,
): PropertyDescriptor | undefined {
  let current: object | null = proto;
  for (let depth = 0; current && depth < MAX_PROTOTYPE_DEPTH; depth++) {
    const descriptor = Object.getOwnPropertyDescriptor(current, name);
    if (descriptor) return descriptor;
    current = Object.getPrototypeOf(current) as object | null;
  }
  return undefined;
}

type BodyGetter = (this: object) => unknown;

export function findPrototypeGetter(proto: object, name: string): BodyGetter | undefined {
  const descriptor = findPropertyDescriptor(proto, name);
  return typeof descriptor?.get === "function" ? descriptor.get : undefined;
}

// The native body getter bypasses a clone's own copied `body`, so text() keeps reading the branch
// the runtime teed for it. Returns the bytes once for every converter, after the receiver,
// bodyUsed and lock checks Fetch requires.
async function readBodyBytes(
  receiver: object,
  bodyGetter: BodyGetter | undefined,
  nativeArrayBuffer: unknown,
): Promise<ArrayBuffer> {
  let body: unknown;
  try {
    body = bodyGetter
      ? nativeReflectApply(bodyGetter, receiver, [])
      : Reflect.get(receiver, "body");
  } catch (error) {
    throw error instanceof TypeError ? error : new TypeError("Illegal invocation");
  }
  if (Reflect.get(receiver, "bodyUsed") === true) {
    throw new TypeError("Body has already been consumed");
  }
  if (isStreamBody(body)) {
    if (body.locked) throw new TypeError("Body stream is locked");
    markBodyDisturbed(receiver);
  }
  if (typeof nativeArrayBuffer !== "function") throw new TypeError("Body is not readable");
  return (await nativeReflectApply(nativeArrayBuffer, receiver, [])) as ArrayBuffer;
}

export function installBodyText(proto: object): void {
  const nativeText: unknown = Reflect.get(proto, "text");
  if (typeof nativeText !== "function") return;
  const nativeArrayBuffer: unknown = Reflect.get(proto, "arrayBuffer");
  const bodyGetter = findPrototypeGetter(proto, "body");
  const text = function text(this: object): Promise<string> {
    // When Object.prototype.then is poisoned, any JS Promise<ArrayBuffer> is hijacked by
    // ECMA-262 PromiseResolve; delegate straight to native text() whose C++ Promise resolves
    // directly to a primitive string.
    if ("then" in Object.prototype) {
      return nativeReflectApply(nativeText, this, []) as Promise<string>;
    }
    return (async (): Promise<string> => {
      const buffer = await readBodyBytes(this, bodyGetter, nativeArrayBuffer);
      return new TextDecoder("utf-8", { fatal: false, ignoreBOM: false }).decode(
        new Uint8Array(buffer),
      );
    })();
  };
  Object.defineProperty(text, "name", { value: "text", configurable: true });
  Object.defineProperty(text, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "text", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: text,
  });
}

// Fetch §textStream: throw on an unusable body, return a fresh closed stream for a null body, and
// otherwise pipe the byte stream through a UTF-8 decoder that ignores Content-Type.
export function installBodyTextStream(proto: object, isReceiver: (value: object) => boolean): void {
  if (Object.prototype.hasOwnProperty.call(proto, "textStream")) return;
  const textStream = function textStream(this: object): ReadableStream<string> {
    if (!isReceiver(this)) throw new TypeError("Illegal invocation");
    const body: unknown = Reflect.get(this, "body");
    if (Reflect.get(this, "bodyUsed") === true) {
      throw new TypeError("Body has already been consumed");
    }
    if (body === null || body === undefined) {
      return new ReadableStream<string>({
        start(controller) {
          controller.close();
        },
      });
    }
    if (!isStreamBody(body)) throw new TypeError("Body is not a readable stream");
    if (body.locked) throw new TypeError("Body stream is locked");
    markBodyDisturbed(this);
    // TextDecoderStream keeps BOM handling across chunks and strips only a leading BOM.
    const TextDecoderStreamCtor: unknown = Reflect.get(globalThis, "TextDecoderStream");
    if (typeof TextDecoderStreamCtor !== "function") {
      throw new TypeError("Body textStream is unavailable");
    }
    const decoder = Reflect.construct(TextDecoderStreamCtor, []) as {
      readable: ReadableStream<string>;
      writable: WritableStream<Uint8Array>;
    };
    return body.pipeThrough(decoder);
  };
  Object.defineProperty(textStream, "name", { value: "textStream", configurable: true });
  Object.defineProperty(textStream, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "textStream", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: textStream,
  });
}

// Body.json() decodes the bytes itself so a UTF-8 BOM split across chunks is still stripped;
// the native json() sees the BOM as content and rejects. The same receiver checks and bodyUsed
// disturbance as text() apply.
export function installBodyJson(proto: object): void {
  const nativeJson: unknown = Reflect.get(proto, "json");
  if (typeof nativeJson !== "function") return;
  const nativeArrayBuffer: unknown = Reflect.get(proto, "arrayBuffer");
  const bodyGetter = findPrototypeGetter(proto, "body");
  const json = function json(this: object): Promise<unknown> {
    // See text(): a poisoned Object.prototype.then hijacks any JS promise resolved with an object,
    // so delegate to native json() whose promise resolves to a parsed value directly.
    if ("then" in Object.prototype) {
      try {
        return nativeReflectApply(nativeJson, this, []) as Promise<unknown>;
      } catch (error) {
        return newNativePromise<never>((_resolve, reject) => reject(error));
      }
    }
    return (async (): Promise<unknown> => {
      const buffer = await readBodyBytes(this, bodyGetter, nativeArrayBuffer);
      const decoded = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false }).decode(
        new NativeUint8ArrayConstructor(buffer),
      );
      return JSON.parse(decoded);
    })();
  };
  Object.defineProperty(json, "name", { value: "json", configurable: true });
  Object.defineProperty(json, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "json", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: json,
  });
}

// Fetch reports bodyUsed for a body the shim has handed to a reader before the first read lands.
// The native getter still supplies the brand check and any disturbance the runtime tracked.
export function installBodyUsedAttribute(
  proto: object,
  isReceiver: (value: object) => boolean,
  disturbed: WeakSet<object>,
): void {
  const nativeGetter = findPrototypeGetter(proto, "bodyUsed");
  const getter = function (this: object): boolean {
    if (!isReceiver(this)) throw new TypeError("Illegal invocation");
    if (disturbed.has(this)) return true;
    if (!nativeGetter) return false;
    try {
      return nativeReflectApply(nativeGetter, this, []) === true;
    } catch {
      return false;
    }
  };
  Object.defineProperty(proto, "bodyUsed", {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}
