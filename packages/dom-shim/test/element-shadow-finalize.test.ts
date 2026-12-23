// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { Element } from "../src/element/index.js";
import { HTMLElement } from "../src/element/html-element.js";
import { buildDocument } from "../src/index.js";

function buildMinimalDocument(): void {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- minimal DomHandle fixture.
  const dom = {
    documentNodeId: () => 0,
    startupScan: () => ({ namedIds: [], shadowTemplates: [] }),
    shadowRootId: () => -1,
    shadowHostId: () => -1,
    containingShadowRootId: () => -1,
    assignedSlotOf: () => -1,
    // Node 1 is the test element, connected to the document at node 0 and focusable.
    parentId: (id: number) => (id === 1 ? 0 : -1),
    childIds: () => [],
    childCount: () => 0,
    childIdAt: () => -1,
    elementChildIds: () => new Uint32Array(0),
    attributeList: (id: number) => ({
      attributes: id === 1 ? ["tabindex", "0"] : [],
      attributeNamespaces: [],
    }),
    nodeInfo: () => null,
    setAttribute: () => false,
    removeAttribute: () => false,
  } as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(dom, { pageUrl: "https://example.test/", initialCookieString: "" });
}

it("finalizes the shadow DOM members shadow.ts installs on Element.prototype", () => {
  buildMinimalDocument();

  const shadowRoot = Object.getOwnPropertyDescriptor(Element.prototype, "shadowRoot");
  expect(shadowRoot?.get?.name).toBe("get shadowRoot");
  expect(() => shadowRoot?.get?.call({})).toThrow(TypeError);
  expect(Element.prototype.attachShadow.name).toBe("attachShadow");
  expect(Element.prototype.getHTML.name).toBe("getHTML");
  expect(Element.prototype.setHTMLUnsafe.name).toBe("setHTMLUnsafe");
  const attachShadow = Element.prototype.attachShadow as (this: unknown, init: unknown) => unknown;
  expect(() => attachShadow.call({}, { mode: "open" })).toThrow(TypeError);
});

it("gives HTMLElement its own click, focus, and blur methods", () => {
  buildMinimalDocument();

  for (const name of ["click", "focus", "blur"] as const) {
    const elementMethod = Element.prototype[name];
    const htmlMethod = HTMLElement.prototype[name];
    expect(htmlMethod).not.toBe(elementMethod);
    expect(htmlMethod.name).toBe(elementMethod.name);
    expect(htmlMethod.length).toBe(0);
    expect(() => (htmlMethod as (this: unknown) => void).call({})).toThrow(TypeError);
  }

  const el = new HTMLElement(1, {
    nodeType: 1,
    nodeName: "DIV",
    localName: "div",
    nodeValue: "",
  });
  const events: string[] = [];
  el.dispatchEvent = ((event: { type: string }) => {
    events.push(event.type);
    return true;
  }) as typeof el.dispatchEvent;
  el.click();
  el.focus();
  el.blur();
  expect(events).toContain("click");
  expect(events).toContain("focus");
  expect(events).toContain("blur");
});
