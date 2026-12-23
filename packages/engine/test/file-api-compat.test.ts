// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// FileAPI compatibility: Blob/File conversion, Blob text/slice, and the FileReader state machine.
// page-script modules load through vi.importActual, so engine's tsconfig never type-checks them.

import { describe, expect, it, vi } from "vitest";

type ProgressInit = EventInit & { lengthComputable?: boolean; loaded?: number; total?: number };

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
    if (list !== undefined)
      this.#listeners.set(
        type,
        list.filter((record) => record.listener !== listener),
      );
  }
  dispatchEvent(event: Event): boolean {
    for (const record of this.#listeners.get(event.type)?.slice() ?? []) {
      if (record.once) this.removeEventListener(event.type, record.listener);
      record.listener.call(this, event);
    }
    return true;
  }
}

interface FileReaderLike {
  readyState: number;
  result: string | ArrayBuffer | null;
  error: Error | null;
  readAsText(blob: Blob, encoding?: string): void;
  abort(): void;
  addEventListener(
    type: string,
    listener: (event: Event) => void,
    options?: { once?: boolean },
  ): void;
}

class TestProgressEvent extends Event {
  readonly lengthComputable: boolean;
  readonly loaded: number;
  readonly total: number;
  constructor(type: string, init: ProgressInit = {}) {
    super(type, { bubbles: init.bubbles ?? false, cancelable: init.cancelable ?? false });
    this.lengthComputable = init.lengthComputable ?? false;
    this.loaded = init.loaded ?? 0;
    this.total = init.total ?? 0;
  }
}

const compatModule = (await vi.importActual("../../page-script/src/file-api-compat.ts")) as {
  installFileApiCompat(env: {
    global: Record<PropertyKey, unknown>;
    EventTarget?: new () => TestEventTarget;
    ProgressEvent?: new (type: string, init?: ProgressInit) => Event;
    DOMException?: new (message?: string, name?: string) => Error;
    queueTask?: (task: () => void) => void;
  }): void;
  clampLongLong(value: unknown): number;
  toUSVString(input: string): string;
};
const NativeBlob = Blob;
const NativeFile = File;
type FileConstructorLike = new (
  bits: (ArrayBuffer | ArrayBufferView | string | Blob)[],
  name: string,
  options?: FileOptions,
) => File;

function createRealm(fileConstructor: FileConstructorLike = NativeFile) {
  const scope: Record<PropertyKey, unknown> = {
    Blob: NativeBlob,
    File: fileConstructor,
    FileReader: undefined,
    EventTarget: TestEventTarget,
    Event: Event,
    ProgressEvent: TestProgressEvent,
    DOMException,
    btoa,
  };
  compatModule.installFileApiCompat({ global: scope });
  return scope;
}

const realm = createRealm();
const BlobCtor = realm.Blob as typeof Blob;
const FileCtor = realm.File as typeof File;
const FileReaderCtor = realm.FileReader as {
  new (): FileReaderLike;
  readonly prototype: Record<string, unknown>;
};

function constructBlob(args: unknown[]): Blob {
  return Reflect.construct(BlobCtor, args) as Blob;
}
function constructFile(args: unknown[]): File {
  return Reflect.construct(FileCtor, args) as File;
}
function sliceOf(blob: Blob, start: unknown, end: unknown, type: unknown): Blob {
  return Reflect.apply(blob.slice, blob, [start, end, type]) as Blob;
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

describe("Blob and File compatibility", () => {
  it("keeps only one leading UTF-8 BOM, does not sniff UTF-16, splits parts, and delegates under then poisoning", async () => {
    await expect(
      new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x50])]).text(),
    ).resolves.toBe("\uFEFFP");
    await expect(new BlobCtor([new Uint8Array([0xff, 0xfe, 0x50, 0x00])]).text()).resolves.toBe(
      "\uFFFD\uFFFDP\u0000",
    );
    await expect(new BlobCtor([new Uint8Array([0xfe, 0xff, 0x00, 0x50])]).text()).resolves.toBe(
      "\uFFFD\uFFFD\u0000P",
    );
    const split = new BlobCtor([
      new BlobCtor([new Uint8Array([0xef])]),
      new Uint8Array([0xbb, 0xbf, 0x50]),
    ]);
    await expect(split.text()).resolves.toBe("P");
    const blob = new BlobCtor([new Uint8Array([0xc0, 0xc1])]);
    expect(await Promise.all([blob.text(), blob.text(), blob.text()])).toEqual([
      "\uFFFD\uFFFD",
      "\uFFFD\uFFFD",
      "\uFFFD\uFFFD",
    ]);
    const poisoned = new BlobCtor(["PASS"]);
    const promise = (() => {
      Object.defineProperty(Object.prototype, "then", {
        configurable: true,
        value: () => {
          throw new Error("poisoned then");
        },
      });
      try {
        return poisoned.text();
      } finally {
        Reflect.deleteProperty(Object.prototype, "then");
      }
    })();
    await expect(promise).resolves.toBe("PASS");
  });

  it("exposes Blob method descriptors and slice rounding, clamping, and type normalization", async () => {
    for (const name of ["slice", "text"]) {
      const descriptor = Object.getOwnPropertyDescriptor(NativeBlob.prototype, name);
      expect([descriptor?.enumerable, descriptor?.configurable, descriptor?.writable]).toEqual([
        true,
        true,
        true,
      ]);
      const value = descriptor?.value;
      expect(typeof value).toBe("function");
      expect(Reflect.get(value as object, "length")).toBe(0);
      expect(Reflect.get(value as object, "name")).toBe(name);
    }
    expect([
      compatModule.clampLongLong(Number.NaN),
      compatModule.clampLongLong(Number.POSITIVE_INFINITY),
    ]).toEqual([0, 9007199254740991]);
    expect(() => compatModule.clampLongLong(Symbol("x"))).toThrow(TypeError);
    expect(compatModule.toUSVString("abc\uDC00")).toBe("abc\uFFFD");
    const blob = new BlobCtor(["abcd"]);
    await expect(blob.slice(1.5, 3.5).text()).resolves.toBe("cd");
    await expect(blob.slice(0.5, 2.5).text()).resolves.toBe("ab");
    await expect(blob.slice(-100, 100).text()).resolves.toBe("abcd");
    await expect(blob.slice(3, 1).text()).resolves.toBe("");
    await expect(blob.slice(100).text()).resolves.toBe("");
    const typed = new BlobCtor(["PASS"]);
    expect(
      [null, undefined, "TEXT/PLAIN", "te(xt/plain", "\x1F", "\x7F"].map(
        (type) => sliceOf(typed, 0, 4, type).type,
      ),
    ).toEqual(["null", "", "text/plain", "te(xt/plain", "", ""]);
  });

  it("converts File strings and iterables, rejects bad parts, and tracks array mutation", async () => {
    await expect(constructFile([["abc\uDC00def\uD800ghi"], "n"]).text()).resolves.toBe(
      "abc\uFFFDdef\uFFFDghi",
    );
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
    expect([
      constructFile([makeIterable(), "n"]).size,
      constructFile([new String("xyz"), "n"]).size,
    ]).toEqual([5, 3]);
    for (const value of [
      "fail",
      7,
      7n,
      Symbol("x"),
      {},
      { 0: "FAIL", length: 1 },
      new Date(),
      /regex/,
    ]) {
      expect(() => constructBlob([value])).toThrow(TypeError);
    }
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
  });

  it("reads dictionary members in order, validates options, and keeps interface shapes", () => {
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
    for (const options of [123, 123.4, true, "abc"]) {
      expect(() => constructBlob([[], options])).toThrow(TypeError);
      expect(() => constructFile([["bits"], "n", options])).toThrow(TypeError);
    }
    for (const options of [null, undefined, /regex/, () => {}]) {
      expect([
        constructBlob([[], options]).size,
        constructFile([["bits"], "n", options]).size,
      ]).toEqual([0, 4]);
    }
    expect(() => constructBlob([[], { type: Symbol("x") }])).toThrow(TypeError);
    expect(() => constructFile([["bits"], "n", { type: Symbol("x") }])).toThrow(TypeError);
    expect(() => constructFile([["bits"], Symbol("x")])).toThrow(TypeError);
    expect(() => sliceOf(new BlobCtor(["a"]), 0, 1, Symbol("x"))).toThrow(TypeError);
    for (const args of [[], [[]], ["hello", "n"], [0, "n"], [null, "n"]]) {
      expect(() => constructFile(args)).toThrow(TypeError);
    }
    expect([
      constructFile([["bits"], null]).name,
      constructFile([["bits"], 1]).name,
      constructFile([["bits"], "dummy", { lastModified: 42 }]).lastModified,
    ]).toEqual(["null", "1", 42]);
    expect([BlobCtor.length, BlobCtor.name, FileCtor.length, FileCtor.name]).toEqual([
      0,
      "Blob",
      2,
      "File",
    ]);
    expect([
      Object.getOwnPropertyDescriptor(BlobCtor, "prototype")?.writable,
      Object.getOwnPropertyDescriptor(FileCtor, "prototype")?.writable,
    ]).toEqual([false, false]);
  });
});

describe("FileReader", () => {
  it("emits ordered non-bubbling ProgressEvents and keeps result null until load", async () => {
    const reader = new FileReaderCtor();
    const seen: Array<{ type: string; result: unknown; readyState: number; event: Event }> = [];
    const done = new Promise<void>((resolve) => {
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        reader.addEventListener(type, (event) => {
          seen.push({ type, result: reader.result, readyState: reader.readyState, event });
          if (type === "loadend") resolve();
        });
      }
    });
    reader.readAsText(new BlobCtor(["hello"]));
    await done;
    expect(seen.map((entry) => entry.type)).toEqual(["loadstart", "progress", "load", "loadend"]);
    for (const entry of seen) {
      expect(entry.event).toBeInstanceOf(TestProgressEvent);
      expect([entry.event.bubbles, entry.event.cancelable]).toEqual([false, false]);
      if (entry.type === "loadstart" || entry.type === "progress")
        expect([entry.result, entry.readyState]).toEqual([null, 1]);
      else expect([entry.result, entry.readyState]).toEqual(["hello", 2]);
    }
  });

  it("reports the blob size as the progress total from loadstart on", async () => {
    const reader = new FileReaderCtor();
    const seen: Array<[string, boolean, number, number]> = [];
    const done = new Promise<void>((resolve) => {
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        reader.addEventListener(type, (event) => {
          const progress = event as TestProgressEvent;
          seen.push([type, progress.lengthComputable, progress.loaded, progress.total]);
          if (type === "loadend") resolve();
        });
      }
    });
    reader.readAsText(new BlobCtor(["hello"]));
    await done;
    expect(seen).toEqual([
      ["loadstart", true, 0, 5],
      ["progress", true, 5, 5],
      ["load", true, 5, 5],
      ["loadend", true, 5, 5],
    ]);
  });

  it("suppresses stale events when abort or load starts a new read", async () => {
    const abortReader = new FileReaderCtor();
    const abortEvents: string[] = [];
    for (const type of ["abort", "loadstart", "load", "loadend"])
      abortReader.addEventListener(type, () => abortEvents.push(type));
    const secondDone = new Promise<void>((resolve) => {
      abortReader.addEventListener("loadend", () => {
        if (abortReader.result === "second") resolve();
      });
    });
    abortReader.addEventListener("abort", () => abortReader.readAsText(new BlobCtor(["second"])), {
      once: true,
    });
    abortReader.readAsText(new BlobCtor(["first"]));
    abortReader.abort();
    await secondDone;
    expect(abortEvents).toEqual(["abort", "loadstart", "load", "loadend"]);

    const lateReader = new FileReaderCtor();
    const lateEvents: string[] = [];
    for (const type of ["abort", "load", "loadend"])
      lateReader.addEventListener(type, () => lateEvents.push(type));
    lateReader.addEventListener("abort", () => lateReader.readAsText(new BlobCtor(["second"])), {
      once: true,
    });
    const lateDone = new Promise<void>((resolve) => {
      lateReader.addEventListener("loadend", () => {
        if (lateReader.result === "second") resolve();
      });
    });
    const firstLoadstart = new Promise<void>((resolve) => {
      lateReader.addEventListener("loadstart", () => resolve(), { once: true });
    });
    lateReader.readAsText(new BlobCtor([new Uint8Array(1024 * 1024)]));
    await firstLoadstart;
    lateReader.abort();
    await lateDone;
    expect(lateEvents).toEqual(["abort", "load", "loadend"]);

    const loadReader = new FileReaderCtor();
    const loadEvents: string[] = [];
    for (const type of ["load", "loadend"])
      loadReader.addEventListener(type, () => loadEvents.push(type));
    let loadCount = 0;
    loadReader.addEventListener("load", () => {
      loadCount += 1;
      if (loadCount === 1) loadReader.readAsText(new BlobCtor(["second"]));
    });
    const loadDone = new Promise<void>((resolve) => {
      loadReader.addEventListener("loadend", () => {
        if (loadReader.result === "second") resolve();
      });
    });
    loadReader.readAsText(new BlobCtor(["first"]));
    await loadDone;
    expect(loadEvents).toEqual(["load", "load", "loadend"]);
  });

  it("determines readAsText encoding", async () => {
    const littleEndian = [0xff, 0xfe, 0x68, 0x00, 0x65, 0x00, 0x6c, 0x00, 0x6c, 0x00, 0x6f, 0x00];
    expect(await readText(new FileReaderCtor(), new BlobCtor([new Uint8Array(littleEndian)]))).toBe(
      "hello",
    );
    expect(
      await readText(
        new FileReaderCtor(),
        new BlobCtor([new Uint8Array([0x00, 0x68, 0x00, 0x69])]),
        "utf-16be",
      ),
    ).toBe("hi");
    const euro = new BlobCtor([new Uint8Array([0x80])], {
      type: "text/plain;charset=windows-1252",
    });
    expect(await readText(new FileReaderCtor(), euro)).toBe("\u20ac");
  });

  it("runs an onload handler once on a runtime EventTarget that calls on<type> properties", async () => {
    // The runtime EventTarget invokes a callable onload property itself during dispatch, so the
    // handler must not also be registered as a listener.
    const scope: Record<PropertyKey, unknown> = {
      Blob: NativeBlob,
      File: NativeFile,
      FileReader: undefined,
      EventTarget,
      Event: Event,
      ProgressEvent: TestProgressEvent,
      DOMException,
      btoa,
    };
    compatModule.installFileApiCompat({ global: scope });
    const NativeReader = scope.FileReader as {
      new (): FileReaderLike & { onload: unknown };
    };
    const reader = new NativeReader();
    let calls = 0;
    reader.onload = (): void => {
      calls += 1;
    };
    await new Promise<void>((resolve) => {
      reader.addEventListener("loadend", () => resolve(), { once: true });
      reader.readAsText(new BlobCtor(["hello"]));
    });
    expect(reader.result).toBe("hello");
    expect(calls).toBe(1);
  });
});

describe("negative controls", () => {
  it("keeps native prototypes, subclass state, and idempotent installation", () => {
    const blob = new BlobCtor(["a"]);
    expect([blob instanceof NativeBlob, blob instanceof BlobCtor]).toEqual([true, true]);
    class SnapshotFile extends NativeFile {
      declare readonly __ksBits: string;
      constructor(bits: (ArrayBuffer | ArrayBufferView | string | Blob)[], name: string) {
        super(bits, name);
        Object.defineProperty(this, "__ksBits", { value: "hi", configurable: true });
      }
    }
    const snapshotRealm = createRealm(SnapshotFile);
    const SnapshotFileCtor = snapshotRealm.File as typeof File;
    const instance = new SnapshotFileCtor(["hi"], "a.txt");
    expect([
      instance instanceof NativeFile,
      instance instanceof SnapshotFileCtor,
      Reflect.get(instance, "__ksBits"),
    ]).toEqual([true, true, "hi"]);
    const before = [realm.Blob, realm.File, realm.FileReader];
    compatModule.installFileApiCompat({ global: realm });
    expect([realm.Blob, realm.File, realm.FileReader]).toEqual(before);
  });
});
