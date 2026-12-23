// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tracks Blob MIME labels and serializes normalized MIME type strings.

import { splitHeaderValues } from "@kitesurf/script-gate/mime";

const blobMimeTypes = new WeakMap<object, string>();

export function getBlobMimeType(blob: object): string | undefined {
  return blobMimeTypes.get(blob);
}

export function setBlobMimeType(blob: object, mimeType: string): void {
  blobMimeTypes.set(blob, mimeType);
}

export function normalizeBlobType(input: string): string {
  for (let index = 0; index < input.length; index++) {
    const codePoint = input.charCodeAt(index);
    if (codePoint < 0x20 || codePoint > 0x7e) return "";
  }
  return input.toLowerCase();
}

function isHttpWhitespace(codePoint: number): boolean {
  return codePoint === 0x09 || codePoint === 0x0a || codePoint === 0x0d || codePoint === 0x20;
}

function isHttpTokenCodePoint(codePoint: number): boolean {
  return (
    (codePoint >= 0x30 && codePoint <= 0x39) ||
    (codePoint >= 0x41 && codePoint <= 0x5a) ||
    (codePoint >= 0x61 && codePoint <= 0x7a) ||
    codePoint === 0x21 ||
    (codePoint >= 0x23 && codePoint <= 0x27) ||
    (codePoint >= 0x2a && codePoint <= 0x2b) ||
    (codePoint >= 0x2d && codePoint <= 0x2e) ||
    (codePoint >= 0x5e && codePoint <= 0x60) ||
    codePoint === 0x7c ||
    codePoint === 0x7e
  );
}

function codePointLength(codePoint: number): number {
  return codePoint > 0xffff ? 2 : 1;
}

function codePointAt(value: string, position: number): number {
  const codePoint = value.codePointAt(position);
  if (codePoint === undefined) {
    throw new RangeError("Code point position is out of bounds");
  }
  return codePoint;
}

function hasOnlyCodePoints(value: string, predicate: (codePoint: number) => boolean): boolean {
  for (let position = 0; position < value.length;) {
    const codePoint = codePointAt(value, position);
    if (!predicate(codePoint)) return false;
    position += codePointLength(codePoint);
  }
  return true;
}

function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespace(value.charCodeAt(start))) start++;
  while (end > start && isHttpWhitespace(value.charCodeAt(end - 1))) end--;
  return value.slice(start, end);
}

function trimTrailingHttpWhitespace(value: string): string {
  let end = value.length;
  while (end > 0 && isHttpWhitespace(value.charCodeAt(end - 1))) end--;
  return value.slice(0, end);
}

function isHttpQuotedString(value: string): boolean {
  return hasOnlyCodePoints(
    value,
    (codePoint) =>
      codePoint === 0x09 ||
      (codePoint >= 0x20 && codePoint <= 0x7e) ||
      (codePoint >= 0x80 && codePoint <= 0xff),
  );
}

function serializeParameterValue(value: string): string {
  if (value !== "" && hasOnlyCodePoints(value, isHttpTokenCodePoint)) {
    return value;
  }
  return `"${value.replace(/["\\]/g, "\\$&")}"`;
}

function readQuotedParameterValue(
  input: string,
  start: number,
): { value: string; position: number } {
  let position = start + 1;
  let value = "";
  while (position < input.length) {
    if (input[position] === '"') {
      position++;
      break;
    }
    if (input[position] === "\\") {
      position++;
      if (position >= input.length) {
        value += "\\";
        break;
      }
    }
    const codePoint = codePointAt(input, position);
    value += String.fromCodePoint(codePoint);
    position += codePointLength(codePoint);
  }
  return { value, position };
}

export function serializeMimeType(input: string): string {
  const mimeType = parseMimeType(input);
  return mimeType === null ? "" : serializeParsedMimeType(mimeType);
}

interface ParsedMimeType {
  essence: string;
  parameters: Map<string, string>;
}

function parseMimeType(input: string): ParsedMimeType | null {
  const value = trimHttpWhitespace(input);
  const slash = value.indexOf("/");
  if (slash <= 0) return null;

  const type = value.slice(0, slash);
  if (!hasOnlyCodePoints(type, isHttpTokenCodePoint)) return null;

  let position = slash + 1;
  const semicolon = value.indexOf(";", position);
  const subtypeEnd = semicolon < 0 ? value.length : semicolon;
  const subtype = trimTrailingHttpWhitespace(value.slice(position, subtypeEnd));
  if (subtype === "" || !hasOnlyCodePoints(subtype, isHttpTokenCodePoint)) {
    return null;
  }

  const parameters = new Map<string, string>();
  position = semicolon < 0 ? value.length : semicolon;
  while (position < value.length) {
    position++;
    while (position < value.length && isHttpWhitespace(codePointAt(value, position))) {
      position += codePointLength(codePointAt(value, position));
    }

    const nameStart = position;
    while (position < value.length && value[position] !== ";" && value[position] !== "=") {
      position += codePointLength(codePointAt(value, position));
    }
    const name = value.slice(nameStart, position).toLowerCase();
    if (position < value.length && value[position] === ";") continue;
    if (position < value.length) position++;
    if (position >= value.length) break;

    let parameterValue = "";
    if (value[position] === '"') {
      const quotedValue = readQuotedParameterValue(value, position);
      parameterValue = quotedValue.value;
      position = quotedValue.position;
      while (position < value.length && value[position] !== ";") {
        position += codePointLength(codePointAt(value, position));
      }
    } else {
      const valueStart = position;
      while (position < value.length && value[position] !== ";") {
        position += codePointLength(codePointAt(value, position));
      }
      parameterValue = trimTrailingHttpWhitespace(value.slice(valueStart, position));
      if (parameterValue === "") continue;
    }

    if (
      name !== "" &&
      hasOnlyCodePoints(name, isHttpTokenCodePoint) &&
      isHttpQuotedString(parameterValue) &&
      !parameters.has(name)
    ) {
      parameters.set(name, parameterValue);
    }
  }

  return { essence: `${type.toLowerCase()}/${subtype.toLowerCase()}`, parameters };
}

function serializeParsedMimeType(mimeType: ParsedMimeType): string {
  let serialized = mimeType.essence;
  for (const [name, parameterValue] of mimeType.parameters) {
    serialized += `;${name}=${serializeParameterValue(parameterValue)}`;
  }
  return serialized;
}

/** Fetch "extract a MIME type": the last parseable value wins, keeping the previous same-essence
 * value's charset when it has none. Values arrive comma-joined from `Headers.get()`, so quoted
 * strings must not split, and a wildcard `*` type is never usable.
 */
export function extractMimeType(header: string | null | undefined): string {
  if (!header) return "";
  let mimeType: ParsedMimeType | null = null;
  let essence: string | null = null;
  let charset: string | null = null;
  for (const value of splitHeaderValues(header)) {
    const parsed = parseMimeType(value);
    if (parsed === null || parsed.essence === "*/*") continue;
    if (parsed.essence !== essence) {
      charset = parsed.parameters.get("charset") ?? null;
      essence = parsed.essence;
    } else if (charset !== null && !parsed.parameters.has("charset")) {
      parsed.parameters.set("charset", charset);
    }
    mimeType = parsed;
  }
  return mimeType === null ? "" : serializeParsedMimeType(mimeType);
}

const patchedBlobPrototypes = new WeakSet<object>();
const wrappedBlobConstructors = new WeakSet<object>();

// Patches Blob/File .type getters for Body.blob() MIME labels and normalizes constructor
// type options per the File API printable-ASCII lowercase algorithm.
export function installBlobMimeTypeSerialization(): void {
  const blobConstructor: unknown = Reflect.get(globalThis, "Blob");
  if (typeof blobConstructor !== "function") return;

  for (const ctor of [blobConstructor, Reflect.get(globalThis, "File")]) {
    if (typeof ctor !== "function") continue;
    const prototype: unknown = Reflect.get(ctor, "prototype");
    if (typeof prototype !== "object" || prototype === null) continue;
    if (patchedBlobPrototypes.has(prototype)) continue;
    const descriptor = Object.getOwnPropertyDescriptor(prototype, "type");
    const getType = descriptor?.get;
    if (typeof getType === "function" && descriptor?.configurable) {
      patchedBlobPrototypes.add(prototype);
      Object.defineProperty(prototype, "type", {
        ...descriptor,
        get(this: object) {
          const mimeType = getBlobMimeType(this);
          if (mimeType !== undefined) return mimeType;
          return normalizeBlobType(String(Reflect.apply(getType, this, [])));
        },
      });
    }
  }

  const wrapConstructor = (name: "Blob" | "File", optionsIndex: number) => {
    const nativeConstructor: unknown = Reflect.get(globalThis, name);
    if (typeof nativeConstructor !== "function") return;
    if (wrappedBlobConstructors.has(nativeConstructor)) return;

    const constructor = new Proxy(nativeConstructor, {
      construct(target, args: unknown[], newTarget) {
        const constructorArgs = args.slice();
        let mimeType = "";
        const options = args[optionsIndex];
        if (
          options !== null &&
          options !== undefined &&
          (typeof options === "object" || typeof options === "function")
        ) {
          const dictionary = options;
          let typeWasRead = false;
          constructorArgs[optionsIndex] = new Proxy(Object.create(null) as object, {
            get(_target, property) {
              if (property === "type") {
                if (!typeWasRead) {
                  const inputType: unknown = Reflect.get(dictionary, property, dictionary);
                  if (typeof inputType === "symbol") {
                    throw new TypeError("Cannot convert a Symbol value to a string");
                  }
                  mimeType = normalizeBlobType(inputType === undefined ? "" : String(inputType));
                  typeWasRead = true;
                }
                return mimeType;
              }
              return Reflect.get(dictionary, property, dictionary);
            },
          });
        }

        const instance: unknown = Reflect.construct(target, constructorArgs, newTarget);
        if (typeof instance === "object" && instance !== null) {
          setBlobMimeType(instance, mimeType);
        }
        return instance as object;
      },
    });
    wrappedBlobConstructors.add(constructor);

    const nativePrototype: unknown = Reflect.get(nativeConstructor, "prototype");
    if (typeof nativePrototype === "object" && nativePrototype !== null) {
      try {
        Object.defineProperty(nativePrototype, "constructor", {
          value: constructor,
          configurable: true,
          writable: true,
        });
      } catch (error) {
        console.warn("[kitesurf-blob] failed to set prototype constructor", {
          interfaceName: name,
          error,
        });
      }
    }
    Reflect.set(globalThis, name, constructor);
  };

  wrapConstructor("Blob", 1);
  wrapConstructor("File", 2);
}
