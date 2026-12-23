// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// FileAPI compatibility: Blob/File conversion, Blob text/slice, FileList WebIDL, and the
// FileReader state machine. page-script modules load through vi.importActual, so engine's
// tsconfig never type-checks them.

import { describe, expect, it, vi } from "vitest";

interface ProgressEventInitLike {
  bubbles?: boolean;
  cancelable?: boolean;
  lengthComputable?: boolean;
  loaded?: number;
  total?: number;
}

// workerd's native EventTarget invokes an `on<type>` property itself, which would double-fire the
// compat handler wrappers. The page realm supplies dom-shim's EventTarget, which does not, so the
// test realm uses this equivalent listener list instead.
class TestEventTarget {
  #listeners = new Map<string, Array<{ listener: (event: Event) => void; once: boolean }>>();
  addEventListener(
    type: string,
    listener: (event: Event) => void,
    options?: { once?: boolean },
  ): void {
    const record = { listener, once: options?.once === true };
    const list = this.#listeners.get(type);
    if (list === undefined) this.#listeners.set(type, [record]);
    else list.push(record);
  }
  removeEventListener(type: string, listener: (event: Event) => void): void {
    const list = this.#listeners.get(type);
    if (list === undefined) return;
    this.#listeners.set(
      type,
      list.filter((record) => record.listener !== listener),
    );
  }
  dispatchEvent(event: Event): boolean {
    const list = this.#listeners.get(event.type);
    if (list !== undefined) {
      for (const record of list.slice()) {
        if (record.once) this.removeEventListener(event.type, record.listener);
        record.listener.call(this, event);
      }
    }
    return true;
  }
}

interface CompatEnv {
  global: Record<PropertyKey, unknown>;
  EventTarget?: new () => TestEventTarget;
  ProgressEvent?: new (type: string, init?: ProgressEventInitLike) => Event;
  DOMException?: new (message?: string, name?: string) => Error;
  queueTask?: (task: () => void) => void;
}

interface CompatModule {
  installFileApiCompat(env: CompatEnv): void;
  clampLongLong(value: unknown): number;
  toUSVString(input: string): string;
}

interface FileReaderLike {
  readyState: number;
  result: string | ArrayBuffer | null;
  error: Error | null;
  onloadstart: ((event: Event) => void) | null;
  onprogress: ((event: Event) => void) | null;
  onload: ((event: Event) => void) | null;
  onabort: ((event: Event) => void) | null;
  onerror: ((event: Event) => void) | null;
  onloadend: ((event: Event) => void) | null;
  readAsArrayBuffer(blob: Blob): void;
  readAsBinaryString(blob: Blob): void;
  readAsText(blob: Blob, encoding?: string): void;
  readAsDataURL(blob: Blob): void;
  abort(): void;
  addEventListener(
    type: string,
    listener: (event: Event) => void,
    options?: { once?: boolean },
  ): void;
  removeEventListener(type: string, listener: (event: Event) => void): void;
}

interface FileReaderConstructorLike {
  new (): FileReaderLike;
  readonly EMPTY: number;
  readonly LOADING: number;
  readonly DONE: number;
  readonly length: number;
  readonly name: string;
  readonly prototype: FileReaderLike;
}

interface FileListLike {
  readonly length: number;
  item(index: number): File | null;
}

interface FileListConstructorLike {
  new (): unknown;
  readonly length: number;
  readonly name: string;
  readonly prototype: FileListLike;
}

class TestProgressEvent extends Event {
  readonly lengthComputable: boolean;
  readonly loaded: number;
  readonly total: number;
  constructor(type: string, init: ProgressEventInitLike = {}) {
    super(type, { bubbles: init.bubbles ?? false, cancelable: init.cancelable ?? false });
    this.lengthComputable = init.lengthComputable ?? false;
    this.loaded = init.loaded ?? 0;
    this.total = init.total ?? 0;
  }
}

class RawFileList {
  [index: number]: File;
  declare readonly length: number;
  constructor(files: File[]) {
    Object.assign(this, files);
    Object.defineProperty(this, "length", {
      value: files.length,
      writable: false,
      enumerable: false,
    });
  }
  item(index: number): File | null {
    const offset = Number(index) >>> 0;
    return offset < this.length ? (this[offset] ?? null) : null;
  }
  [Symbol.iterator](): Iterator<File> {
    let index = 0;
    return {
      next: (): IteratorResult<File> => {
        if (index >= this.length) return { done: true, value: undefined };
        const value = this[index] as File;
        index += 1;
        return { done: false, value };
      },
    };
  }
  get [Symbol.toStringTag](): string {
    return "FileList";
  }
}

interface Realm {
  scope: Record<PropertyKey, unknown>;
  input: { files: unknown };
  transfer: { files: unknown };
  raw: RawFileList;
}

const compatModule = (await vi.importActual(
  "../../page-script/src/file-api-compat.ts",
)) as CompatModule;
const NativeBlob = Blob;
const NativeFile = File;

type FileConstructorLike = new (
  bits: (ArrayBuffer | ArrayBufferView | string | Blob)[],
  name: string,
  options?: FileOptions,
) => File;

function createRealm(files: File[], fileConstructor: FileConstructorLike = NativeFile): Realm {
  const raw = new RawFileList(files);
  class ScopeInputElement {
    #files: unknown;
    constructor(list: unknown) {
      this.#files = list;
    }
    get files(): unknown {
      return this.#files;
    }
    set files(value: unknown) {
      this.#files = value;
    }
  }
  class ScopeDataTransfer {
    #files: unknown;
    constructor(list: unknown) {
      this.#files = list;
    }
    get files(): unknown {
      return this.#files;
    }
  }
  const scope: Record<PropertyKey, unknown> = {
    Blob: NativeBlob,
    File: fileConstructor,
    FileList: RawFileList,
    HTMLInputElement: ScopeInputElement,
    DataTransfer: ScopeDataTransfer,
    FileReader: undefined,
    EventTarget: TestEventTarget,
    Event: Event,
    ProgressEvent: TestProgressEvent,
    DOMException: DOMException,
    btoa: btoa,
  };
  return {
    scope,
    input: new ScopeInputElement(raw),
    transfer: new ScopeDataTransfer(raw),
    raw,
  };
}

const realm = createRealm([new NativeFile(["one"], "one.txt"), new NativeFile(["two"], "two.txt")]);
compatModule.installFileApiCompat({ global: realm.scope });

const BlobCtor = realm.scope.Blob as typeof Blob;
const FileCtor = realm.scope.File as typeof File;
const FileListCtor = realm.scope.FileList as FileListConstructorLike;
const FileReaderCtor = realm.scope.FileReader as FileReaderConstructorLike;

function constructBlob(args: unknown[]): Blob {
  return Reflect.construct(BlobCtor, args) as Blob;
}

function constructFile(args: unknown[]): File {
  return Reflect.construct(FileCtor, args) as File;
}

function sliceOf(blob: Blob, start: unknown, end: unknown, type: unknown): Blob {
  return Reflect.apply(blob.slice, blob, [start, end, type]) as Blob;
}

function captureError(action: () => void): unknown {
  try {
    action();
  } catch (error) {
    return error;
  }
  return undefined;
}

function readResult(
  reader: FileReaderLike,
  action: (reader: FileReaderLike) => void,
): Promise<string | ArrayBuffer | null> {
  return new Promise((resolve) => {
    reader.addEventListener("loadend", () => resolve(reader.result), { once: true });
    action(reader);
  });
}

function readText(reader: FileReaderLike, blob: Blob, encoding?: string): Promise<string> {
  return new Promise((resolve, reject) => {
    reader.addEventListener(
      "loadend",
      () => {
        if (reader.error !== null) reject(reader.error);
        else resolve(reader.result as string);
      },
      { once: true },
    );
    if (encoding === undefined) reader.readAsText(blob);
    else reader.readAsText(blob, encoding);
  });
}

function collectEvents(reader: FileReaderLike, action: () => void): Promise<string[]> {
  const events: string[] = [];
  return new Promise((resolve) => {
    for (const type of ["loadstart", "progress", "load", "abort", "error", "loadend"]) {
      reader.addEventListener(type, () => {
        events.push(type);
        if (type === "loadend") resolve(events);
      });
    }
    action();
  });
}

describe("toUSVString", () => {
  it("replaces each lone surrogate with one U+FFFD", () => {
    expect(compatModule.toUSVString("abc\uDC00def\uD800ghi")).toBe("abc\uFFFDdef\uFFFDghi");
  });

  it("keeps valid surrogate pairs intact", () => {
    expect(compatModule.toUSVString("\uD83D\uDE00")).toBe("\uD83D\uDE00");
  });

  it("does not normalize non-NFC text", () => {
    expect(compatModule.toUSVString("\u1F79")).toBe("\u1F79");
  });

  it("returns the input string unchanged when it has no surrogates", () => {
    const input = "plain ascii";
    expect(compatModule.toUSVString(input)).toBe(input);
  });
});

describe("clampLongLong", () => {
  it("rounds half to even", () => {
    expect(compatModule.clampLongLong(0.5)).toBe(0);
    expect(compatModule.clampLongLong(1.5)).toBe(2);
    expect(compatModule.clampLongLong(2.5)).toBe(2);
    expect(compatModule.clampLongLong(3.5)).toBe(4);
    expect(compatModule.clampLongLong(-0.5)).toBe(0);
    expect(compatModule.clampLongLong(-1.5)).toBe(-2);
    expect(compatModule.clampLongLong(-2.5)).toBe(-2);
  });

  it("maps NaN and infinities onto the safe range", () => {
    expect(compatModule.clampLongLong(Number.NaN)).toBe(0);
    expect(compatModule.clampLongLong(Number.POSITIVE_INFINITY)).toBe(9007199254740991);
    expect(compatModule.clampLongLong(Number.NEGATIVE_INFINITY)).toBe(-9007199254740991);
  });

  it("converts numeric strings and rejects symbols and bigints", () => {
    expect(compatModule.clampLongLong("3.5")).toBe(4);
    expect(() => compatModule.clampLongLong(Symbol("x"))).toThrow(TypeError);
    expect(() => compatModule.clampLongLong(7n)).toThrow(TypeError);
  });
});

describe("Blob.prototype.text and bytes", () => {
  it("strips one leading UTF-8 BOM", async () => {
    const blob = new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0x50, 0x41, 0x53, 0x53])]);
    await expect(blob.text()).resolves.toBe("PASS");
  });

  it("strips only one of two UTF-8 BOMs", async () => {
    const blob = new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x50])]);
    await expect(blob.text()).resolves.toBe("\uFEFFP");
  });

  it("does not sniff UTF-16 byte order marks", async () => {
    const little = new BlobCtor([new Uint8Array([0xff, 0xfe, 0x50, 0x00])]);
    await expect(little.text()).resolves.toBe("\uFFFD\uFFFDP\u0000");
    const big = new BlobCtor([new Uint8Array([0xfe, 0xff, 0x00, 0x50])]);
    await expect(big.text()).resolves.toBe("\uFFFD\uFFFD\u0000P");
  });

  it("decodes a UTF-8 BOM split across blob parts", async () => {
    const blob = new BlobCtor([
      new BlobCtor([new Uint8Array([0xef])]),
      new Uint8Array([0xbb, 0xbf, 0x50]),
    ]);
    await expect(blob.text()).resolves.toBe("P");
  });

  it("decodes concurrent reads independently", async () => {
    const blob = new BlobCtor([new Uint8Array([0xc0, 0xc1])]);
    const results = await Promise.all([blob.text(), blob.text(), blob.text()]);
    expect(results).toEqual(["\uFFFD\uFFFD", "\uFFFD\uFFFD", "\uFFFD\uFFFD"]);
  });

  it("returns bytes for the byte view", async () => {
    const blob = new BlobCtor([new Uint8Array([0x50, 0x41, 0x53, 0x53])]);
    await expect(blob.bytes()).resolves.toEqual(new Uint8Array([0x50, 0x41, 0x53, 0x53]));
  });

  it("delegates to native text under Object.prototype.then poisoning", async () => {
    const blob = new BlobCtor(["PASS"]);
    const promise = (() => {
      Object.defineProperty(Object.prototype, "then", {
        configurable: true,
        value: () => {
          throw new Error("poisoned then");
        },
      });
      try {
        return blob.text();
      } finally {
        Reflect.deleteProperty(Object.prototype, "then");
      }
    })();
    await expect(promise).resolves.toBe("PASS");
  });

  it("exposes WebIDL descriptor lengths", () => {
    for (const name of ["slice", "text", "bytes"]) {
      const descriptor = Object.getOwnPropertyDescriptor(NativeBlob.prototype, name);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.writable).toBe(true);
      const value = descriptor?.value;
      expect(typeof value).toBe("function");
      expect(Reflect.get(value as object, "length")).toBe(0);
      expect(Reflect.get(value as object, "name")).toBe(name);
    }
  });
});

describe("Blob and File constructors", () => {
  it("replaces unpaired surrogates without normalizing", async () => {
    await expect(constructBlob([["abc\uDC00def\uD800ghi"]]).text()).resolves.toBe(
      "abc\uFFFDdef\uFFFDghi",
    );
    await expect(constructFile([["abc\uDC00def\uD800ghi"], "n"]).text()).resolves.toBe(
      "abc\uFFFDdef\uFFFDghi",
    );
    await expect(constructBlob([["\u1F79"]]).text()).resolves.toBe("\u1F79");
  });

  it("accepts custom iterables and string objects", () => {
    const makeIterable = (): Iterable<string> => {
      const steps: IteratorResult<string>[] = [
        { done: false, value: "ab" },
        { done: false, value: "cde" },
        { done: true, value: undefined },
      ];
      let index = 0;
      return {
        [Symbol.iterator](): Iterator<string> {
          return {
            next: (): IteratorResult<string> => steps[index++] ?? { done: true, value: undefined },
          };
        },
      };
    };
    expect(constructBlob([makeIterable()]).size).toBe(5);
    expect(constructFile([makeIterable(), "n"]).size).toBe(5);
    expect(constructBlob([new String("xyz")]).size).toBe(3);
    expect(constructFile([new String("xyz"), "n"]).size).toBe(3);
  });

  it("rejects primitives even when their prototype gains an iterator", () => {
    const booleanPrototype: Record<PropertyKey, unknown> = Object.getPrototypeOf(true);
    const original = booleanPrototype[Symbol.iterator];
    booleanPrototype[Symbol.iterator] = () => ["FAIL"][Symbol.iterator]();
    try {
      expect(() => constructBlob([true])).toThrow(TypeError);
    } finally {
      if (original === undefined) Reflect.deleteProperty(booleanPrototype, Symbol.iterator);
      else booleanPrototype[Symbol.iterator] = original;
    }
    expect(() => constructBlob(["fail"])).toThrow(TypeError);
    expect(() => constructBlob([7])).toThrow(TypeError);
    expect(() => constructBlob([7n])).toThrow(TypeError);
    expect(() => constructBlob([Symbol("x")])).toThrow(TypeError);
    expect(() => constructBlob([{}])).toThrow(TypeError);
    expect(() => constructBlob([{ 0: "FAIL", length: 1 }])).toThrow(TypeError);
    expect(() => constructBlob([new Date()])).toThrow(TypeError);
    expect(() => constructBlob([/regex/])).toThrow(TypeError);
  });

  it("reflects array mutation during element conversion", () => {
    const popped = [
      {
        toString: () => {
          popped.pop();
          return "PASS";
        },
      },
      {
        toString: () => {
          throw new Error("should not convert the removed element");
        },
      },
    ];
    expect(constructBlob([popped]).size).toBe(4);

    const shifted = [
      {
        toString: () => {
          if (shifted.length === 3) return "A";
          shifted.unshift({
            toString: () => {
              throw new Error("should only access index 0 once");
            },
          });
          return "P";
        },
      },
      { toString: () => "SS" },
    ];
    expect(constructBlob([shifted]).size).toBe(4);
  });

  it("reads dictionary members in lexicographic order", () => {
    const blobAccess: string[] = [];
    constructBlob([
      [],
      {
        get endings() {
          blobAccess.push("endings");
          return "transparent";
        },
        get type() {
          blobAccess.push("type");
          return "text/plain";
        },
      },
    ]);
    expect(blobAccess).toEqual(["endings", "type"]);

    const fileAccess: string[] = [];
    constructFile([
      ["bits"],
      "dummy",
      {
        get endings() {
          fileAccess.push("endings");
          return "transparent";
        },
        get lastModified() {
          fileAccess.push("lastModified");
          return 42;
        },
        get type() {
          fileAccess.push("type");
          return "text/plain";
        },
      },
    ]);
    expect(fileAccess).toEqual(["endings", "lastModified", "type"]);
  });

  it("rejects primitive options and accepts object-ish ones", () => {
    for (const options of [123, 123.4, true, "abc"]) {
      expect(() => constructBlob([[], options])).toThrow(TypeError);
      expect(() => constructFile([["bits"], "n", options])).toThrow(TypeError);
    }
    for (const options of [null, undefined, /regex/, () => {}]) {
      expect(constructBlob([[], options]).size).toBe(0);
      expect(constructFile([["bits"], "n", options]).size).toBe(4);
    }
  });

  it("rejects symbol conversions for type, name, and slice content type", () => {
    expect(() => constructBlob([[], { type: Symbol("x") }])).toThrow(TypeError);
    expect(() => constructFile([["bits"], "n", { type: Symbol("x") }])).toThrow(TypeError);
    expect(() => constructFile([["bits"], Symbol("x")])).toThrow(TypeError);
    expect(() => sliceOf(new BlobCtor(["a"]), 0, 1, Symbol("x"))).toThrow(TypeError);
  });

  it("requires both File arguments", () => {
    expect(() => constructFile([])).toThrow(TypeError);
    expect(() => constructFile([[]])).toThrow(TypeError);
    expect(() => constructFile(["hello", "n"])).toThrow(TypeError);
    expect(() => constructFile([0, "n"])).toThrow(TypeError);
    expect(() => constructFile([null, "n"])).toThrow(TypeError);
  });

  it("normalizes the File name and lastModified", () => {
    expect(constructFile([["bits"], null]).name).toBe("null");
    expect(constructFile([["bits"], 1]).name).toBe("1");
    expect(constructFile([["bits"], "dummy", { lastModified: 42 }]).lastModified).toBe(42);
  });

  it("keeps WebIDL interface object shapes", () => {
    expect(BlobCtor.length).toBe(0);
    expect(BlobCtor.name).toBe("Blob");
    expect(Object.getOwnPropertyDescriptor(BlobCtor, "prototype")?.writable).toBe(false);
    expect(FileCtor.length).toBe(2);
    expect(FileCtor.name).toBe("File");
    expect(Object.getOwnPropertyDescriptor(FileCtor, "prototype")?.writable).toBe(false);
  });
});

describe("Blob.prototype.slice", () => {
  it("uses round-half-to-even offsets", async () => {
    const blob = new BlobCtor(["abcd"]);
    await expect(blob.slice(1.5, 3.5).text()).resolves.toBe("cd");
    await expect(blob.slice(0.5, 2.5).text()).resolves.toBe("ab");
  });

  it("clamps negative, overflowing, and inverted offsets", async () => {
    const blob = new BlobCtor(["abcd"]);
    await expect(blob.slice(-100, 100).text()).resolves.toBe("abcd");
    await expect(blob.slice(3, 1).text()).resolves.toBe("");
    await expect(blob.slice(100).text()).resolves.toBe("");
  });

  it("normalizes the content type", () => {
    const blob = new BlobCtor(["PASS"]);
    expect(sliceOf(blob, 0, 4, null).type).toBe("null");
    expect(sliceOf(blob, 0, 4, undefined).type).toBe("");
    expect(sliceOf(blob, 0, 4, "TEXT/PLAIN").type).toBe("text/plain");
    expect(sliceOf(blob, 0, 4, "te(xt/plain").type).toBe("te(xt/plain");
    expect(sliceOf(blob, 0, 4, "\x1F").type).toBe("");
    expect(sliceOf(blob, 0, 4, "\x7F").type).toBe("");
  });
});

describe("FileList", () => {
  it("exposes the WebIDL interface object", () => {
    expect(FileListCtor.length).toBe(0);
    expect(FileListCtor.name).toBe("FileList");
    expect(() => new FileListCtor()).toThrow(TypeError);
  });

  it("inherits length and item from the prototype", () => {
    const list = realm.input.files as FileListLike;
    expect(Object.getPrototypeOf(list)).toBe(FileListCtor.prototype);
    expect(Object.hasOwn(list, "length")).toBe(false);
    expect("length" in list).toBe(true);
    expect(list.length).toBe(2);
    expect(Object.hasOwn(list, "item")).toBe(false);
    expect(list.item(0)).toBeInstanceOf(NativeFile);
    expect(list.item(2)).toBeNull();
  });

  it("brand-checks the prototype operations", () => {
    const lengthGetter = Object.getOwnPropertyDescriptor(FileListCtor.prototype, "length")?.get;
    if (lengthGetter === undefined) throw new Error("FileList.prototype.length getter missing");
    expect(() => lengthGetter.call({})).toThrow(TypeError);
    expect(() => FileListCtor.prototype.item.call({}, 0)).toThrow(TypeError);
  });

  it("returns an empty list with a zero length and null item", () => {
    realm.input.files = new RawFileList([]);
    const list = realm.input.files as FileListLike;
    expect(list.length).toBe(0);
    expect(list.item(0)).toBeNull();
  });

  it("preserves FileList identity across files reads and assignment", () => {
    realm.input.files = realm.raw;
    const first = realm.input.files;
    expect(realm.input.files).toBe(first);
    expect(realm.transfer.files).toBe(first);
    realm.input.files = realm.transfer.files;
    expect(realm.input.files).toBe(first);
  });
});

describe("FileReader", () => {
  it("exposes brand-checked prototype getters", () => {
    const reader = new FileReaderCtor();
    for (const name of ["readyState", "result", "error"]) {
      const descriptor = Object.getOwnPropertyDescriptor(FileReaderCtor.prototype, name);
      expect(typeof descriptor?.get).toBe("function");
      expect(descriptor?.enumerable).toBe(true);
      expect(Object.hasOwn(reader, name)).toBe(false);
    }
    const readyStateGetter = Object.getOwnPropertyDescriptor(
      FileReaderCtor.prototype,
      "readyState",
    )?.get;
    if (readyStateGetter === undefined) throw new Error("readyState getter missing");
    expect(() => readyStateGetter.call({})).toThrow(TypeError);
  });

  it("exposes WebIDL constants on the constructor and prototype", () => {
    for (const [name, value] of [
      ["EMPTY", 0],
      ["LOADING", 1],
      ["DONE", 2],
    ] as const) {
      for (const target of [FileReaderCtor, FileReaderCtor.prototype]) {
        const descriptor = Object.getOwnPropertyDescriptor(target, name);
        expect(descriptor?.value).toBe(value);
        expect(descriptor?.writable).toBe(false);
        expect(descriptor?.enumerable).toBe(true);
        expect(descriptor?.configurable).toBe(false);
      }
    }
    expect(FileReaderCtor.length).toBe(0);
    expect(FileReaderCtor.name).toBe("FileReader");
  });

  it("throws InvalidStateError when a read is already loading", () => {
    const starters: Array<(reader: FileReaderLike, blob: Blob) => void> = [
      (reader, blob) => reader.readAsArrayBuffer(blob),
      (reader, blob) => reader.readAsBinaryString(blob),
      (reader, blob) => reader.readAsText(blob),
      (reader, blob) => reader.readAsDataURL(blob),
    ];
    for (const start of starters) {
      const reader = new FileReaderCtor();
      start(reader, new BlobCtor(["first"]));
      expect(reader.readyState).toBe(1);
      const error = captureError(() => start(reader, new BlobCtor(["second"])));
      expect(error).toMatchObject({ name: "InvalidStateError" });
      reader.abort();
    }
  });

  it("emits loadstart, load, loadend for an empty blob with no progress", async () => {
    const reader = new FileReaderCtor();
    const events = await collectEvents(reader, () => reader.readAsText(new BlobCtor([])));
    expect(events).toEqual(["loadstart", "load", "loadend"]);
  });

  it("keeps result null through loadstart and progress", async () => {
    const reader = new FileReaderCtor();
    const seen: Array<{ type: string; result: unknown; readyState: number }> = [];
    const done = new Promise<void>((resolve) => {
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        reader.addEventListener(type, () => {
          seen.push({ type, result: reader.result, readyState: reader.readyState });
          if (type === "loadend") resolve();
        });
      }
    });
    reader.readAsText(new BlobCtor(["hello"]));
    await done;
    expect(seen.map((entry) => entry.type)).toEqual(["loadstart", "progress", "load", "loadend"]);
    for (const entry of seen) {
      if (entry.type === "loadstart" || entry.type === "progress") {
        expect(entry.result).toBeNull();
        expect(entry.readyState).toBe(1);
      } else {
        expect(entry.result).toBe("hello");
        expect(entry.readyState).toBe(2);
      }
    }
  });

  it("dispatches non-bubbling, non-cancelable ProgressEvents", async () => {
    const reader = new FileReaderCtor();
    const events: Event[] = [];
    await new Promise<void>((resolve) => {
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        reader.addEventListener(type, (event) => {
          events.push(event);
          if (type === "loadend") resolve();
        });
      }
      reader.readAsText(new BlobCtor(["hello"]));
    });
    expect(events.length).toBe(4);
    for (const event of events) {
      expect(event).toBeInstanceOf(TestProgressEvent);
      expect(event.bubbles).toBe(false);
      expect(event.cancelable).toBe(false);
    }
  });

  it("suppresses the old loadend when abort starts a new read before loadstart", async () => {
    const reader = new FileReaderCtor();
    const events: string[] = [];
    for (const type of ["abort", "loadstart", "load", "loadend"]) {
      reader.addEventListener(type, () => events.push(type));
    }
    const secondDone = new Promise<void>((resolve) => {
      reader.addEventListener("loadend", () => {
        if (reader.result === "second") resolve();
      });
    });
    reader.addEventListener("abort", () => reader.readAsText(new BlobCtor(["second"])), {
      once: true,
    });
    reader.readAsText(new BlobCtor(["first"]));
    reader.abort();
    await secondDone;
    expect(events).toEqual(["abort", "loadstart", "load", "loadend"]);
  });

  it("suppresses the old loadend when abort starts a new read after loadstart", async () => {
    const reader = new FileReaderCtor();
    const events: string[] = [];
    for (const type of ["abort", "load", "loadend"]) {
      reader.addEventListener(type, () => events.push(type));
    }
    reader.addEventListener("abort", () => reader.readAsText(new BlobCtor(["second"])), {
      once: true,
    });
    const secondDone = new Promise<void>((resolve) => {
      reader.addEventListener("loadend", () => {
        if (reader.result === "second") resolve();
      });
    });
    const firstLoadstart = new Promise<void>((resolve) => {
      reader.addEventListener("loadstart", () => resolve(), { once: true });
    });
    reader.readAsText(new BlobCtor([new Uint8Array(1024 * 1024)]));
    await firstLoadstart;
    reader.abort();
    await secondDone;
    expect(events).toEqual(["abort", "load", "loadend"]);
  });

  it("suppresses the old loadend when load starts a new read", async () => {
    const reader = new FileReaderCtor();
    const events: string[] = [];
    for (const type of ["load", "loadend"]) {
      reader.addEventListener(type, () => events.push(type));
    }
    let loadCount = 0;
    reader.addEventListener("load", () => {
      loadCount += 1;
      if (loadCount === 1) reader.readAsText(new BlobCtor(["second"]));
    });
    const secondDone = new Promise<void>((resolve) => {
      reader.addEventListener("loadend", () => {
        if (reader.result === "second") resolve();
      });
    });
    reader.readAsText(new BlobCtor(["first"]));
    await secondDone;
    expect(events).toEqual(["load", "load", "loadend"]);
  });

  it("determines readAsText encoding from BOM, argument, and type charset", async () => {
    const bigEndian = [0xfe, 0xff, 0x00, 0x68, 0x00, 0x65, 0x00, 0x6c, 0x00, 0x6c, 0x00, 0x6f];
    const littleEndian = [0xff, 0xfe, 0x68, 0x00, 0x65, 0x00, 0x6c, 0x00, 0x6c, 0x00, 0x6f, 0x00];
    expect(await readText(new FileReaderCtor(), new BlobCtor([new Uint8Array(bigEndian)]))).toBe(
      "hello",
    );
    expect(await readText(new FileReaderCtor(), new BlobCtor([new Uint8Array(littleEndian)]))).toBe(
      "hello",
    );
    expect(
      await readText(
        new FileReaderCtor(),
        new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0x68])]),
      ),
    ).toBe("h");
    expect(
      await readText(
        new FileReaderCtor(),
        new BlobCtor([new Uint8Array([0x00, 0x68, 0x00, 0x69])]),
        "utf-16be",
      ),
    ).toBe("hi");
    expect(
      await readText(new FileReaderCtor(), new BlobCtor([new Uint8Array([0x68, 0xc3, 0xb6])])),
    ).toBe("h\u00f6");
  });

  it("uses the blob type charset and lets an explicit encoding override it", async () => {
    const euro = new BlobCtor([new Uint8Array([0x80])], {
      type: "text/plain;charset=windows-1252",
    });
    expect(await readText(new FileReaderCtor(), euro)).toBe("\u20ac");

    const utf8Typed = new BlobCtor([new Uint8Array([0x80])], {
      type: "text/plain;charset=utf-8",
    });
    expect(await readText(new FileReaderCtor(), utf8Typed, "windows-1252")).toBe("\u20ac");
  });

  it("reads ArrayBuffer, binary string, and data URL results", async () => {
    const buffer = await readResult(new FileReaderCtor(), (reader) =>
      reader.readAsArrayBuffer(new BlobCtor(["TEST"])),
    );
    expect(buffer).toBeInstanceOf(ArrayBuffer);
    expect(
      await readResult(new FileReaderCtor(), (reader) =>
        reader.readAsBinaryString(new BlobCtor(["PA"])),
      ),
    ).toBe("PA");
    expect(
      await readResult(new FileReaderCtor(), (reader) => reader.readAsDataURL(new BlobCtor([]))),
    ).toBe("data:application/octet-stream;base64,");
    expect(
      await readResult(new FileReaderCtor(), (reader) =>
        reader.readAsDataURL(new BlobCtor(["TEST"], { type: "text/plain" })),
      ),
    ).toBe("data:text/plain;base64,VEVTVA==");
  });

  it("abort() on EMPTY or DONE fires no events and clears the result", async () => {
    const empty = new FileReaderCtor();
    const emptyEvents: string[] = [];
    for (const type of ["abort", "loadstart", "progress", "load", "error", "loadend"]) {
      empty.addEventListener(type, () => emptyEvents.push(type));
    }
    empty.abort();
    await Promise.resolve();
    expect(emptyEvents).toEqual([]);
    expect(empty.result).toBeNull();
    expect(empty.readyState).toBe(0);

    const done = new FileReaderCtor();
    await readResult(done, (reader) => reader.readAsText(new BlobCtor(["done"])));
    const doneEvents: string[] = [];
    for (const type of ["abort", "loadstart", "progress", "load", "error", "loadend"]) {
      done.addEventListener(type, () => doneEvents.push(type));
    }
    done.abort();
    await Promise.resolve();
    expect(doneEvents).toEqual([]);
    expect(done.result).toBeNull();
    expect(done.readyState).toBe(2);
  });

  it("retains non-callable objects per LegacyTreatNonObjectAsNull and keeps listener order", async () => {
    const reader = new FileReaderCtor();
    expect(reader.onload).toBeNull();
    const sentinel = {};
    Reflect.set(reader, "onload", sentinel);
    expect(reader.onload).toBe(sentinel);
    Reflect.set(reader, "onload", "primitive");
    expect(reader.onload).toBeNull();

    const order: string[] = [];
    reader.onload = () => order.push("handler");
    reader.addEventListener("load", () => order.push("listener"));
    // Assigning a non-callable object keeps the handler slot position ahead of later listeners.
    Reflect.set(reader, "onload", sentinel);
    reader.onload = function (this: unknown) {
      order.push(this === reader ? "handler-updated" : "wrong-this");
    };
    await readResult(reader, (active) => active.readAsText(new BlobCtor(["x"])));
    expect(order).toEqual(["handler-updated", "listener"]);

    const listenerFirst: string[] = [];
    const second = new FileReaderCtor();
    second.addEventListener("load", () => listenerFirst.push("listener"));
    second.onload = function (this: unknown) {
      listenerFirst.push(this === second ? "handler" : "wrong-this");
    };
    await readResult(second, (active) => active.readAsText(new BlobCtor(["y"])));
    expect(listenerFirst).toEqual(["listener", "handler"]);
  });

  it("keeps listener order and receiver when EventTarget natively invokes on* handlers", async () => {
    class NativeOnEventTarget extends TestEventTarget {
      override dispatchEvent(event: Event): boolean {
        const handler = Reflect.get(this, `on${event.type}`);
        if (typeof handler === "function") handler.call(globalThis, event);
        return super.dispatchEvent(event);
      }
    }
    const targetGlobal: Record<PropertyKey, unknown> = {
      Blob: NativeBlob,
      File: NativeFile,
      EventTarget: NativeOnEventTarget,
      Event,
      ProgressEvent: TestProgressEvent,
      DOMException,
      btoa,
    };
    compatModule.installFileApiCompat({
      global: targetGlobal,
      EventTarget: NativeOnEventTarget,
      ProgressEvent: TestProgressEvent,
      DOMException,
    });
    const WorkerFileReader = targetGlobal.FileReader as FileReaderConstructorLike;
    const reader = new WorkerFileReader();
    const order: string[] = [];
    let seenDuringListener: unknown = null;
    reader.addEventListener("load", () => {
      order.push("listener");
      seenDuringListener = reader.onload;
    });
    const fn = function (this: unknown) {
      order.push(this === reader ? "handler" : "wrong-this");
    };
    reader.onload = fn;
    await readResult(reader, (active) => active.readAsText(new BlobCtor(["z"])));
    expect(order).toEqual(["listener", "handler"]);
    expect(seenDuringListener).toBe(fn);
  });
});

describe("negative controls", () => {
  it("keeps wrapped blobs and files on the native prototypes", () => {
    const blob = new BlobCtor(["a"]);
    expect(blob).toBeInstanceOf(NativeBlob);
    expect(blob).toBeInstanceOf(BlobCtor);
    const file = new FileCtor(["hi"], "a.txt");
    expect(file).toBeInstanceOf(NativeBlob);
    expect(file).toBeInstanceOf(NativeFile);
    expect(file).toBeInstanceOf(FileCtor);
    expect(file.name).toBe("a.txt");
  });

  it("preserves subclass state such as KsFile's __ksBits", () => {
    class SnapshotFile extends NativeFile {
      declare readonly __ksBits: string;
      constructor(
        bits: (ArrayBuffer | ArrayBufferView | string | Blob)[],
        name: string,
        options?: FileOptions,
      ) {
        super(bits, name, options);
        Object.defineProperty(this, "__ksBits", {
          value: bits.map((part) => String(part)).join(""),
          writable: false,
          enumerable: false,
          configurable: true,
        });
      }
      static override [Symbol.hasInstance](value: unknown): boolean {
        return value instanceof NativeFile;
      }
    }
    const snapshotRealm = createRealm([], SnapshotFile);
    compatModule.installFileApiCompat({ global: snapshotRealm.scope });
    const SnapshotFileCtor = snapshotRealm.scope.File as typeof File;
    const instance = new SnapshotFileCtor(["hi"], "a.txt");
    expect(instance).toBeInstanceOf(NativeFile);
    expect(instance).toBeInstanceOf(SnapshotFileCtor);
    expect(Reflect.get(instance, "__ksBits")).toBe("hi");
  });

  it("is a strict no-op when installed twice", () => {
    const before = {
      Blob: realm.scope.Blob,
      File: realm.scope.File,
      FileList: realm.scope.FileList,
      FileReader: realm.scope.FileReader,
    };
    compatModule.installFileApiCompat({ global: realm.scope });
    expect(realm.scope.Blob).toBe(before.Blob);
    expect(realm.scope.File).toBe(before.File);
    expect(realm.scope.FileList).toBe(before.FileList);
    expect(realm.scope.FileReader).toBe(before.FileReader);
  });
});
