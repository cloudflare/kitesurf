// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLSlotElement.assignedNodes/assignedElements with { flatten: true }, per
// https://dom.spec.whatwg.org/#find-flattened-slottables

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("flatten follows slots nested in shadow trees", async ({ page }) => {
  await setContent(page, `<div id="host"><span id="a"></span></div>`);
  const result = await page.evaluate(() => {
    const find = <T extends Element>(root: ParentNode, selector: string): T => {
      const el = root.querySelector<T>(selector);
      if (!el) throw new Error(`missing ${selector}`);
      return el;
    };
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const host = find<HTMLElement>(document, "#host");
    const outer = host.attachShadow({ mode: "open" });
    outer.innerHTML = '<div id="innerHost"><slot id="outerSlot"></slot><span id="b"></span></div>';

    const innerHost = find<HTMLElement>(outer, "#innerHost");
    const inner = innerHost.attachShadow({ mode: "open" });
    inner.innerHTML = '<slot id="innerSlot"></slot>';

    const innerSlot = find<HTMLSlotElement>(inner, "#innerSlot");
    const outerSlot = find<HTMLSlotElement>(outer, "#outerSlot");

    return {
      direct: innerSlot.assignedNodes().map(label),
      flatten: innerSlot.assignedNodes({ flatten: true }).map(label),
      flattenElements: innerSlot.assignedElements({ flatten: true }).map((n) => n.id),
      explicitUndefined: innerSlot.assignedNodes(undefined).map(label),
      flattenFalse: innerSlot.assignedNodes({ flatten: false }).map(label),
      outerSlotDirect: outerSlot.assignedNodes().map(label),
    };
  });

  expect(result.direct).toEqual(["outerSlot", "b"]);
  expect(result.flatten).toEqual(["a", "b"]);
  expect(result.flattenElements).toEqual(["a", "b"]);
  expect(result.explicitUndefined).toEqual(["outerSlot", "b"]);
  expect(result.flattenFalse).toEqual(["outerSlot", "b"]);
  expect(result.outerSlotDirect).toEqual(["a"]);
});

test("flatten uses slottable fallback children of an empty shadow-tree slot", async ({ page }) => {
  await setContent(page, `<div id="host"></div>`);
  const result = await page.evaluate(() => {
    const find = <T extends Element>(root: ParentNode, selector: string): T => {
      const el = root.querySelector<T>(selector);
      if (!el) throw new Error(`missing ${selector}`);
      return el;
    };
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const host = find<HTMLElement>(document, "#host");
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = '<slot id="fb"><!--ignored-->text<em id="em"></em></slot>';

    const fb = find<HTMLSlotElement>(root, "#fb");
    return {
      direct: fb.assignedNodes().map(label),
      flatten: fb.assignedNodes({ flatten: true }).map(label),
      flattenElements: fb.assignedElements({ flatten: true }).map((n) => n.id),
    };
  });

  expect(result.direct).toEqual([]);
  expect(result.flatten).toEqual(["#text", "em"]);
  expect(result.flattenElements).toEqual(["em"]);
});

test("flatten recurses into a nested slot's fallback content", async ({ page }) => {
  await setContent(page, `<div id="hostA"></div>`);
  const result = await page.evaluate(() => {
    const find = <T extends Element>(root: ParentNode, selector: string): T => {
      const el = root.querySelector<T>(selector);
      if (!el) throw new Error(`missing ${selector}`);
      return el;
    };
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const hostA = find<HTMLElement>(document, "#hostA");
    const outer = hostA.attachShadow({ mode: "open" });
    outer.innerHTML = '<div id="hostB"><slot id="outerSlot"><b id="outerFb"></b></slot></div>';

    const hostB = find<HTMLElement>(outer, "#hostB");
    const inner = hostB.attachShadow({ mode: "open" });
    inner.innerHTML = '<slot id="innerSlot"></slot>';

    const innerSlot = find<HTMLSlotElement>(inner, "#innerSlot");
    const outerSlot = find<HTMLSlotElement>(outer, "#outerSlot");
    return {
      outerSlotDirect: outerSlot.assignedNodes().map(label),
      innerSlotDirect: innerSlot.assignedNodes().map(label),
      innerSlotFlatten: innerSlot.assignedNodes({ flatten: true }).map(label),
    };
  });

  expect(result.outerSlotDirect).toEqual([]);
  expect(result.innerSlotDirect).toEqual(["outerSlot"]);
  expect(result.innerSlotFlatten).toEqual(["outerFb"]);
});

test("flatten does not descend into a document-tree slot", async ({ page }) => {
  await setContent(
    page,
    `<div id="host"><slot id="docSlot"><span id="docFallback"></span></slot></div>`,
  );
  const result = await page.evaluate(() => {
    const find = <T extends Element>(root: ParentNode, selector: string): T => {
      const el = root.querySelector<T>(selector);
      if (!el) throw new Error(`missing ${selector}`);
      return el;
    };
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const host = find<HTMLElement>(document, "#host");
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = '<slot id="shadowSlot"></slot>';

    const docSlot = find<HTMLSlotElement>(document, "#docSlot");
    const shadowSlot = find<HTMLSlotElement>(root, "#shadowSlot");
    return {
      docSlotDirect: docSlot.assignedNodes().map(label),
      docSlotFlatten: docSlot.assignedNodes({ flatten: true }).map(label),
      shadowSlotDirect: shadowSlot.assignedNodes().map(label),
      shadowSlotFlatten: shadowSlot.assignedNodes({ flatten: true }).map(label),
    };
  });

  expect(result.docSlotDirect).toEqual([]);
  expect(result.docSlotFlatten).toEqual([]);
  expect(result.shadowSlotDirect).toEqual(["docSlot"]);
  expect(result.shadowSlotFlatten).toEqual(["docSlot"]);
});

test("flatten keeps assigned nodes ahead of fallback and ignores detached slots", async ({
  page,
}) => {
  await setContent(page, `<div id="host"><span id="assigned"></span></div>`);
  const result = await page.evaluate(() => {
    const find = <T extends Element>(root: ParentNode, selector: string): T => {
      const el = root.querySelector<T>(selector);
      if (!el) throw new Error(`missing ${selector}`);
      return el;
    };
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const host = find<HTMLElement>(document, "#host");
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = '<slot id="s"><em id="fbChild"></em></slot>';
    const slot = find<HTMLSlotElement>(root, "#s");

    const detached = document.createElement("slot");
    detached.append(document.createElement("span"));

    return {
      assignedFlatten: slot.assignedNodes({ flatten: true }).map(label),
      assignedElementsFlatten: slot.assignedElements({ flatten: true }).map((n) => n.id),
      detachedFlatten: detached.assignedNodes({ flatten: true }).map(label),
      detachedElementsFlatten: detached.assignedElements({ flatten: true }).length,
    };
  });

  expect(result.assignedFlatten).toEqual(["assigned"]);
  expect(result.assignedElementsFlatten).toEqual(["assigned"]);
  expect(result.detachedFlatten).toEqual([]);
  expect(result.detachedElementsFlatten).toBe(0);
});
