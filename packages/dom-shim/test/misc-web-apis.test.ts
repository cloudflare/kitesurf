// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it } from "vitest";
import { TEXT_NODE } from "../src/constants.js";
import { GenericNode, KsEventTarget } from "../src/node-base.js";
import { AbstractRangeImpl, RangeImpl, StaticRangeImpl } from "../src/range.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import {
  createCaretPosition,
  createNotRestoredReasonDetails,
  createNotRestoredReasons,
  createReport,
  createReportBody,
  createTouchList,
  createVisibilityStateEntry,
  createVisibilityStateEntryClass,
  createWorklet,
  installMiscWebApiIdlGaps,
  patchWorkletPrototype,
  queueReport,
  resetReportingStateForTest,
  type ReportImpl,
} from "../src/misc-web-apis.js";

class FakePerformanceEntry {}

// Mirrors the finalization index.ts performs before installation.
finalizeInterface(AbstractRangeImpl, idlInterfaceMeta("AbstractRange", { brandAttrs: true }));
finalizeInterface(RangeImpl, idlInterfaceMeta("Range", { brandOps: true, brandAttrs: true }));
finalizeInterface(StaticRangeImpl, idlInterfaceMeta("StaticRange", { brandAttrs: true }));

const installed = installMiscWebApiIdlGaps({
  AbstractRange: AbstractRangeImpl,
  Range: RangeImpl,
  StaticRange: StaticRangeImpl,
  PerformanceEntry: FakePerformanceEntry,
});

const target = new KsEventTarget();

function boundaryNode(id: number, nodeValue = ""): GenericNode {
  return new GenericNode(id, {
    nodeType: TEXT_NODE,
    nodeName: "#text",
    localName: "",
    nodeValue,
  });
}

beforeEach(() => {
  resetReportingStateForTest();
});

it("links NodeRange between AbstractRange and Range/StaticRange", () => {
  expect(Object.getPrototypeOf(installed.NodeRange)).toBe(AbstractRangeImpl);
  expect(Object.getPrototypeOf(installed.NodeRange.prototype)).toBe(AbstractRangeImpl.prototype);
  expect(Object.getPrototypeOf(RangeImpl)).toBe(installed.NodeRange);
  expect(Object.getPrototypeOf(RangeImpl.prototype)).toBe(installed.NodeRange.prototype);
  expect(Object.getPrototypeOf(StaticRangeImpl)).toBe(installed.NodeRange);
  expect(Object.getPrototypeOf(StaticRangeImpl.prototype)).toBe(installed.NodeRange.prototype);
  expect(Object.prototype.toString.call(installed.NodeRange.prototype)).toBe("[object NodeRange]");
  expect(installed.NodeRange.name).toBe("NodeRange");
  expect(installed.NodeRange.length).toBe(0);
  expect(() => Reflect.construct(installed.NodeRange, [])).toThrow(TypeError);
});

it("keeps the container accessors as own readonly accessors on NodeRange.prototype", () => {
  for (const name of ["startContainer", "endContainer"]) {
    const descriptor = Object.getOwnPropertyDescriptor(installed.NodeRange.prototype, name);
    expect(descriptor?.get).toBeTypeOf("function");
    expect(descriptor?.set).toBeUndefined();
    expect(descriptor?.enumerable).toBe(true);
    expect(() => descriptor?.get?.call({})).toThrow(TypeError);
  }
});

it("keeps Range and StaticRange instances readable and instanceof-compatible", () => {
  const first = boundaryNode(1, "abc");
  const second = boundaryNode(2, "xyz");

  const range = new RangeImpl(first);
  expect(range).toBeInstanceOf(RangeImpl);
  expect(range).toBeInstanceOf(installed.NodeRange);
  expect(range).toBeInstanceOf(AbstractRangeImpl);
  expect(range.startContainer).toBe(first);
  expect(range.endContainer).toBe(first);
  expect(range.startOffset).toBe(0);
  expect(range.endOffset).toBe(0);
  expect(range.collapsed).toBe(true);

  const staticRange = new StaticRangeImpl({
    startContainer: first,
    startOffset: 1,
    endContainer: second,
    endOffset: 3,
  });
  expect(staticRange).toBeInstanceOf(StaticRangeImpl);
  expect(staticRange).toBeInstanceOf(installed.NodeRange);
  expect(staticRange).toBeInstanceOf(AbstractRangeImpl);
  expect(staticRange.startContainer).toBe(first);
  expect(staticRange.endContainer).toBe(second);
  expect(staticRange.startOffset).toBe(1);
  expect(staticRange.endOffset).toBe(3);
  expect(staticRange.collapsed).toBe(false);

  // Re-parenting must not drop Range's own members or constants.
  const commonAncestor = Object.getOwnPropertyDescriptor(
    RangeImpl.prototype,
    "commonAncestorContainer",
  );
  expect(commonAncestor?.get).toBeTypeOf("function");
  for (const name of [
    "cloneRange",
    "setStart",
    "surroundContents",
    "getBoundingClientRect",
  ] as const) {
    expect(typeof RangeImpl.prototype[name]).toBe("function");
  }
  expect(RangeImpl.START_TO_START).toBe(0);
  expect(RangeImpl.END_TO_START).toBe(3);
});

it("throws on direct CaretPosition construction and builds one from the factory", () => {
  expect(() => new installed.CaretPosition()).toThrow(TypeError);

  const node = boundaryNode(3, "abc");
  const caret = createCaretPosition(node, 3);
  expect(caret.offsetNode).toBe(node);
  expect(caret.offset).toBe(3);
  expect(Object.prototype.toString.call(caret)).toBe("[object CaretPosition]");
});

it("returns a zero-width caret rect from the node or its element parent", () => {
  const plain = boundaryNode(4, "abc");
  Object.defineProperty(plain, "parentNode", { value: null });
  expect(createCaretPosition(plain, 1).getClientRect()).toBeNull();

  const withRect = boundaryNode(5, "abc");
  Object.defineProperty(withRect, "parentNode", { value: null });
  Object.defineProperty(withRect, "getBoundingClientRect", {
    value: () => ({ left: 5, top: 7, width: 100, height: 20 }),
  });
  const direct = createCaretPosition(withRect, 1).getClientRect();
  expect(direct?.width).toBe(0);
  expect(direct?.left).toBe(5);
  expect(direct?.top).toBe(7);
  expect(direct?.height).toBe(20);

  const child = boundaryNode(6, "abc");
  const parent = boundaryNode(7, "abc");
  Object.defineProperty(parent, "nodeType", { value: 1 });
  Object.defineProperty(parent, "getBoundingClientRect", {
    value: () => ({ left: 11, top: 13, width: 40, height: 8 }),
  });
  Object.defineProperty(child, "parentNode", { value: parent });
  const inherited = createCaretPosition(child, 2).getClientRect();
  expect(inherited?.width).toBe(0);
  expect(inherited?.left).toBe(11);
  expect(inherited?.height).toBe(8);
});

it("rejects a ReportingObserver without a function callback", () => {
  expect(() => Reflect.construct(installed.ReportingObserver, [])).toThrow(TypeError);
  expect(() => Reflect.construct(installed.ReportingObserver, [{}])).toThrow(TypeError);
  expect(() => Reflect.construct(installed.ReportingObserver, ["nope"])).toThrow(TypeError);
});

it("delivers queued reports asynchronously and filters by type", async () => {
  const seen: ReportImpl[][] = [];
  const observer = new installed.ReportingObserver((reports) => seen.push(reports), {
    types: ["intervention"],
  });
  observer.observe();

  const deprecation = createReport("deprecation", "https://a.test/", null);
  const intervention = createReport("intervention", "https://a.test/", null);
  queueReport(deprecation);
  queueReport(intervention);
  expect(seen).toEqual([]);

  await Promise.resolve();
  expect(seen).toEqual([[intervention]]);
});

it("delivers previously buffered reports once on observe()", async () => {
  const buffered = createReport("deprecation", "https://a.test/", null);
  queueReport(buffered);

  const seen: ReportImpl[][] = [];
  const observer = new installed.ReportingObserver((reports) => seen.push(reports), {
    buffered: true,
  });
  observer.observe();
  observer.observe();

  await Promise.resolve();
  expect(seen).toEqual([[buffered]]);
});

it("stops deliveries after disconnect() and drains with takeRecords()", async () => {
  const seen: ReportImpl[][] = [];
  const observer = new installed.ReportingObserver((reports) => seen.push(reports));
  observer.observe();
  const pending = createReport("deprecation", "https://a.test/", null);
  queueReport(pending);
  observer.disconnect();

  await Promise.resolve();
  expect(seen).toEqual([]);
  // disconnect() removes the observer but keeps its queued reports readable.
  expect(observer.takeRecords()).toEqual([pending]);

  const first = createReport("a", "https://a.test/", null);
  const second = createReport("b", "https://a.test/", null);
  observer.observe();
  queueReport(first);
  queueReport(second);
  expect(observer.takeRecords()).toEqual([first, second]);
  expect(observer.takeRecords()).toEqual([]);

  await Promise.resolve();
  expect(seen).toEqual([]);
});

it("caps the buffered report ring buffer in FIFO order", async () => {
  const reports = Array.from({ length: 150 }, (_unused, index) =>
    createReport(`type-${index}`, "https://a.test/", null),
  );
  for (const report of reports) queueReport(report);

  const seen: ReportImpl[][] = [];
  const observer = new installed.ReportingObserver((records) => seen.push(records), {
    buffered: true,
  });
  observer.observe();

  await Promise.resolve();
  expect(seen).toHaveLength(1);
  expect(seen[0]).toHaveLength(100);
  expect(seen[0][0]).toBe(reports[50]);
  expect(seen[0][99]).toBe(reports[149]);
});

it("caps an observing observer's pending queue in FIFO order", async () => {
  const seen: ReportImpl[][] = [];
  const observer = new installed.ReportingObserver((records) => seen.push(records));
  observer.observe();

  const reports = Array.from({ length: 150 }, (_unused, index) =>
    createReport(`type-${index}`, "https://a.test/", null),
  );
  for (const report of reports) queueReport(report);

  await Promise.resolve();
  expect(seen).toHaveLength(1);
  expect(seen[0]).toHaveLength(100);
  expect(seen[0][0]).toBe(reports[50]);
  expect(seen[0][99]).toBe(reports[149]);
});

it("serializes Report and ReportBody to plain JSON and rejects direct construction", () => {
  expect(() => new installed.Report()).toThrow(TypeError);
  expect(() => new installed.ReportBody()).toThrow(TypeError);

  const body = createReportBody({ id: "deprecation-1", message: "gone" });
  expect(body.toJSON()).toEqual({ id: "deprecation-1", message: "gone" });

  const report = createReport("deprecation", "https://a.test/", body);
  expect(report.type).toBe("deprecation");
  expect(report.url).toBe("https://a.test/");
  expect(report.body).toBe(body);
  expect(report.toJSON()).toEqual({
    type: "deprecation",
    url: "https://a.test/",
    body: { id: "deprecation-1", message: "gone" },
  });
  expect(createReport("intervention", "https://a.test/", null).toJSON()).toEqual({
    type: "intervention",
    url: "https://a.test/",
    body: null,
  });
});

it("rejects direct NotRestoredReasons construction and exposes brand-checked accessors", () => {
  expect(() => new installed.NotRestoredReasons()).toThrow(TypeError);
  expect(() => new installed.NotRestoredReasonDetails()).toThrow(TypeError);

  for (const name of ["src", "id", "name", "url", "reasons", "children", "toJSON"]) {
    const descriptor = Object.getOwnPropertyDescriptor(
      installed.NotRestoredReasons.prototype,
      name,
    );
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.get ?? descriptor?.value).toBeTypeOf("function");
    expect(() => {
      const member = descriptor?.get ?? descriptor?.value;
      if (typeof member === "function") Reflect.apply(member, {}, []);
    }).toThrow(TypeError);
  }
  for (const name of ["reason", "toJSON"]) {
    const descriptor = Object.getOwnPropertyDescriptor(
      installed.NotRestoredReasonDetails.prototype,
      name,
    );
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.get ?? descriptor?.value).toBeTypeOf("function");
    expect(() => {
      const member = descriptor?.get ?? descriptor?.value;
      if (typeof member === "function") Reflect.apply(member, {}, []);
    }).toThrow(TypeError);
  }
});

it("serializes NotRestoredReasons children recursively", () => {
  const reasons = createNotRestoredReasons({
    src: "https://a.test/frame",
    id: "frame-id",
    name: "frame-name",
    url: "https://a.test/",
    reasons: [createNotRestoredReasonDetails("unload-listener")],
    children: [createNotRestoredReasons({ name: "child", url: "https://a.test/child" })],
  });

  expect(reasons.src).toBe("https://a.test/frame");
  expect(reasons.id).toBe("frame-id");
  expect(reasons.name).toBe("frame-name");
  expect(reasons.url).toBe("https://a.test/");
  expect(reasons.reasons?.[0].reason).toBe("unload-listener");
  expect(Object.isFrozen(reasons.reasons)).toBe(true);
  expect(Object.isFrozen(reasons.children)).toBe(true);
  expect(reasons.toJSON()).toEqual({
    src: "https://a.test/frame",
    id: "frame-id",
    name: "frame-name",
    url: "https://a.test/",
    reasons: [{ reason: "unload-listener" }],
    children: [
      {
        src: null,
        id: null,
        name: "child",
        url: "https://a.test/child",
        reasons: null,
        children: null,
      },
    ],
  });
});

it("links VisibilityStateEntry onto the supplied PerformanceEntry", () => {
  expect(createVisibilityStateEntryClass(FakePerformanceEntry)).toBe(
    installed.VisibilityStateEntry,
  );
  expect(Object.getPrototypeOf(installed.VisibilityStateEntry)).toBe(FakePerformanceEntry);
  expect(Object.getPrototypeOf(installed.VisibilityStateEntry.prototype)).toBe(
    FakePerformanceEntry.prototype,
  );
  expect(() => new installed.VisibilityStateEntry()).toThrow(TypeError);
});

it("exposes the entry members as own readonly getters", () => {
  const entry = createVisibilityStateEntry("hidden", 12.5);
  expect(entry).toBeInstanceOf(installed.VisibilityStateEntry);
  expect(entry.name).toBe("hidden");
  expect(entry.entryType).toBe("visibility-state");
  expect(entry.startTime).toBe(12.5);
  expect(entry.duration).toBe(0);

  for (const name of ["name", "entryType", "startTime", "duration"]) {
    const descriptor = Object.getOwnPropertyDescriptor(
      installed.VisibilityStateEntry.prototype,
      name,
    );
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.get).toBeTypeOf("function");
    expect(descriptor?.set).toBeUndefined();
  }
});

it("defaults the optional TouchInit members", () => {
  const touch = new installed.Touch({ identifier: 1, target });
  expect(touch.identifier).toBe(1);
  expect(touch.target).toBe(target);
  expect(touch.touchType).toBe("direct");
  expect(Object.prototype.toString.call(touch)).toBe("[object Touch]");

  const zeroMembers = [
    "screenX",
    "screenY",
    "clientX",
    "clientY",
    "pageX",
    "pageY",
    "radiusX",
    "radiusY",
    "rotationAngle",
    "force",
    "altitudeAngle",
    "azimuthAngle",
  ] as const;
  for (const name of zeroMembers) expect(touch[name]).toBe(0);
});

it("rejects invalid TouchInit members", () => {
  expect(() => Reflect.construct(installed.Touch, [])).toThrow(TypeError);
  expect(() => Reflect.construct(installed.Touch, [{ target }])).toThrow(TypeError);
  expect(() => Reflect.construct(installed.Touch, [{ identifier: 1 }])).toThrow(TypeError);
  expect(() =>
    Reflect.construct(installed.Touch, [{ identifier: 1, target, clientX: Number.NaN }]),
  ).toThrow(TypeError);
  expect(() =>
    Reflect.construct(installed.Touch, [
      { identifier: 1, target, force: Number.POSITIVE_INFINITY },
    ]),
  ).toThrow(TypeError);
  expect(() =>
    Reflect.construct(installed.Touch, [{ identifier: 1, target, touchType: "laser" }]),
  ).toThrow(TypeError);
});

it("builds a TouchList with indexed access, item() and iteration", () => {
  const first = new installed.Touch({ identifier: 1, target });
  const second = new installed.Touch({ identifier: 2, target });
  const list = createTouchList([first, second]);

  expect(() => new installed.TouchList()).toThrow(TypeError);
  expect(list.length).toBe(2);
  expect(list.item(0)).toBe(first);
  expect(list.item(1)).toBe(second);
  expect(list.item(99)).toBeNull();
  expect(list[0]).toBe(first);
  expect(list[1]).toBe(second);
  expect(Array.from(list)).toEqual([first, second]);
  expect(Object.prototype.toString.call(list)).toBe("[object TouchList]");
});

it("rejects direct Worklet construction and never throws synchronously from addModule", async () => {
  expect(() => new installed.Worklet()).toThrow(TypeError);

  const worklet = createWorklet();
  expect(worklet.addModule.length).toBe(1);

  let pending: Promise<void> | undefined;
  expect(() => {
    pending = Reflect.apply(worklet.addModule, worklet, []);
  }).not.toThrow();
  await expect(pending).rejects.toBeInstanceOf(TypeError);
  await expect(pending).rejects.toMatchObject({
    message: "Failed to execute 'addModule' on 'Worklet': 1 argument required, but only 0 present.",
  });

  await expect(
    Reflect.apply(installed.Worklet.prototype.addModule, {}, ["https://a.test/w.js"]),
  ).rejects.toBeInstanceOf(TypeError);
});

it("rejects invalid credentials and invalid module URLs", async () => {
  const worklet = createWorklet();
  await expect(
    worklet.addModule("https://a.test/w.js", { credentials: "sometimes" }),
  ).rejects.toBeInstanceOf(TypeError);
  await expect(worklet.addModule("not a url")).rejects.toMatchObject({
    name: "SyntaxError",
    message: "Invalid module URL",
  });
  await expect(worklet.addModule("https://a.test/w.js")).rejects.toMatchObject({
    name: "AbortError",
  });
});

it("invokes an injected module loader", async () => {
  const calls: string[] = [];
  const worklet = createWorklet((url) => {
    calls.push(url);
    return Promise.resolve();
  });

  await worklet.addModule("https://a.test/w.js", { credentials: "same-origin" });
  expect(calls).toEqual(["https://a.test/w.js"]);
});

it("patches an existing Worklet stub prototype", async () => {
  class StubWorklet {
    addModule(): Promise<void> {
      return Promise.resolve();
    }
  }

  expect(patchWorkletPrototype(StubWorklet)).toBe(installed.Worklet);
  expect(Object.getPrototypeOf(StubWorklet.prototype)).toBe(installed.Worklet.prototype);

  const stub = new StubWorklet();
  await expect(Reflect.apply(stub.addModule, stub, ["https://a.test/w.js"])).rejects.toMatchObject({
    name: "AbortError",
  });
});

it("rejects a foreign receiver on every brand-checked member", () => {
  const brandChecked: Array<[object, readonly string[]]> = [
    [installed.NodeRange.prototype, ["startContainer", "endContainer"]],
    [installed.CaretPosition.prototype, ["offsetNode", "offset", "getClientRect"]],
    [installed.ReportBody.prototype, ["toJSON"]],
    [installed.Report.prototype, ["type", "url", "body", "toJSON"]],
    [installed.ReportingObserver.prototype, ["observe", "disconnect", "takeRecords"]],
    [installed.NotRestoredReasonDetails.prototype, ["reason", "toJSON"]],
    [
      installed.NotRestoredReasons.prototype,
      ["src", "id", "name", "url", "reasons", "children", "toJSON"],
    ],
    [installed.VisibilityStateEntry.prototype, ["name", "entryType", "startTime", "duration"]],
    [installed.Touch.prototype, ["identifier", "target", "clientX", "touchType"]],
    [installed.TouchList.prototype, ["length", "item"]],
  ];

  for (const [proto, names] of brandChecked) {
    for (const name of names) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(descriptor, name).toBeDefined();
      const member = descriptor?.get ?? descriptor?.value;
      expect(member, name).toBeTypeOf("function");
      if (typeof member !== "function") continue;
      expect(() => Reflect.apply(member, {}, []), name).toThrow(TypeError);
    }
  }
});

it("installs idempotently and preserves the Range constants", () => {
  const again = installMiscWebApiIdlGaps({
    AbstractRange: AbstractRangeImpl,
    Range: RangeImpl,
    StaticRange: StaticRangeImpl,
    PerformanceEntry: FakePerformanceEntry,
  });

  expect(again.NodeRange).toBe(installed.NodeRange);
  expect(again.Touch).toBe(installed.Touch);
  expect(again.Worklet).toBe(installed.Worklet);
  expect(Object.getPrototypeOf(RangeImpl)).toBe(installed.NodeRange);
  expect(Object.getPrototypeOf(RangeImpl.prototype)).toBe(installed.NodeRange.prototype);
  expect(Object.getPrototypeOf(StaticRangeImpl.prototype)).toBe(installed.NodeRange.prototype);
  expect(RangeImpl.START_TO_START).toBe(0);
  expect(RangeImpl.START_TO_END).toBe(1);
  expect(RangeImpl.END_TO_END).toBe(2);
  expect(RangeImpl.END_TO_START).toBe(3);
});
