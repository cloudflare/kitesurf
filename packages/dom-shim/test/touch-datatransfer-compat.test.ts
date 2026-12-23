// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { KsDragEvent, KsEvent, KsTouchEvent } from "../src/events/event.js";
import {
  extractFirstUriFromList,
  installTouchDataTransferCompat,
  normalizeDataTransferFormat,
  type CompatDataTransfer,
  type CompatDataTransferItem,
  type TouchDataTransferCompatResult,
} from "../src/events/touch-datatransfer-compat.js";
import { isKsFileList, KsFile } from "../src/file-input.js";
import { createTouchList, installMiscWebApiIdlGaps } from "../src/misc-web-apis.js";
import { KsEventTarget } from "../src/node-base.js";

const miscApis = installMiscWebApiIdlGaps();
const compat: TouchDataTransferCompatResult = installTouchDataTransferCompat();
const TouchEvent = compat.TouchEvent;
const DragEvent = compat.DragEvent;
const ClipboardEvent = compat.ClipboardEvent;
const DataTransfer = compat.DataTransfer;
const DataTransferItem = compat.DataTransferItem;
const DataTransferItemList = compat.DataTransferItemList;

const target = new KsEventTarget();

function makeTouch(identifier: number): Idl.Touch {
  return new miscApis.Touch({ identifier, target });
}

function touchList(
  event: object,
  name: "touches" | "targetTouches" | "changedTouches",
): Idl.TouchList {
  const value: unknown = Reflect.get(event, name);
  if (!(value instanceof miscApis.TouchList)) throw new Error(`missing TouchList member ${name}`);
  return value;
}

function accessorOf(proto: object, name: string): () => unknown {
  const getter = Object.getOwnPropertyDescriptor(proto, name)?.get;
  if (getter === undefined) throw new Error(`missing accessor ${name}`);
  return getter;
}

function itemAt(items: object, index: number | string): unknown {
  return Reflect.get(items, index);
}

function captureError(run: () => unknown): unknown {
  try {
    run();
  } catch (error) {
    return error;
  }
  return null;
}

function errorName(error: unknown): string | null {
  if (error === null || typeof error !== "object") return null;
  const name: unknown = Reflect.get(error, "name");
  return typeof name === "string" ? name : null;
}

function addStringItem(dt: CompatDataTransfer, data: string, type: string): CompatDataTransferItem {
  const item = dt.items.add(data, type);
  if (item === null) throw new Error("DataTransferItemList.add returned null");
  return item;
}

function addFileItem(dt: CompatDataTransfer, file: File): CompatDataTransferItem {
  const item = dt.items.add(file);
  if (item === null) throw new Error("DataTransferItemList.add returned null");
  return item;
}

function makeFile(name: string): File {
  return new KsFile([], name);
}

describe("TouchEvent TouchList members", () => {
  it("defaults to empty TouchLists that keep their identity", () => {
    const event = new TouchEvent("touchstart");
    const touches = touchList(event, "touches");
    expect(touches).toBeInstanceOf(miscApis.TouchList);
    expect(Object.prototype.toString.call(touches)).toBe("[object TouchList]");
    expect(touches.length).toBe(0);
    expect(touches.item(0)).toBeNull();
    expect(touchList(event, "touches")).toBe(touches);
    expect(touchList(event, "targetTouches")).toBe(touchList(event, "targetTouches"));
    expect(touchList(event, "changedTouches").length).toBe(0);
  });

  it("exposes indexed access, item() and the iterable in order", () => {
    const first = makeTouch(1);
    const second = makeTouch(2);
    const event = new TouchEvent("touchstart", {
      touches: [first, second],
      targetTouches: [first],
    });
    const touches = touchList(event, "touches");
    expect(touches.length).toBe(2);
    expect(touches.item(0)).toBe(first);
    expect(touches.item(1)).toBe(second);
    expect(touches.item(2)).toBeNull();
    expect(touches.item(touches.length)).toBeNull();
    expect(touches[0]).toBe(first);
    expect(touches[1]).toBe(second);
    expect(Array.from(touches)).toEqual([first, second]);
    expect(touchList(event, "targetTouches").length).toBe(1);
    expect(touchList(event, "changedTouches").length).toBe(0);
    expect(event instanceof TouchEvent).toBe(true);
    expect(event instanceof KsTouchEvent).toBe(true);
  });

  it("reports indexed own properties through descriptors and Object.keys", () => {
    const first = makeTouch(1);
    const second = makeTouch(2);
    const event = new TouchEvent("touchstart", { touches: [first, second] });
    const touches = touchList(event, "touches");
    expect(Object.keys(touches)).toEqual(["0", "1"]);
    const descriptor = Object.getOwnPropertyDescriptor(touches, 0);
    expect(descriptor).toMatchObject({ writable: false, enumerable: true, configurable: true });
    expect(descriptor?.value).toBe(first);
    expect(Object.getOwnPropertyDescriptor(touches, 2)).toBeUndefined();
    expect("1" in touches).toBe(true);
    expect("2" in touches).toBe(false);
  });

  it("accepts an existing TouchList instead of an array", () => {
    const first = makeTouch(1);
    const second = makeTouch(2);
    const source = createTouchList([first, second]);
    const event: KsTouchEvent = Reflect.construct(TouchEvent, ["touchstart", { touches: source }]);
    const touches = touchList(event, "touches");
    expect(touches.length).toBe(2);
    expect(touches.item(0)).toBe(first);
    expect(touches.item(1)).toBe(second);
  });

  it("accepts an arbitrary iterable of Touches", () => {
    const first = makeTouch(1);
    const second = makeTouch(2);
    const event: KsTouchEvent = Reflect.construct(TouchEvent, [
      "touchstart",
      { changedTouches: new Set([first, second]) },
    ]);
    const changed = touchList(event, "changedTouches");
    expect(changed.length).toBe(2);
    expect(Array.from(changed)).toEqual([first, second]);
  });

  it("honours the modifier init and defaults them to false", () => {
    const pressed = new TouchEvent("touchstart", {
      altKey: true,
      ctrlKey: true,
      shiftKey: true,
      metaKey: true,
    });
    expect(pressed.altKey).toBe(true);
    expect(pressed.ctrlKey).toBe(true);
    expect(pressed.shiftKey).toBe(true);
    expect(pressed.metaKey).toBe(true);
    expect(pressed.getModifierState("Alt")).toBe(true);

    const plain = new TouchEvent("touchstart");
    expect(plain.altKey).toBe(false);
    expect(plain.ctrlKey).toBe(false);
    expect(plain.shiftKey).toBe(false);
    expect(plain.metaKey).toBe(false);
    expect(plain.getModifierState("Alt")).toBe(false);
  });

  it("falls back to stable empty lists for a createEvent-style instance", () => {
    const uninitialized = new KsTouchEvent("touchstart");
    const empty = touchList(uninitialized, "touches");
    expect(empty.length).toBe(0);
    expect(touchList(uninitialized, "touches")).toBe(empty);
    expect(touchList(uninitialized, "targetTouches")).not.toBe(empty);
    expect(touchList(uninitialized, "changedTouches")).not.toBe(empty);
  });

  it("rejects non-Touch members and non-dictionary inits", () => {
    expect(
      captureError(() => new TouchEvent("touchstart", { touches: [{} as Idl.Touch] })),
    ).toBeInstanceOf(TypeError);
    expect(captureError(() => new TouchEvent("touchstart", 42 as never))).toBeInstanceOf(TypeError);
    expect(captureError(() => Reflect.construct(TouchEvent, []))).toBeInstanceOf(TypeError);
  });

  it("rejects a foreign receiver on the touches accessor", () => {
    const getter = accessorOf(TouchEvent.prototype, "touches");
    expect(captureError(() => getter.call({}))).toBeInstanceOf(TypeError);
    expect(captureError(() => getter.call(null))).toBeInstanceOf(TypeError);
  });
});

describe("DataTransfer store", () => {
  it("defaults dropEffect and effectAllowed to none with an empty store", () => {
    const dt = new DataTransfer();
    expect(dt.dropEffect).toBe("none");
    expect(dt.effectAllowed).toBe("none");
    expect(dt.items.length).toBe(0);
    expect(dt.types.length).toBe(0);
    expect(dt.files.length).toBe(0);
  });

  it("returns a frozen types array with stable identity until the store changes", () => {
    const dt = new DataTransfer();
    const initial = dt.types;
    expect(Array.isArray(initial)).toBe(true);
    expect(Object.isFrozen(initial)).toBe(true);
    expect(dt.types).toBe(initial);
    expect(new DataTransfer().types).not.toBe(initial);

    dt.setData("text/plain", "value");
    const afterSet = dt.types;
    expect(afterSet).not.toBe(initial);
    expect(afterSet).toEqual(["text/plain"]);
    expect(dt.types).toBe(afterSet);

    dt.clearData();
    expect(dt.types).not.toBe(afterSet);
  });

  it("shares one store between setData, getData, items and types", () => {
    const dt = new DataTransfer();
    dt.items.add("from-item", "text/plain");
    expect(dt.types).toEqual(["text/plain"]);
    expect(dt.getData("text/plain")).toBe("from-item");

    dt.setData("text/html", "<p>x</p>");
    expect(dt.items.length).toBe(2);
    expect(dt.types).toEqual(["text/plain", "text/html"]);
    expect(Array.from(dt.items, (item) => item.type)).toEqual(["text/plain", "text/html"]);

    dt.clearData("text/plain");
    expect(dt.items.length).toBe(1);
    expect(dt.types).toEqual(["text/html"]);
    expect(dt.getData("text/plain")).toBe("");
  });

  it("keeps types identity on every no-op mutation", () => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "value");
    const types = dt.types;

    dt.items.remove(42);
    expect(dt.types).toBe(types);
    dt.items.remove(-1);
    expect(dt.types).toBe(types);
    dt.clearData("missing");
    expect(dt.types).toBe(types);

    const empty = new DataTransfer();
    const emptyTypes = empty.types;
    empty.items.clear();
    expect(empty.types).toBe(emptyTypes);
    empty.clearData();
    expect(empty.types).toBe(emptyTypes);
  });

  it("rejects a duplicate string type and keeps types identity", () => {
    const dt = new DataTransfer();
    dt.items.add("first", "text/plain");
    const types = dt.types;

    const error = captureError(() => dt.items.add("second", "text/plain"));
    expect(error).toBeInstanceOf(Error);
    expect(errorName(error)).toBe("NotSupportedError");
    expect(dt.types).toBe(types);
    expect(dt.items.length).toBe(1);

    const mixedCase = captureError(() => dt.items.add("third", "TEXT/PLAIN"));
    expect(errorName(mixedCase)).toBe("NotSupportedError");
    expect(dt.types).toBe(types);
  });

  it("puts removed, cleared and replaced items into disabled mode", () => {
    const dt = new DataTransfer();
    const removed = addStringItem(dt, "removed", "text/plain");
    dt.items.remove(0);
    expect(removed.kind).toBe("");
    expect(removed.type).toBe("");
    expect(removed.getAsFile()).toBeNull();

    const clearedByFormat = addStringItem(dt, "cleared", "text/plain");
    dt.clearData("text/plain");
    expect(clearedByFormat.kind).toBe("");

    const replaced = addStringItem(dt, "old", "text/plain");
    dt.setData("text/plain", "new");
    expect(replaced.kind).toBe("");
    expect(replaced.type).toBe("");
    expect(dt.getData("text/plain")).toBe("new");
    expect(dt.items.length).toBe(1);

    const first = addStringItem(dt, "a", "text/html");
    const second = addStringItem(dt, "b", "application/json");
    dt.items.clear();
    expect(first.kind).toBe("");
    expect(second.kind).toBe("");
    expect(dt.types).toEqual([]);
  });

  it("invokes getAsString asynchronously only while the item is live", async () => {
    const dt = new DataTransfer();
    const item = addStringItem(dt, "payload", "text/plain");
    const received: string[] = [];
    item.getAsString((data) => received.push(data));
    expect(received).toEqual([]);
    await Promise.resolve();
    expect(received).toEqual(["payload"]);

    dt.items.remove(0);
    let called = false;
    item.getAsString(() => {
      called = true;
    });
    await Promise.resolve();
    expect(called).toBe(false);

    const fileItem = addFileItem(dt, makeFile("a.txt"));
    let fileCallback = false;
    fileItem.getAsString(() => {
      fileCallback = true;
    });
    await Promise.resolve();
    expect(fileCallback).toBe(false);
    expect(fileItem.getAsFile()).toBeInstanceOf(File);
  });

  it("exposes DataTransferItemList as an indexed non-iterable prototype", () => {
    const dt = new DataTransfer();
    addStringItem(dt, "one", "text/plain");
    addStringItem(dt, "two", "text/html");
    const items = dt.items;

    expect(itemAt(items, 0)).toBeInstanceOf(DataTransferItem);
    expect(itemAt(items, 2)).toBeUndefined();
    expect(itemAt(items, 4294967295)).toBeUndefined();
    expect(itemAt(items, -1)).toBeUndefined();
    expect(Object.keys(items)).toEqual(["0", "1"]);
    expect(Array.from(items, (item) => item.type)).toEqual(["text/plain", "text/html"]);

    const descriptor = Object.getOwnPropertyDescriptor(items, 0);
    expect(descriptor).toMatchObject({ writable: false, enumerable: true, configurable: true });
    expect(descriptor?.value).toBe(itemAt(items, 0));
    expect(Object.getOwnPropertyDescriptor(items, 2)).toBeUndefined();

    expect(Object.getOwnPropertyNames(DataTransferItemList.prototype).sort()).toEqual([
      "add",
      "clear",
      "constructor",
      "length",
      "remove",
    ]);
    expect("item" in DataTransferItemList.prototype).toBe(false);
  });

  it("rejects indexed writes through the list proxy", () => {
    const dt = new DataTransfer();
    addStringItem(dt, "one", "text/plain");
    expect(captureError(() => Reflect.set(dt.items, 0, "hijacked"))).toBeNull();
    expect(Reflect.set(dt.items, 0, "hijacked")).toBe(false);
    expect(itemAt(dt.items, 0)).toBeInstanceOf(DataTransferItem);
  });

  it("collects File items into a stable KsFileList", () => {
    const dt = new DataTransfer();
    const first = makeFile("a.txt");
    const second = makeFile("b.txt");
    addFileItem(dt, first);
    addFileItem(dt, second);
    expect(dt.types).toEqual(["Files"]);
    expect(dt.files.length).toBe(2);
    expect(dt.files[0]).toBe(first);
    expect(dt.files[1]).toBe(second);
    expect(isKsFileList(dt.files)).toBe(true);

    const files = dt.files;
    expect(dt.files).toBe(files);
    addFileItem(dt, makeFile("c.txt"));
    expect(dt.files).not.toBe(files);
    expect(dt.files.length).toBe(3);
  });

  it("clearData() keeps File items and only drops string items", () => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "text");
    addFileItem(dt, makeFile("a.txt"));
    const files = dt.files;
    expect(dt.types).toEqual(["text/plain", "Files"]);

    dt.clearData();
    expect(dt.types).toEqual(["Files"]);
    expect(dt.files.length).toBe(1);
    expect(dt.files).toBe(files);
    expect(dt.items.length).toBe(1);
    expect(dt.getData("text/plain")).toBe("");
  });

  it("ignores dropEffect and effectAllowed values outside the keyword sets", () => {
    const dt = new DataTransfer();
    dt.dropEffect = "invalid";
    dt.effectAllowed = "invalid";
    expect(dt.dropEffect).toBe("none");
    expect(dt.effectAllowed).toBe("none");

    dt.dropEffect = "move";
    dt.effectAllowed = "all";
    expect(dt.dropEffect).toBe("move");
    expect(dt.effectAllowed).toBe("all");
  });

  it("never treats a longer format as text/plain", () => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "value");
    expect(dt.getData("text/plainfoo")).toBe("");
    expect(dt.getData("text/plain-x")).toBe("");
    expect(dt.getData("TEXT/PLAINFOO")).toBe("");

    dt.clearData("TEXT/PLAINFOO");
    expect(dt.getData("text/plain")).toBe("value");
  });

  it("requires the documented arity on the store operations", () => {
    const dt = new DataTransfer();
    expect(captureError(() => Reflect.apply(dt.setData, dt, ["text/plain"]))).toBeInstanceOf(
      TypeError,
    );
    expect(captureError(() => Reflect.apply(dt.getData, dt, []))).toBeInstanceOf(TypeError);
    expect(captureError(() => Reflect.apply(dt.items.remove, dt.items, []))).toBeInstanceOf(
      TypeError,
    );
    expect(captureError(() => Reflect.apply(dt.setDragImage, dt, [target]))).toBeInstanceOf(
      TypeError,
    );
    expect(captureError(() => dt.items.add(42 as never))).toBeInstanceOf(TypeError);
  });

  it("rejects direct construction of the non-constructible interfaces", () => {
    const itemError = captureError(() => new DataTransferItem());
    expect(itemError).toBeInstanceOf(TypeError);
    expect(String(itemError)).toContain("Illegal constructor");
    const listError = captureError(() => new DataTransferItemList());
    expect(listError).toBeInstanceOf(TypeError);
    expect(String(listError)).toContain("Illegal constructor");
  });

  it("rejects foreign receivers on the DataTransfer and item accessors", () => {
    expect(captureError(() => accessorOf(DataTransfer.prototype, "types").call({}))).toBeInstanceOf(
      TypeError,
    );
    expect(
      captureError(() => accessorOf(DataTransferItem.prototype, "kind").call({})),
    ).toBeInstanceOf(TypeError);
    expect(
      captureError(() => accessorOf(DataTransferItemList.prototype, "length").call({})),
    ).toBeInstanceOf(TypeError);
  });
});

describe("DataTransfer URL and format normalisation", () => {
  const URI_LIST = "# comment\r\n\r\nhttps://example.test/first\r\nhttps://example.test/second";

  it("returns the first URI for url, URL and padded variants", () => {
    const dt = new DataTransfer();
    dt.setData("text/uri-list", URI_LIST);
    expect(dt.getData("url")).toBe("https://example.test/first");
    expect(dt.getData("URL")).toBe("https://example.test/first");
    expect(dt.getData(" url ")).toBe("https://example.test/first");
    expect(dt.getData("\turl\n")).toBe("https://example.test/first");
  });

  it("returns the full uri-list for text/uri-list and its charset variant", () => {
    const dt = new DataTransfer();
    dt.setData("text/uri-list", URI_LIST);
    expect(dt.getData("text/uri-list")).toBe(URI_LIST);
    expect(dt.getData("text/uri-list;charset=utf-8")).toBe(URI_LIST);
  });

  it("returns an empty string when the list holds no URI", () => {
    const dt = new DataTransfer();
    dt.setData("text/uri-list", "# only\n\n# comments");
    expect(dt.getData("url")).toBe("");
    expect(extractFirstUriFromList("")).toBe("");
    expect(extractFirstUriFromList("\n# a\nhttps://example.test/x")).toBe("https://example.test/x");
    expect(extractFirstUriFromList("https://example.test/x\nhttps://example.test/y")).toBe(
      "https://example.test/x",
    );
  });

  it("maps text and url aliases without trimming other formats", () => {
    expect(normalizeDataTransferFormat("text", false)).toEqual({
      format: "text/plain",
      convertToUrl: false,
    });
    expect(normalizeDataTransferFormat("url", false)).toEqual({
      format: "text/uri-list",
      convertToUrl: false,
    });
    expect(normalizeDataTransferFormat(" URL ", true)).toEqual({
      format: "text/uri-list",
      convertToUrl: true,
    });
    expect(normalizeDataTransferFormat("TEXT/PLAINFOO", false)).toEqual({
      format: "text/plainfoo",
      convertToUrl: false,
    });
  });
});

describe("DragEvent and ClipboardEvent", () => {
  it("carries a DataTransfer through the DragEvent init", () => {
    const dt = new DataTransfer();
    const event = new DragEvent("drop", { dataTransfer: dt, bubbles: true });
    expect(event.dataTransfer).toBe(dt);
    expect(event.bubbles).toBe(true);
    expect(event instanceof KsDragEvent).toBe(true);
  });

  it("defaults a missing or null dataTransfer to null", () => {
    expect(new DragEvent("dragstart").dataTransfer).toBeNull();
    expect(new DragEvent("dragstart", { dataTransfer: null }).dataTransfer).toBeNull();
  });

  it("validates the DragEvent init and dataTransfer member", () => {
    expect(captureError(() => new DragEvent("drop", { dataTransfer: {} as never }))).toBeInstanceOf(
      TypeError,
    );
    expect(captureError(() => new DragEvent("drop", 42 as never))).toBeInstanceOf(TypeError);
    expect(captureError(() => Reflect.construct(DragEvent, []))).toBeInstanceOf(TypeError);
  });

  it("builds synthetic copy, cut and paste ClipboardEvents", () => {
    for (const type of ["copy", "cut", "paste"]) {
      const event = new ClipboardEvent(type, { bubbles: true });
      expect(event.type).toBe(type);
      expect(event.isTrusted).toBe(false);
      expect(event.bubbles).toBe(true);
      expect(event.cancelable).toBe(false);
      expect(event.composed).toBe(false);
      expect(event.clipboardData).toBeNull();
    }
  });

  it("keeps the ClipboardEvent DataTransfer and honours composed", () => {
    const dt = new DataTransfer();
    const event = new ClipboardEvent("paste", { clipboardData: dt, composed: true });
    expect(event.clipboardData).toBe(dt);
    expect(event.composed).toBe(true);
    expect(event instanceof KsEvent).toBe(true);
  });

  it("rejects a non-DataTransfer clipboardData member", () => {
    const error = captureError(() => new ClipboardEvent("copy", { clipboardData: {} as never }));
    expect(error).toBeInstanceOf(TypeError);
    expect(captureError(() => new ClipboardEvent("copy", 5 as never))).toBeInstanceOf(TypeError);
  });

  it("publishes the ClipboardEvent interface shape", () => {
    expect(ClipboardEvent.name).toBe("ClipboardEvent");
    expect(ClipboardEvent.length).toBe(1);
    expect(Object.getPrototypeOf(ClipboardEvent)).toBe(KsEvent);
    expect(Object.prototype.toString.call(new ClipboardEvent("copy"))).toBe(
      "[object ClipboardEvent]",
    );
    expect(
      captureError(() => accessorOf(ClipboardEvent.prototype, "clipboardData").call({})),
    ).toBeInstanceOf(TypeError);
  });
});

describe("installer wiring", () => {
  it("is idempotent and returns the compat interfaces", () => {
    const again = installTouchDataTransferCompat();
    expect(again.TouchEvent).toBe(TouchEvent);
    expect(again.DragEvent).toBe(DragEvent);
    expect(again.DataTransfer).toBe(DataTransfer);
    expect(again.DataTransferItem).toBe(DataTransferItem);
    expect(again.DataTransferItemList).toBe(DataTransferItemList);
    expect(again.ClipboardEvent).toBe(ClipboardEvent);
  });

  it("defines the compat globals on a supplied target", () => {
    const globalTarget: Record<string, unknown> = {};
    const result = installTouchDataTransferCompat({ globalTarget });
    expect(globalTarget.TouchEvent).toBe(result.TouchEvent);
    expect(globalTarget.DragEvent).toBe(result.DragEvent);
    expect(globalTarget.DataTransfer).toBe(result.DataTransfer);
    expect(globalTarget.DataTransferItem).toBe(result.DataTransferItem);
    expect(globalTarget.DataTransferItemList).toBe(result.DataTransferItemList);
    expect(globalTarget.ClipboardEvent).toBe(result.ClipboardEvent);
  });
});
