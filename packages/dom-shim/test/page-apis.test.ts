// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { ELEMENT_NODE, TEXT_NODE } from "../src/constants.js";
import { rawCaretPositionFromPoint } from "../src/collections.js";
import { Element } from "../src/element/element.js";
import { GenericNode } from "../src/node-base.js";
import { cache } from "../src/registries.js";
import { initState, setNodeFor } from "../src/state.js";
import { startViewTransitionFor, ViewTransition } from "../src/view-transition.js";

function asDomHandle(stub: object): DomHandle {
  const value: unknown = stub;
  return value as DomHandle;
}

const fakeDom = {
  layoutMode: () => "full",
  viewportSize: () => new Uint32Array([800, 600]),
  caretFromPoint: () => [2, 3],
  shadowHostId: () => -1,
  containingShadowRootId: () => -1,
  assignedSlotOf: () => -1,
};

function node(id: number, nodeType: number, localName = "div"): GenericNode {
  return new GenericNode(id, {
    nodeType,
    nodeName: nodeType === TEXT_NODE ? "#text" : localName.toUpperCase(),
    localName,
    nodeValue: "",
  });
}

describe("page APIs", () => {
  beforeEach(() => {
    initState(asDomHandle(fakeDom), "about:blank", "", {
      pageUrl: "about:blank",
      initialCookieString: "",
      getScrollOffset: () => ({ x: 0, y: 0 }),
    });
  });

  it("runs a view transition callback asynchronously and resolves its promises", async () => {
    const target = {};
    let ran = false;
    const transition = startViewTransitionFor(target, () => {
      ran = true;
      return 42;
    });
    expect(transition).toBeInstanceOf(ViewTransition);
    expect(ran).toBe(false);
    await expect(transition.updateCallbackDone).resolves.toBeUndefined();
    expect(ran).toBe(true);
    await expect(transition.ready).resolves.toBeUndefined();
    await expect(transition.finished).resolves.toBeUndefined();
  });

  it("exposes types, skips the previous transition, and rejects ready on skip", async () => {
    const target = {};
    const first = startViewTransitionFor(target, { types: ["slide"], update: () => "one" });
    expect([...first.types]).toEqual(["slide"]);
    const second = startViewTransitionFor(target, () => undefined);
    await expect(first.ready).rejects.toMatchObject({ name: "AbortError" });
    await expect(first.updateCallbackDone).resolves.toBeUndefined();
    await expect(second.finished).resolves.toBeUndefined();
    const third = startViewTransitionFor({}, () => undefined);
    third.skipTransition();
    await expect(third.ready).rejects.toMatchObject({ name: "AbortError" });
    await expect(third.finished).resolves.toBeUndefined();
  });

  it("rejects all view transition promises when the update callback throws", async () => {
    const error = new Error("boom");
    const transition = startViewTransitionFor({}, () => {
      throw error;
    });
    await expect(transition.updateCallbackDone).rejects.toBe(error);
    await expect(transition.ready).rejects.toBe(error);
    await expect(transition.finished).rejects.toBe(error);
  });

  it("rejects requestFullscreen with TypeError and fires fullscreenerror", async () => {
    const target = node(1, ELEMENT_NODE);
    setNodeFor((id) => (id === 1 ? target : null));
    // Listener lookup reads the canonical wrapper from the cache, which a real element gets
    // when nodeFor builds it; the hand-made node has to be registered the same way.
    cache.set(1, target);
    const events: string[] = [];
    target.addEventListener("fullscreenerror", (event: { type: string }) => {
      events.push(event.type);
    });
    const promise: Promise<void> = Reflect.apply(Element.prototype.requestFullscreen, target, []);
    await expect(promise).rejects.toThrow(TypeError);
    await Promise.resolve();
    expect(events).toEqual(["fullscreenerror"]);
  });

  it("returns a CaretPosition from a viewport hit and validates options", () => {
    const text = node(2, TEXT_NODE, "");
    setNodeFor((id) => (id === 2 ? text : null));
    const hit = rawCaretPositionFromPoint(10, 20);
    expect(hit?.node).toBe(text);
    expect(hit?.offset).toBe(3);
    expect(rawCaretPositionFromPoint(-1, 20)).toBeNull();
    expect(() => rawCaretPositionFromPoint(10, 20, { shadowRoots: 42 })).toThrow(TypeError);
  });
});
