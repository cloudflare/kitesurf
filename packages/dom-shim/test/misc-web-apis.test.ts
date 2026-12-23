// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { TEXT_NODE } from "../src/constants.js";
import { GenericNode } from "../src/node-base.js";
import { AbstractRangeImpl, RangeImpl, StaticRangeImpl } from "../src/range.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import { createCaretPosition, installMiscWebApiIdlGaps } from "../src/misc-web-apis.js";

// Mirrors the finalization index.ts performs before installation.
finalizeInterface(AbstractRangeImpl, idlInterfaceMeta("AbstractRange", { brandAttrs: true }));
finalizeInterface(RangeImpl, idlInterfaceMeta("Range", { brandOps: true, brandAttrs: true }));
finalizeInterface(StaticRangeImpl, idlInterfaceMeta("StaticRange", { brandAttrs: true }));

const installed = installMiscWebApiIdlGaps({
  AbstractRange: AbstractRangeImpl,
  Range: RangeImpl,
  StaticRange: StaticRangeImpl,
});

function boundaryNode(id: number, nodeValue = ""): GenericNode {
  return new GenericNode(id, {
    nodeType: TEXT_NODE,
    nodeName: "#text",
    localName: "",
    nodeValue,
  });
}

it("links NodeRange and keeps Range and StaticRange instances readable", () => {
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

  for (const name of ["startContainer", "endContainer"]) {
    const descriptor = Object.getOwnPropertyDescriptor(installed.NodeRange.prototype, name);
    expect(descriptor?.get).toBeTypeOf("function");
    expect(descriptor?.set).toBeUndefined();
    expect(descriptor?.enumerable).toBe(true);
    expect(() => descriptor?.get?.call({})).toThrow(TypeError);
  }

  const again = installMiscWebApiIdlGaps({
    AbstractRange: AbstractRangeImpl,
    Range: RangeImpl,
    StaticRange: StaticRangeImpl,
  });
  expect(again.NodeRange).toBe(installed.NodeRange);
  expect(Object.getPrototypeOf(RangeImpl)).toBe(installed.NodeRange);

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
  expect(RangeImpl.START_TO_END).toBe(1);
  expect(RangeImpl.END_TO_END).toBe(2);
  expect(RangeImpl.END_TO_START).toBe(3);
});

it("builds CaretPosition from the factory and returns zero-width rects", () => {
  expect(() => new installed.CaretPosition()).toThrow(TypeError);

  const node = boundaryNode(3, "abc");
  const caret = createCaretPosition(node, 3);
  expect(caret.offsetNode).toBe(node);
  expect(caret.offset).toBe(3);
  expect(Object.prototype.toString.call(caret)).toBe("[object CaretPosition]");
  for (const name of ["offsetNode", "offset", "getClientRect"]) {
    const descriptor = Object.getOwnPropertyDescriptor(installed.CaretPosition.prototype, name);
    expect(descriptor, name).toBeDefined();
    const member = descriptor?.get ?? descriptor?.value;
    expect(member, name).toBeTypeOf("function");
    if (typeof member !== "function") continue;
    expect(() => Reflect.apply(member, {}, []), name).toThrow(TypeError);
  }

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
