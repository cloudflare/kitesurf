// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A history state as text. The engine keeps it between two documents, and text is what it can
// measure and hold without ever running into a page's own objects.

type Tagged = [tag: string, ...parts: any[]];
type Cell = null | boolean | number | string | Tagged;
type Put = (value: unknown) => number;
type Get = (at: number) => unknown;
interface ViewConstructor {
  new (buffer: ArrayBuffer, byteOffset: number, length: number): ArrayBufferView;
  readonly BYTES_PER_ELEMENT?: number;
}

const VIEWS = [
  Int8Array,
  Uint8Array,
  Uint8ClampedArray,
  Int16Array,
  Uint16Array,
  Int32Array,
  Uint32Array,
  Float32Array,
  Float64Array,
  BigInt64Array,
  BigUint64Array,
  DataView,
];

// Takes a structured clone. Each value is a cell that names others by index, so shared and
// circular references survive. A type this cannot carry gives null, which reads as no state.
export function encodeHistoryState(state: unknown): string | null {
  if (state === null) return null;
  const cells: Cell[] = [];
  const seen = new Map<unknown, number>();
  const put: Put = (value) => {
    const known = seen.get(value);
    if (known !== undefined) return known;
    const at = cells.push(null) - 1;
    if (typeof value === "object") seen.set(value, at);
    cells[at] = typeof value === "object" && value ? objectCell(value, put) : primitiveCell(value);
    return at;
  };
  try {
    put(state);
    return JSON.stringify(cells);
  } catch {
    return null;
  }
}

function primitiveCell(value: unknown): Cell {
  if (value === undefined) return ["undefined"];
  if (typeof value === "bigint") return ["bigint", String(value)];
  if (Object.is(value, -0)) return ["number", "-0"];
  if (typeof value === "number" && !Number.isFinite(value)) return ["number", String(value)];
  return value as Cell;
}

function objectCell(value: object, put: Put): Cell {
  const members = () => Object.entries(value).map(([key, member]) => [key, put(member)]);
  if (Array.isArray(value)) return ["array", value.length, members()];
  if (value instanceof Map) return ["map", Array.from(value, ([k, v]) => [put(k), put(v)])];
  if (value instanceof Set) return ["set", Array.from(value, (member) => put(member))];
  if (value instanceof Date) return ["date", String(value.getTime())];
  if (value instanceof RegExp) return ["regexp", value.source, value.flags];
  if (value instanceof ArrayBuffer) return ["buffer", Array.from(new Uint8Array(value))];
  if (ArrayBuffer.isView(value)) {
    const type = VIEWS.findIndex((View) => value instanceof View);
    if (type >= 0) return ["view", type, put(value.buffer), value.byteOffset, value.byteLength];
  }
  if (Object.getPrototypeOf(value) === Object.prototype) return ["object", members()];
  throw new TypeError("a history state of this type is not kept");
}

// The text comes back through the engine from a document this one shares an entry with. Text that
// is not from encodeHistoryState gives null, so reading history.state never throws.
export function decodeHistoryState(text: string | null): unknown {
  if (text === null) return null;
  try {
    const cells = JSON.parse(text) as Cell[];
    const made = new Map<number, unknown>();
    const get: Get = (at) => {
      if (!made.has(at)) {
        const cell = cells[at];
        if (Array.isArray(cell)) decodeCell(cell, get, (value) => made.set(at, value));
        else made.set(at, cell);
      }
      return made.get(at);
    };
    return get(0);
  } catch {
    return null;
  }
}

// `keep` runs before a container's members are read, because a member can refer back to it.
// Members are defined, not assigned: one named __proto__ must stay a plain member.
function decodeCell(cell: Tagged, get: Get, keep: (value: unknown) => void): void {
  const [tag, first, second] = cell;
  if (tag === "array" || tag === "object") {
    const target: object = tag === "array" ? new Array(first) : {};
    keep(target);
    const members: Array<[string, number]> = tag === "array" ? second : first;
    for (const [key, at] of members) {
      const value = get(at);
      const flags = { writable: true, enumerable: true, configurable: true };
      Object.defineProperty(target, key, { value, ...flags });
    }
  } else if (tag === "map") {
    const map = new Map<unknown, unknown>();
    keep(map);
    for (const [key, value] of first) map.set(get(key), get(value));
  } else if (tag === "set") {
    const set = new Set<unknown>();
    keep(set);
    for (const at of first) set.add(get(at));
  } else keep(decodeLeaf(cell, get));
}

function decodeLeaf([tag, first, second, third, fourth]: Tagged, get: Get): unknown {
  if (tag === "bigint") return BigInt(first);
  if (tag === "number") return Number(first);
  if (tag === "date") return new Date(Number(first));
  if (tag === "regexp") return new RegExp(first, second);
  if (tag === "buffer") return new Uint8Array(first).buffer;
  if (tag !== "view") return undefined;
  const View = VIEWS[first] as ViewConstructor;
  return new View(get(second) as ArrayBuffer, third, fourth / (View.BYTES_PER_ELEMENT ?? 1));
}
