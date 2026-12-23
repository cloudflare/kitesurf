// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import {
  createDragClipboardCompat,
  type DragClipboardCompatResult,
} from "../src/events/drag-clipboard-compat.js";
import { KsDragEvent, KsEvent } from "../src/events/event.js";
import {
  extractFirstUriFromList,
  isKsFileList,
  KsFile,
  normalizeDataTransferFormat,
  type KsDataTransfer,
  type KsDataTransferItem,
} from "../src/file-input.js";
import { KsEventTarget } from "../src/node-base.js";

const compat: DragClipboardCompatResult = createDragClipboardCompat();
const DragEvent = compat.DragEvent;
const ClipboardEvent = compat.ClipboardEvent;
const DataTransfer = compat.DataTransfer;
const DataTransferItem = compat.DataTransferItem;
const DataTransferItemList = compat.DataTransferItemList;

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

function expectTypeError(run: () => unknown): void {
  expect(captureError(run)).toBeInstanceOf(TypeError);
}

function errorName(error: unknown): string | null {
  if (error === null || typeof error !== "object") return null;
  const name: unknown = Reflect.get(error, "name");
  return typeof name === "string" ? name : null;
}

function addStringItem(dt: KsDataTransfer, data: string, type: string): KsDataTransferItem {
  const item = dt.items.add(data, type);
  if (item === null) throw new Error("DataTransferItemList.add returned null");
  return item;
}

function addFileItem(dt: KsDataTransfer, file: File): KsDataTransferItem {
  const item = dt.items.add(file);
  if (item === null) throw new Error("DataTransferItemList.add returned null");
  return item;
}

function makeFile(name: string): File {
  return new KsFile([], name);
}

it("defaults effects to none and shares one store with stable types identity", () => {
  const dt = new DataTransfer();
  expect(dt.dropEffect).toBe("none");
  expect(dt.effectAllowed).toBe("none");
  dt.dropEffect = "invalid";
  dt.effectAllowed = "invalid";
  expect(dt.dropEffect).toBe("none");
  expect(dt.effectAllowed).toBe("none");
  dt.dropEffect = "move";
  dt.effectAllowed = "all";
  expect(dt.dropEffect).toBe("move");
  expect(dt.effectAllowed).toBe("all");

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

  const noop = new DataTransfer();
  noop.setData("text/plain", "value");
  const types = noop.types;
  noop.items.remove(42);
  expect(noop.types).toBe(types);
  noop.items.remove(-1);
  expect(noop.types).toBe(types);
  noop.clearData("missing");
  expect(noop.types).toBe(types);
  const empty = new DataTransfer();
  const emptyTypes = empty.types;
  empty.items.clear();
  expect(empty.types).toBe(emptyTypes);
  empty.clearData();
  expect(empty.types).toBe(emptyTypes);

  const dup = new DataTransfer();
  dup.items.add("first", "text/plain");
  const dupTypes = dup.types;
  const error = captureError(() => dup.items.add("second", "text/plain"));
  expect(errorName(error)).toBe("NotSupportedError");
  expect(dup.types).toBe(dupTypes);
  expect(dup.items.length).toBe(1);
});

it("disables removed, cleared and replaced items and defers getAsString", async () => {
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

  const live = new DataTransfer();
  const item = addStringItem(live, "payload", "text/plain");
  const received: string[] = [];
  item.getAsString((data) => received.push(data));
  expect(received).toEqual([]);
  await Promise.resolve();
  expect(received).toEqual(["payload"]);

  live.items.remove(0);
  let called = false;
  item.getAsString(() => {
    called = true;
  });
  await Promise.resolve();
  expect(called).toBe(false);

  const fileItem = addFileItem(live, makeFile("a.txt"));
  let fileCallback = false;
  fileItem.getAsString(() => {
    fileCallback = true;
  });
  await Promise.resolve();
  expect(fileCallback).toBe(false);
  expect(fileItem.getAsFile()).toBeInstanceOf(File);
});

it("exposes DataTransferItemList as an indexed prototype and collects File items", () => {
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
  const itemListMethods = ["add", "clear", "constructor", "length", "remove"];
  expect(Object.getOwnPropertyNames(DataTransferItemList.prototype).sort()).toEqual(
    itemListMethods,
  );
  expect("item" in DataTransferItemList.prototype).toBe(false);
  expect(captureError(() => Reflect.set(dt.items, 0, "hijacked"))).toBeNull();
  expect(Reflect.set(dt.items, 0, "hijacked")).toBe(false);
  expect(itemAt(dt.items, 0)).toBeInstanceOf(DataTransferItem);

  const files = new DataTransfer();
  const first = makeFile("a.txt");
  const second = makeFile("b.txt");
  addFileItem(files, first);
  addFileItem(files, second);
  expect(files.types).toEqual(["Files"]);
  expect(Array.from(files.files)).toEqual([first, second]);
  expect(isKsFileList(files.files)).toBe(true);
  const list = files.files;
  expect(files.files).toBe(list);
  addFileItem(files, makeFile("c.txt"));
  expect(files.files).not.toBe(list);
  expect(files.files.length).toBe(3);

  const mixed = new DataTransfer();
  mixed.setData("text/plain", "text");
  addFileItem(mixed, makeFile("a.txt"));
  const mixedFiles = mixed.files;
  expect(mixed.types).toEqual(["text/plain", "Files"]);
  mixed.clearData();
  expect(mixed.types).toEqual(["Files"]);
  expect(mixed.files.length).toBe(1);
  expect(mixed.files).toBe(mixedFiles);
  expect(mixed.items.length).toBe(1);
  expect(mixed.getData("text/plain")).toBe("");
});

it("validates arity, construction and receivers", () => {
  const dt = new DataTransfer();
  expectTypeError(() => Reflect.apply(dt.setData, dt, ["text/plain"]));
  expectTypeError(() => Reflect.apply(dt.getData, dt, []));
  expectTypeError(() => Reflect.apply(dt.items.remove, dt.items, []));
  expectTypeError(() => Reflect.apply(dt.setDragImage, dt, [new KsEventTarget()]));

  for (const C of [DataTransferItem, DataTransferItemList]) {
    const error = captureError(() => new C());
    expect(error).toBeInstanceOf(TypeError);
    expect(String(error)).toContain("Illegal constructor");
  }

  expectTypeError(() => accessorOf(DataTransfer.prototype, "types").call({}));
  expectTypeError(() => accessorOf(DataTransferItem.prototype, "kind").call({}));
  expectTypeError(() => accessorOf(DataTransferItemList.prototype, "length").call({}));
});

it("normalizes URL and format aliases without trimming other formats", () => {
  const URI_LIST = "# comment\r\n\r\nhttps://example.test/first\r\nhttps://example.test/second";
  const dt = new DataTransfer();
  dt.setData("text/uri-list", URI_LIST);
  expect(dt.getData("url")).toBe("https://example.test/first");
  expect(dt.getData("URL")).toBe("https://example.test/first");
  expect(dt.getData(" url ")).toBe("https://example.test/first");
  expect(dt.getData("\turl\n")).toBe("https://example.test/first");
  expect(dt.getData("text/uri-list")).toBe(URI_LIST);
  expect(dt.getData("text/uri-list;charset=utf-8")).toBe(URI_LIST);

  const comments = new DataTransfer();
  comments.setData("text/uri-list", "# only\n\n# comments");
  expect(comments.getData("url")).toBe("");
  expect(extractFirstUriFromList("")).toBe("");
  expect(extractFirstUriFromList("\n# a\nhttps://example.test/x")).toBe("https://example.test/x");
  expect(extractFirstUriFromList("https://example.test/x\nhttps://example.test/y")).toBe(
    "https://example.test/x",
  );

  const formatCases = [
    ["text", false, "text/plain", false],
    ["url", false, "text/uri-list", false],
    [" URL ", true, "text/uri-list", true],
    ["TEXT/PLAINFOO", false, "text/plainfoo", false],
  ] as const;
  for (const [format, forGetData, expectedFormat, convertToUrl] of formatCases) {
    expect(normalizeDataTransferFormat(format, forGetData)).toEqual({
      format: expectedFormat,
      convertToUrl,
    });
  }

  const longer = new DataTransfer();
  longer.setData("text/plain", "value");
  expect(longer.getData("text/plainfoo")).toBe("");
  expect(longer.getData("text/plain-x")).toBe("");
  expect(longer.getData("TEXT/PLAINFOO")).toBe("");
  longer.clearData("TEXT/PLAINFOO");
  expect(longer.getData("text/plain")).toBe("value");
});

it("carries a DataTransfer through DragEvent and validates its init", () => {
  const dt = new DataTransfer();
  const event = new DragEvent("drop", { dataTransfer: dt, bubbles: true });
  expect(event.dataTransfer).toBe(dt);
  expect(event.bubbles).toBe(true);
  expect(event instanceof KsDragEvent).toBe(true);
  expect(new DragEvent("dragstart").dataTransfer).toBeNull();
  expect(new DragEvent("dragstart", { dataTransfer: null }).dataTransfer).toBeNull();
  expectTypeError(() => new DragEvent("drop", { dataTransfer: {} as never }));
  expectTypeError(() => new DragEvent("drop", 42 as never));
  expectTypeError(() => Reflect.construct(DragEvent, []));
});

it("builds ClipboardEvents and validates clipboardData and the interface shape", () => {
  for (const type of ["copy", "cut", "paste"]) {
    const event = new ClipboardEvent(type, { bubbles: true });
    expect(event.type).toBe(type);
    expect(event.isTrusted).toBe(false);
    expect(event.bubbles).toBe(true);
    expect(event.cancelable).toBe(false);
    expect(event.composed).toBe(false);
    expect(event.clipboardData).toBeNull();
  }
  const dt = new DataTransfer();
  const event = new ClipboardEvent("paste", { clipboardData: dt, composed: true });
  expect(event.clipboardData).toBe(dt);
  expect(event.composed).toBe(true);
  expect(event instanceof KsEvent).toBe(true);
  expectTypeError(() => new ClipboardEvent("copy", { clipboardData: {} as never }));
  expectTypeError(() => new ClipboardEvent("copy", 5 as never));
  expect(ClipboardEvent.name).toBe("ClipboardEvent");
  expect(ClipboardEvent.length).toBe(1);
  expect(Object.getPrototypeOf(ClipboardEvent)).toBe(KsEvent);
  expect(Object.prototype.toString.call(new ClipboardEvent("copy"))).toBe(
    "[object ClipboardEvent]",
  );
  expectTypeError(() => accessorOf(ClipboardEvent.prototype, "clipboardData").call({}));
});

it("builds the compat interfaces and reuses the single DataTransfer classes", () => {
  const again = createDragClipboardCompat();
  expect(again.DragEvent).toBe(DragEvent);
  expect(again.ClipboardEvent).toBe(ClipboardEvent);
  expect(again.DataTransfer).toBe(DataTransfer);
  expect(again.DataTransferItem).toBe(DataTransferItem);
  expect(again.DataTransferItemList).toBe(DataTransferItemList);
});
