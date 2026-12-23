// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Clipboard compatibility tests: WebIDL shape, ClipboardItem/supports rules, async round-trips,
// synthetic events, and the negative controls for insecure contexts, permissions, focus, the
// per-origin LRU, the byte cap, and Object.prototype.then pollution.

import { beforeEach, describe, expect, it } from "vitest";

import {
  installClipboardCompat,
  resetClipboardStore,
} from "../../page-script/src/clipboard-compat.js";
import type {
  ClipboardBlobLike,
  ClipboardCompatEnv,
  ClipboardCompatHandle,
  ClipboardEventLike,
} from "../../page-script/src/clipboard-compat.js";

class TestEventTarget {
  readonly #listeners = new Map<string, unknown[]>();

  addEventListener(type: string, listener: unknown): void {
    const list = this.#listeners.get(type);
    if (list === undefined) this.#listeners.set(type, [listener]);
    else list.push(listener);
  }

  removeEventListener(type: string, listener: unknown): void {
    const list = this.#listeners.get(type);
    if (list === undefined) return;
    this.#listeners.set(
      type,
      list.filter((entry) => entry !== listener),
    );
  }

  dispatchEvent(event: unknown): boolean {
    if (typeof event !== "object" || event === null) return false;
    const type = Reflect.get(event, "type");
    if (typeof type !== "string") return false;
    const list = this.#listeners.get(type);
    if (list === undefined) return true;
    for (const listener of list.slice()) {
      if (typeof listener === "function") Reflect.apply(listener, this, [event]);
    }
    return true;
  }
}

class TestEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly composed: boolean;
  readonly isTrusted = false;

  constructor(
    type: string,
    init?: { bubbles?: boolean; cancelable?: boolean; composed?: boolean },
  ) {
    this.type = type;
    this.bubbles = init?.bubbles === true;
    this.cancelable = init?.cancelable === true;
    this.composed = init?.composed === true;
  }
}

class TestDataTransfer {}

class TestBlob implements ClipboardBlobLike {
  readonly #blob: Blob;

  constructor(
    parts?: readonly (string | ArrayBuffer | ArrayBufferView | ClipboardBlobLike)[],
    options?: { type?: string },
  ) {
    const blobParts: Array<string | ArrayBuffer | ArrayBufferView> = [];
    for (const part of parts ?? []) {
      if (typeof part === "string") blobParts.push(part);
      else if (part instanceof ArrayBuffer) blobParts.push(part);
      else if (ArrayBuffer.isView(part)) blobParts.push(part);
      else throw new TypeError("TestBlob only accepts binary parts");
    }
    this.#blob = new Blob(blobParts, options);
  }

  get size(): number {
    return this.#blob.size;
  }

  get type(): string {
    return this.#blob.type;
  }

  text(): Promise<string> {
    return this.#blob.text();
  }

  arrayBuffer(): Promise<ArrayBuffer> {
    return this.#blob.arrayBuffer();
  }
}

interface NavigatorLike {
  clipboard?: object;
}

interface ClipboardLike {
  read(): Promise<object[]>;
  readText(): Promise<string>;
  write(data?: unknown): Promise<undefined>;
  writeText(data?: unknown): Promise<undefined>;
  addEventListener(type: string, listener: unknown): void;
}

interface ClipboardItemLike {
  readonly types: readonly string[];
  readonly presentationStyle: string;
  getType(type?: unknown): Promise<ClipboardBlobLike>;
}

type PermissionState = "granted" | "denied" | "prompt";

interface RealmOptions {
  readonly secure?: boolean;
  readonly origin?: string;
  readonly permission?: PermissionState;
  readonly focused?: boolean;
}

interface TestRealm {
  readonly handle: ClipboardCompatHandle;
  readonly navigator: NavigatorLike;
  readonly globalObject: Record<PropertyKey, unknown>;
  setOrigin(origin: string): void;
  setPermission(permission: PermissionState): void;
  setFocused(focused: boolean): void;
}

function createRealm(options: RealmOptions = {}): TestRealm {
  const globalObject: Record<PropertyKey, unknown> = {};
  const navigatorPrototype: object = {};
  const navigator: NavigatorLike = Object.create(navigatorPrototype);
  let origin = options.origin ?? "https://example.test";
  let permission: PermissionState = options.permission ?? "granted";
  let focused = options.focused ?? true;
  const env: ClipboardCompatEnv = {
    global: globalObject,
    navigator,
    navigatorProto: navigatorPrototype,
    EventTarget: TestEventTarget,
    Event: TestEvent,
    Blob: TestBlob,
    DataTransfer: TestDataTransfer,
    DOMException,
    isSecureContext: options.secure ?? true,
    getOrigin: () => origin,
    isDocumentFocused: () => focused,
    queryPermission: () => permission,
  };
  const handle = installClipboardCompat(env);
  return {
    handle,
    navigator,
    globalObject,
    setOrigin(value: string): void {
      origin = value;
    },
    setPermission(value: PermissionState): void {
      permission = value;
    },
    setFocused(value: boolean): void {
      focused = value;
    },
  };
}

function requireClipboard(handle: ClipboardCompatHandle): ClipboardLike {
  const clipboard = handle.clipboard;
  if (clipboard === null) throw new Error("Clipboard is not installed");
  return clipboard as ClipboardLike;
}

function requireClipboardConstructor(handle: ClipboardCompatHandle): Function {
  const constructor = handle.Clipboard;
  if (constructor === null) throw new Error("Clipboard is not installed");
  return constructor;
}

function requireClipboardItemConstructor(handle: ClipboardCompatHandle): Function {
  const constructor = handle.ClipboardItem;
  if (constructor === null) throw new Error("ClipboardItem is not installed");
  return constructor;
}

function makeItem(handle: ClipboardCompatHandle, items: object): ClipboardItemLike {
  const constructor = requireClipboardItemConstructor(handle);
  const item: ClipboardItemLike = Reflect.construct(constructor, [items]);
  return item;
}

function supportsOf(handle: ClipboardCompatHandle): (...args: unknown[]) => boolean {
  const constructor = requireClipboardItemConstructor(handle);
  const supports = Reflect.get(constructor, "supports");
  if (typeof supports !== "function") throw new Error("ClipboardItem.supports is missing");
  return (...args: unknown[]): boolean => Reflect.apply(supports, constructor, args);
}

function functionLength(target: object, name: string | symbol): number {
  const value = Reflect.get(target, name);
  if (typeof value !== "function") return -1;
  const length = Reflect.get(value, "length");
  return typeof length === "number" ? length : -1;
}

const SUPPORTS_CASES: ReadonlyArray<readonly [string, boolean]> = [
  ["text/plain", true],
  ["text/html", true],
  ["image/png", true],
  ["text/uri-list", true],
  ["image/svg+xml", true],
  ["web foo/bar", true],
  ["web text/html", true],
  ["text/plain;foo=1", false],
  ["web foo/bar;foo=1", false],
  ["web ", false],
  ["web", false],
  ["web foo", false],
  ["foo/bar", false],
  ["weB text/html", false],
  [" web text/html", false],
  ["not a/real type", false],
  ["", false],
  [" ", false],
];

beforeEach(() => {
  resetClipboardStore();
});

describe("Clipboard exposure and WebIDL shape", () => {
  it("installs a SameObject Clipboard that extends EventTarget", () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const constructor = requireClipboardConstructor(realm.handle);
    expect(realm.navigator.clipboard).toBe(clipboard);
    expect(realm.navigator.clipboard).toBe(realm.navigator.clipboard);
    expect(clipboard instanceof constructor).toBe(true);
    expect(clipboard instanceof TestEventTarget).toBe(true);
    expect(Reflect.get(constructor.prototype, Symbol.toStringTag)).toBe("Clipboard");
    expect(() => Reflect.construct(constructor, [])).toThrow(TypeError);
  });

  it("rejects receivers without the internal slot", async () => {
    const realm = createRealm();
    const clipboardConstructor = requireClipboardConstructor(realm.handle);
    const readText = Reflect.get(clipboardConstructor.prototype, "readText");
    await expect(Reflect.apply(readText, {}, [])).rejects.toThrow("Illegal invocation");

    const itemConstructor = requireClipboardItemConstructor(realm.handle);
    const typesGetter = Object.getOwnPropertyDescriptor(itemConstructor.prototype, "types")?.get;
    if (typesGetter === undefined) throw new Error("types getter is missing");
    expect(() => Reflect.apply(typesGetter, {}, [])).toThrow("Illegal invocation");

    const clipboardDataGetter = Object.getOwnPropertyDescriptor(
      realm.handle.ClipboardEvent.prototype,
      "clipboardData",
    )?.get;
    if (clipboardDataGetter === undefined) throw new Error("clipboardData getter is missing");
    expect(() => Reflect.apply(clipboardDataGetter, {}, [])).toThrow("Illegal invocation");
  });

  it("declares the WebIDL lengths", () => {
    const realm = createRealm();
    const itemConstructor = requireClipboardItemConstructor(realm.handle);
    const clipboardConstructor = requireClipboardConstructor(realm.handle);
    expect(Reflect.get(itemConstructor, "length")).toBe(1);
    expect(functionLength(itemConstructor.prototype, "getType")).toBe(1);
    expect(functionLength(itemConstructor, "supports")).toBe(1);
    expect(functionLength(clipboardConstructor.prototype, "write")).toBe(1);
    expect(functionLength(clipboardConstructor.prototype, "writeText")).toBe(1);
    expect(functionLength(clipboardConstructor.prototype, "read")).toBe(0);
    expect(functionLength(clipboardConstructor.prototype, "readText")).toBe(0);
    expect(Reflect.get(realm.handle.ClipboardEvent, "length")).toBe(1);
    expect(Reflect.get(realm.handle.ClipboardChangeEvent, "length")).toBe(1);
  });
});

describe("ClipboardItem and supports()", () => {
  it("matches every WPT supports() case", () => {
    const realm = createRealm();
    const supports = supportsOf(realm.handle);
    for (const [type, expected] of SUPPORTS_CASES) {
      expect(supports(type), `supports(${JSON.stringify(type)})`).toBe(expected);
    }
    expect(() => supports()).toThrow(TypeError);
  });

  it("validates construction inputs", () => {
    const realm = createRealm();
    const constructor = requireClipboardItemConstructor(realm.handle);
    const blob = new Blob(["hello"], { type: "text/plain" });
    expect(() => Reflect.construct(constructor, [{ "text/plain": blob }])).not.toThrow();
    expect(() => Reflect.construct(constructor, [{}])).toThrow(TypeError);
    expect(() => Reflect.construct(constructor, [null])).toThrow(TypeError);
    expect(() => Reflect.construct(constructor, [])).toThrow(TypeError);
    expect(() => Reflect.construct(constructor, [blob])).toThrow(TypeError);
    expect(() => Reflect.construct(constructor, [{ "not a/real type": blob }])).toThrow(TypeError);
    expect(() => Reflect.construct(constructor, [{ "web notarealtype": blob }])).toThrow(TypeError);
    expect(() =>
      Reflect.construct(constructor, [{ "text/plain": blob }, { presentationStyle: "bogus" }]),
    ).toThrow(TypeError);
  });

  it("freezes types in insertion order and defaults presentationStyle", () => {
    const realm = createRealm();
    const item = makeItem(realm.handle, {
      "text/plain": new Blob(["a"]),
      "application/abc": new Blob(["b"]),
      "web application/abc": new Blob(["c"]),
    });
    expect(item.types).toEqual(["text/plain", "application/abc", "web application/abc"]);
    expect(Object.isFrozen(item.types)).toBe(true);
    expect(item.presentationStyle).toBe("unspecified");
    const styled: ClipboardItemLike = Reflect.construct(
      requireClipboardItemConstructor(realm.handle),
      [{ "text/plain": new Blob(["a"]) }, { presentationStyle: "inline" }],
    );
    expect(styled.presentationStyle).toBe("inline");
  });

  it("resolves Blob, DOMString, and promise representations", async () => {
    const realm = createRealm();
    const item = makeItem(realm.handle, {
      "text/plain": new Blob(["hello"], { type: "text/plain" }),
      "application/abc": "abc",
      "web text/plain": Promise.resolve("web"),
      "text/html": Promise.resolve(new Blob(["<p>x</p>"], { type: "text/html" })),
    });
    const fromBlob = await item.getType("text/plain");
    expect(fromBlob).toBeInstanceOf(Blob);
    expect(await fromBlob.text()).toBe("hello");
    const fromString = await item.getType("application/abc");
    expect(fromString.type).toBe("application/abc");
    expect(await fromString.text()).toBe("abc");
    const fromPromiseString = await item.getType("web text/plain");
    expect(fromPromiseString.type).toBe("web text/plain");
    expect(await fromPromiseString.text()).toBe("web");
    const fromPromiseBlob = await item.getType("text/html");
    expect(await fromPromiseBlob.text()).toBe("<p>x</p>");
  });

  it("rejects getType for absent and invalid types", async () => {
    const realm = createRealm();
    const item = makeItem(realm.handle, { "text/plain": new Blob(["hello"]) });
    await expect(item.getType("web text/plain")).rejects.toHaveProperty("name", "NotFoundError");
    await expect(item.getType("not a/real type")).rejects.toThrow(TypeError);
    await expect(item.getType()).rejects.toThrow(TypeError);
  });
});

describe("async read and write", () => {
  it("round-trips non-Latin1 text through writeText and readText", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    await clipboard.writeText("hello データ");
    await expect(clipboard.readText()).resolves.toBe("hello データ");
    const items = await clipboard.read();
    expect(items).toHaveLength(1);
    const first = items[0];
    if (first === undefined) throw new Error("expected a ClipboardItem");
    expect(Reflect.get(first, "types")).toEqual(["text/plain"]);
  });

  it("round-trips text, html, png, and web custom representations", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const item = makeItem(realm.handle, {
      "text/plain": new Blob(["plain"], { type: "text/plain" }),
      "text/html": new Blob(["<b>bold</b>"], { type: "text/html" }),
      "image/png": new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: "image/png" }),
      "web application/x-custom": new Blob(["custom"], { type: "web application/x-custom" }),
    });
    await clipboard.write([item]);
    await expect(clipboard.readText()).resolves.toBe("plain");
    const items = await clipboard.read();
    const first = items[0];
    if (first === undefined) throw new Error("expected a ClipboardItem");
    expect(Reflect.get(first, "types")).toEqual([
      "text/plain",
      "text/html",
      "image/png",
      "web application/x-custom",
    ]);
  });

  it("rejects invalid write arguments", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const item1 = makeItem(realm.handle, { "text/plain": new Blob(["a"]) });
    const item2 = makeItem(realm.handle, { "text/plain": new Blob(["b"]) });
    await expect(clipboard.write([item1, item2])).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.write()).rejects.toThrow(TypeError);
    await expect(clipboard.write(null)).rejects.toThrow(TypeError);
    await expect(clipboard.write("Bad string")).rejects.toThrow(TypeError);
    await expect(clipboard.write(new Blob(["a"]))).rejects.toThrow(TypeError);
    await expect(clipboard.writeText()).rejects.toThrow(TypeError);
    await expect(
      clipboard.write([makeItem(realm.handle, { "image/png": "not an image" })]),
    ).rejects.toThrow(TypeError);
  });

  it("dispatches clipboardchange with frozen types and increasing changeId", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const events: Array<Record<string, unknown>> = [];
    clipboard.addEventListener("clipboardchange", (event: unknown) => {
      if (typeof event !== "object" || event === null) return;
      events.push({
        type: Reflect.get(event, "type"),
        types: Reflect.get(event, "types"),
        changeId: Reflect.get(event, "changeId"),
      });
    });
    await clipboard.writeText("one");
    await clipboard.writeText("two");
    expect(events.map((event) => event.type)).toEqual(["clipboardchange", "clipboardchange"]);
    expect(events.map((event) => event.types)).toEqual([["text/plain"], ["text/plain"]]);
    expect(events.map((event) => event.changeId)).toEqual([1n, 2n]);
    expect(Object.isFrozen(events[0]?.types)).toBe(true);
  });
});

describe("ClipboardEvent and ClipboardChangeEvent", () => {
  it("defaults synthetic clipboard events to uncomposed with null data", () => {
    const realm = createRealm();
    for (const type of ["copy", "cut", "paste"]) {
      const event: ClipboardEventLike = Reflect.construct(realm.handle.ClipboardEvent, [
        type,
        { bubbles: true, cancelable: true },
      ]);
      expect(event.type).toBe(type);
      expect(event.bubbles).toBe(true);
      expect(event.cancelable).toBe(true);
      expect(event.composed).toBe(false);
      expect(Reflect.get(event, "clipboardData")).toBeNull();
      expect(Reflect.get(event, "isTrusted")).toBe(false);
    }
  });

  it("honors an explicit composed flag and validates clipboardData", () => {
    const realm = createRealm();
    const composed: ClipboardEventLike = Reflect.construct(realm.handle.ClipboardEvent, [
      "copy",
      { composed: true },
    ]);
    expect(composed.composed).toBe(true);
    const dataTransfer = new TestDataTransfer();
    const withData: ClipboardEventLike = Reflect.construct(realm.handle.ClipboardEvent, [
      "copy",
      { clipboardData: dataTransfer },
    ]);
    expect(Reflect.get(withData, "clipboardData")).toBe(dataTransfer);
    expect(() =>
      Reflect.construct(realm.handle.ClipboardEvent, ["copy", { clipboardData: {} }]),
    ).toThrow(TypeError);
  });

  it("reads ClipboardChangeEvent types and changeId", () => {
    const realm = createRealm();
    const event = Reflect.construct(realm.handle.ClipboardChangeEvent, [
      "clipboardchange",
      { types: ["text/plain", "text/html"], changeId: 7 },
    ]);
    expect(Reflect.get(event, "types")).toEqual(["text/plain", "text/html"]);
    expect(Object.isFrozen(Reflect.get(event, "types"))).toBe(true);
    expect(Reflect.get(event, "changeId")).toBe(7n);
    const defaults = Reflect.construct(realm.handle.ClipboardChangeEvent, ["x"]);
    expect(Reflect.get(defaults, "types")).toEqual([]);
    expect(Reflect.get(defaults, "changeId")).toBe(0n);
  });
});

describe("negative controls and bounds", () => {
  it("exposes only the event constructors outside a secure context", () => {
    const realm = createRealm({ secure: false });
    expect(realm.navigator.clipboard).toBeUndefined();
    expect(realm.globalObject.Clipboard).toBeUndefined();
    expect(realm.globalObject.ClipboardItem).toBeUndefined();
    expect(realm.handle.Clipboard).toBeNull();
    expect(realm.handle.ClipboardItem).toBeNull();
    expect(realm.handle.clipboard).toBeNull();
    expect(realm.globalObject.ClipboardEvent).toBe(realm.handle.ClipboardEvent);
    expect(realm.globalObject.ClipboardChangeEvent).toBe(realm.handle.ClipboardChangeEvent);
  });

  it("rejects access when the permission is denied without changing stored data", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    await clipboard.writeText("kept");
    realm.setPermission("denied");
    await expect(clipboard.writeText("nope")).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(
      clipboard.write([makeItem(realm.handle, { "text/plain": new Blob(["nope"]) })]),
    ).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.read()).rejects.toHaveProperty("name", "NotAllowedError");
    realm.setPermission("granted");
    await expect(clipboard.readText()).resolves.toBe("kept");
  });

  it("rejects access while the document is unfocused", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    await clipboard.writeText("kept");
    realm.setFocused(false);
    await expect(clipboard.writeText("nope")).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    realm.setFocused(true);
    await expect(clipboard.readText()).resolves.toBe("kept");
  });

  it("fails closed on prompt permission for read and requires activation for write", async () => {
    let activated = false;
    const globalObject: Record<PropertyKey, unknown> = {};
    const navigatorPrototype = {};
    const navigator = Object.create(navigatorPrototype) as Record<PropertyKey, unknown>;
    const handle = installClipboardCompat({
      global: globalObject,
      navigator,
      navigatorProto: navigatorPrototype,
      EventTarget: TestEventTarget,
      Event: TestEvent,
      Blob: TestBlob,
      DataTransfer: TestDataTransfer,
      DOMException,
      isSecureContext: true,
      getOrigin: () => "https://prompt.test",
      isDocumentFocused: () => true,
      queryPermission: () => "prompt",
      hasUserActivation: () => activated,
    });
    const clipboard = requireClipboard(handle);
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.read()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.writeText("blocked")).rejects.toHaveProperty("name", "NotAllowedError");
    activated = true;
    await expect(clipboard.writeText("allowed")).resolves.toBeUndefined();
    // Read stays rejected under "prompt" even with user activation.
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    handle.reset();
  });

  it("isolates clipboard data per origin", async () => {
    const realm = createRealm({ origin: "https://a.test" });
    const clipboard = requireClipboard(realm.handle);
    await clipboard.writeText("from a");
    realm.setOrigin("https://b.test");
    await expect(clipboard.readText()).resolves.toBe("");
    await clipboard.writeText("from b");
    realm.setOrigin("https://a.test");
    await expect(clipboard.readText()).resolves.toBe("from a");
    realm.setOrigin("https://b.test");
    await expect(clipboard.readText()).resolves.toBe("from b");
  });

  it("evicts the oldest origin past the LRU cap", async () => {
    const realm = createRealm({ origin: "origin-0" });
    const clipboard = requireClipboard(realm.handle);
    for (let index = 0; index < 65; index += 1) {
      realm.setOrigin(`origin-${index}`);
      await clipboard.writeText(`text-${index}`);
    }
    realm.setOrigin("origin-0");
    await expect(clipboard.readText()).resolves.toBe("");
    realm.setOrigin("origin-64");
    await expect(clipboard.readText()).resolves.toBe("text-64");
    realm.setOrigin("origin-1");
    await expect(clipboard.readText()).resolves.toBe("text-1");
  });

  it("rejects payloads over the byte cap with QuotaExceededError", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const oversized = "a".repeat(16 * 1024 * 1024 + 1);
    await expect(clipboard.writeText(oversized)).rejects.toHaveProperty(
      "name",
      "QuotaExceededError",
    );
    await expect(clipboard.readText()).resolves.toBe("");
  });

  it("is not trapped by Object.prototype.then", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm.handle);
    const item = makeItem(realm.handle, { "text/plain": "polluted" });
    Object.defineProperty(Object.prototype, "then", {
      configurable: true,
      value: (): never => {
        throw new Error("then trap");
      },
    });
    try {
      const written = await clipboard.writeText("polluted text");
      expect(written).toBeUndefined();
      const text = await clipboard.readText();
      expect(text).toBe("polluted text");
      let invalidRejected = false;
      try {
        await item.getType("not a/real type");
      } catch (error) {
        invalidRejected = error instanceof TypeError;
      }
      expect(invalidRejected).toBe(true);
      let missingRejected = false;
      try {
        await clipboard.writeText();
      } catch (error) {
        missingRejected = error instanceof TypeError;
      }
      expect(missingRejected).toBe(true);
    } finally {
      Reflect.deleteProperty(Object.prototype, "then");
    }
  });

  it("clears stored data with resetClipboardStore and handle.reset", async () => {
    const realm = createRealm({ origin: "https://a.test" });
    const clipboard = requireClipboard(realm.handle);
    await clipboard.writeText("a");
    resetClipboardStore("https://a.test");
    await expect(clipboard.readText()).resolves.toBe("");
    await clipboard.writeText("b");
    realm.handle.reset();
    await expect(clipboard.readText()).resolves.toBe("");
    await clipboard.writeText("c");
    resetClipboardStore();
    await expect(clipboard.readText()).resolves.toBe("");
  });
});
