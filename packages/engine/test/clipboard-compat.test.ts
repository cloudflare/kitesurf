// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";

import {
  installClipboardCompat,
  resetClipboardStore,
  type ClipboardCompatEnv,
} from "../../page-script/src/clipboard-compat.js";

class TestDataTransfer {}

class TestBlob extends Blob {
  constructor(
    parts?: readonly (string | ArrayBuffer | ArrayBufferView)[],
    options?: { type?: string },
  ) {
    super(parts ? [...parts] : [], options);
  }
}

interface ClipboardLike {
  read(): Promise<object[]>;
  readText(): Promise<string>;
  write(data?: unknown): Promise<undefined>;
  writeText(data?: unknown): Promise<undefined>;
  addEventListener(type: string, listener: unknown): void;
}

interface ItemLike {
  readonly types: readonly string[];
  readonly presentationStyle: string;
  getType(type?: unknown): Promise<Blob>;
}

type PermissionState = "granted" | "denied" | "prompt";

interface TestRealm {
  readonly handle: ReturnType<typeof installClipboardCompat>;
  readonly navigator: { clipboard?: object };
  readonly globalObject: Record<PropertyKey, unknown>;
  setOrigin(origin: string): void;
  setPermission(permission: PermissionState): void;
  setFocused(focused: boolean): void;
}

function createRealm(
  options: {
    secure?: boolean;
    origin?: string;
    permission?: PermissionState;
    focused?: boolean;
  } = {},
): TestRealm {
  const globalObject: Record<PropertyKey, unknown> = {};
  const navigatorPrototype: object = {};
  const navigator: { clipboard?: object } = Object.create(navigatorPrototype);
  let origin = options.origin ?? "https://example.test";
  let permission = options.permission ?? "granted";
  let focused = options.focused ?? true;
  const env: ClipboardCompatEnv = {
    global: globalObject,
    navigator,
    navigatorProto: navigatorPrototype,
    EventTarget,
    Event,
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

function requireClipboard(realm: TestRealm): ClipboardLike {
  const clipboard = realm.navigator.clipboard;
  if (clipboard === undefined) throw new Error("Clipboard is not installed");
  return clipboard as ClipboardLike;
}

function ctorOf(realm: TestRealm, name: string): Function {
  const ctor = realm.globalObject[name];
  if (typeof ctor !== "function") throw new Error(`${name} is not installed`);
  return ctor;
}

function makeItem(realm: TestRealm, items: object): ItemLike {
  return Reflect.construct(ctorOf(realm, "ClipboardItem"), [items]) as ItemLike;
}

const SUPPORTS_CASES: ReadonlyArray<readonly [string, boolean]> = [
  ["text/plain", true],
  ["text/html", true],
  ["image/png", true],
  ["web foo/bar", true],
  ["text/plain;foo=1", false],
  ["not a/real type", false],
];

beforeEach(() => {
  resetClipboardStore();
});

describe("Clipboard compatibility", () => {
  it("exposes WebIDL shape, SameObject clipboard and internal-slot checks", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm);
    const Clipboard = ctorOf(realm, "Clipboard");
    expect(realm.navigator.clipboard).toBe(clipboard);
    expect(clipboard instanceof Clipboard).toBe(true);
    expect(clipboard instanceof EventTarget).toBe(true);
    expect(() => Reflect.construct(Clipboard, [])).toThrow(TypeError);
    const ClipboardItem = ctorOf(realm, "ClipboardItem");
    expect(Reflect.get(ClipboardItem.prototype, "getType")).toHaveProperty("length", 1);
    expect(Reflect.get(Clipboard.prototype, "write")).toHaveProperty("length", 1);
    expect(Reflect.get(Clipboard.prototype, "readText")).toHaveProperty("length", 0);
    await expect(
      Reflect.apply(Reflect.get(Clipboard.prototype, "readText"), {}, []),
    ).rejects.toThrow("Illegal invocation");
    const typesGetter = Object.getOwnPropertyDescriptor(ClipboardItem.prototype, "types")?.get;
    if (typesGetter === undefined) throw new Error("types getter is missing");
    expect(() => Reflect.apply(typesGetter, {}, [])).toThrow("Illegal invocation");
    const dataGetter = Object.getOwnPropertyDescriptor(
      ctorOf(realm, "ClipboardEvent").prototype,
      "clipboardData",
    )?.get;
    if (dataGetter === undefined) throw new Error("clipboardData getter is missing");
    expect(() => Reflect.apply(dataGetter, {}, [])).toThrow("Illegal invocation");
  });

  it("matches WPT supports cases, validates construction and resolves representations", async () => {
    const realm = createRealm();
    const ClipboardItem = ctorOf(realm, "ClipboardItem");
    const supports = Reflect.get(ClipboardItem, "supports");
    if (typeof supports !== "function") throw new Error("supports is missing");
    for (const [type, expected] of SUPPORTS_CASES) {
      expect(Reflect.apply(supports, ClipboardItem, [type]), type).toBe(expected);
    }
    expect(() => Reflect.apply(supports, ClipboardItem, [])).toThrow(TypeError);
    const blob = new Blob(["hello"], { type: "text/plain" });
    expect(() => Reflect.construct(ClipboardItem, [{ "text/plain": blob }])).not.toThrow();
    expect(() => Reflect.construct(ClipboardItem, [{}])).toThrow(TypeError);
    expect(() => Reflect.construct(ClipboardItem, [{ "not a/real type": blob }])).toThrow(
      TypeError,
    );
    expect(() =>
      Reflect.construct(ClipboardItem, [{ "text/plain": blob }, { presentationStyle: "bogus" }]),
    ).toThrow(TypeError);
    const item = makeItem(realm, {
      "text/plain": new Blob(["hello"], { type: "text/plain" }),
      "application/abc": "abc",
      "web text/plain": Promise.resolve("web"),
    });
    expect(item.types).toEqual(["text/plain", "application/abc", "web text/plain"]);
    expect(item.presentationStyle).toBe("unspecified");
    expect(await (await item.getType("text/plain")).text()).toBe("hello");
    await expect(item.getType("text/html")).rejects.toHaveProperty("name", "NotFoundError");
    await expect(item.getType()).rejects.toThrow(TypeError);
  });

  it("round-trips text and representations, dispatches change events and rejects bad writes", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm);
    await clipboard.writeText("hello データ");
    await expect(clipboard.readText()).resolves.toBe("hello データ");
    const item = makeItem(realm, {
      "text/plain": new Blob(["plain"], { type: "text/plain" }),
      "text/html": new Blob(["<b>bold</b>"], { type: "text/html" }),
      "image/png": new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], { type: "image/png" }),
    });
    const events: Array<{ type: unknown; types: unknown; changeId: unknown }> = [];
    clipboard.addEventListener("clipboardchange", (event: unknown) => {
      if (typeof event === "object" && event !== null) {
        events.push({
          type: Reflect.get(event, "type"),
          types: Reflect.get(event, "types"),
          changeId: Reflect.get(event, "changeId"),
        });
      }
    });
    await clipboard.write([item]);
    await expect(clipboard.readText()).resolves.toBe("plain");
    const read = (await clipboard.read())[0];
    if (read === undefined) throw new Error("expected a ClipboardItem");
    expect(Reflect.get(read, "types")).toEqual(["text/plain", "text/html", "image/png"]);
    expect(events.map((event) => event.changeId)).toEqual([2n]);
    await expect(clipboard.write([item, item])).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.write("Bad string")).rejects.toThrow(TypeError);
    await expect(
      clipboard.write([makeItem(realm, { "image/png": "not an image" })]),
    ).rejects.toThrow(TypeError);
  });

  it("constructs synthetic ClipboardEvent and ClipboardChangeEvent", () => {
    const realm = createRealm();
    const ClipboardEvent = ctorOf(realm, "ClipboardEvent");
    const event = Reflect.construct(ClipboardEvent, ["copy", { bubbles: true, cancelable: true }]);
    expect(Reflect.get(event, "type")).toBe("copy");
    expect(Reflect.get(event, "bubbles")).toBe(true);
    expect(Reflect.get(event, "cancelable")).toBe(true);
    expect(Reflect.get(event, "composed")).toBe(false);
    const dataTransfer = new TestDataTransfer();
    expect(
      Reflect.get(
        Reflect.construct(ClipboardEvent, ["copy", { clipboardData: dataTransfer }]),
        "clipboardData",
      ),
    ).toBe(dataTransfer);
    expect(() => Reflect.construct(ClipboardEvent, ["copy", { clipboardData: {} }])).toThrow(
      TypeError,
    );
    const changeEvent = Reflect.construct(ctorOf(realm, "ClipboardChangeEvent"), [
      "clipboardchange",
      { types: ["text/plain"], changeId: 7 },
    ]);
    expect(Reflect.get(changeEvent, "types")).toEqual(["text/plain"]);
    expect(Reflect.get(changeEvent, "changeId")).toBe(7n);
  });

  it("enforces secure context, permission, activation, focus and byte limits", async () => {
    const insecure = createRealm({ secure: false });
    expect(insecure.navigator.clipboard).toBeUndefined();
    expect(insecure.globalObject.Clipboard).toBeUndefined();
    expect(insecure.globalObject.ClipboardItem).toBeUndefined();
    const realm = createRealm();
    const clipboard = requireClipboard(realm);
    await clipboard.writeText("kept");
    realm.setPermission("denied");
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.writeText("nope")).rejects.toHaveProperty("name", "NotAllowedError");
    realm.setPermission("granted");
    realm.setFocused(false);
    await expect(clipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(clipboard.writeText("nope")).rejects.toHaveProperty("name", "NotAllowedError");
    realm.setFocused(true);
    await expect(clipboard.readText()).resolves.toBe("kept");
    await expect(clipboard.writeText("a".repeat(16 * 1024 * 1024 + 1))).rejects.toHaveProperty(
      "name",
      "QuotaExceededError",
    );
    let activated = false;
    const promptRealm = createRealm({ origin: "https://prompt.test" });
    const promptEnv: ClipboardCompatEnv = {
      global: promptRealm.globalObject,
      navigator: promptRealm.navigator,
      navigatorProto: Object.getPrototypeOf(promptRealm.navigator),
      EventTarget,
      Event,
      Blob: TestBlob,
      DataTransfer: TestDataTransfer,
      DOMException,
      isSecureContext: true,
      getOrigin: () => "https://prompt.test",
      isDocumentFocused: () => true,
      queryPermission: () => "prompt",
      hasUserActivation: () => activated,
    };
    const promptHandle = installClipboardCompat(promptEnv);
    const promptClipboard = requireClipboard(promptRealm);
    await expect(promptClipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    await expect(promptClipboard.writeText("blocked")).rejects.toHaveProperty(
      "name",
      "NotAllowedError",
    );
    activated = true;
    await expect(promptClipboard.writeText("allowed")).resolves.toBeUndefined();
    await expect(promptClipboard.readText()).rejects.toHaveProperty("name", "NotAllowedError");
    promptHandle.reset();
  });

  it("drops the entry when the origin differs and resets stored data", async () => {
    const realm = createRealm({ origin: "https://a.test" });
    const clipboard = requireClipboard(realm);
    await clipboard.writeText("from a");
    realm.setOrigin("https://b.test");
    await expect(clipboard.readText()).resolves.toBe("");
    await clipboard.writeText("from b");
    realm.setOrigin("https://a.test");
    await expect(clipboard.readText()).resolves.toBe("");
    // The store holds one origin's entry and drops it when the origin changes, so the
    // second origin's text is gone for good.
    realm.setOrigin("https://b.test");
    await expect(clipboard.readText()).resolves.toBe("");
    realm.handle.reset();
    await expect(clipboard.readText()).resolves.toBe("");
    resetClipboardStore("https://b.test");
    await clipboard.writeText("c");
    resetClipboardStore();
    await expect(clipboard.readText()).resolves.toBe("");
  });

  it("is not trapped by Object.prototype.then", async () => {
    const realm = createRealm();
    const clipboard = requireClipboard(realm);
    const item = makeItem(realm, { "text/plain": "polluted" });
    Object.defineProperty(Object.prototype, "then", {
      configurable: true,
      value: (): never => {
        throw new Error("then trap");
      },
    });
    // The matchers read Object.prototype.then themselves, so await the native promises
    // directly here and assert once the trap is gone.
    let written: unknown;
    let readBack: unknown;
    let badType: unknown;
    let missingArg: unknown;
    try {
      written = await clipboard.writeText("polluted text");
      readBack = await clipboard.readText();
      try {
        await item.getType("not a/real type");
      } catch (error) {
        badType = error;
      }
      try {
        await clipboard.writeText();
      } catch (error) {
        missingArg = error;
      }
    } finally {
      Reflect.deleteProperty(Object.prototype, "then");
    }
    expect(written).toBeUndefined();
    expect(readBack).toBe("polluted text");
    expect(badType).toBeInstanceOf(TypeError);
    expect(missingArg).toBeInstanceOf(TypeError);
  });
});
