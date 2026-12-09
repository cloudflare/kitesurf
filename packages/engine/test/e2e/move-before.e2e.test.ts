// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// moveBefore is the atomic move: the same node is reparented, so its state (a dirty input value)
// survives. Both ends must be connected, and a bad reference child keeps insertBefore's error.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Element {
    moveBefore(node: Node, child: Node | null): void;
  }
}

const MARKUP = '<!doctype html><div id="a"><span id="n">x</span></div><div id="b"></div>';

test("moveBefore reparents the same node and keeps its state", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const a = document.getElementById("a") as HTMLElement;
    const b = document.getElementById("b") as HTMLElement;
    const node = document.getElementById("n") as HTMLElement;
    const input = document.createElement("input");
    input.value = "dirty";
    a.appendChild(input);
    b.moveBefore(node, null);
    b.moveBefore(input, null);
    return {
      nodeParent: node.parentNode === b,
      inputParent: input.parentNode === b,
      value: input.value,
      order: Array.from(b.children).map((child) => child.id || child.tagName.toLowerCase()),
    };
  });
  expect(result.nodeParent).toBe(true);
  expect(result.inputParent).toBe(true);
  expect(result.value).toBe("dirty");
  expect(result.order).toEqual(["n", "input"]);
}, 120_000);

test("moveBefore reorders within the same parent", async ({ page }) => {
  await setContent(page, '<!doctype html><div id="a"><i id="one"></i><i id="two"></i></div>');
  const result = await page.evaluate(() => {
    const one = document.getElementById("one") as HTMLElement;
    const two = document.getElementById("two") as HTMLElement;
    (one.parentNode as HTMLElement).moveBefore(two, one);
    return Array.from(one.parentNode?.children ?? []).map((child) => child.id);
  });
  expect(result).toEqual(["two", "one"]);
}, 120_000);

test("moveBefore requires connected endpoints", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const b = document.getElementById("b") as HTMLElement;
    const detached = document.createElement("div");
    let disconnected = "";
    try {
      b.moveBefore(detached, null);
    } catch (error) {
      disconnected = (error as Error).name;
    }
    let intoDetached = "";
    const connected = document.createElement("span");
    b.appendChild(connected);
    try {
      detached.moveBefore(connected, null);
    } catch (error) {
      intoDetached = (error as Error).name;
    }
    return { disconnected, intoDetached };
  });
  expect(result).toEqual({
    disconnected: "HierarchyRequestError",
    intoDetached: "HierarchyRequestError",
  });
}, 120_000);

test("moveBefore keeps insertBefore's reference-child error", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const a = document.getElementById("a") as HTMLElement;
    const b = document.getElementById("b") as HTMLElement;
    const node = document.getElementById("n") as HTMLElement;
    let name = "";
    try {
      b.moveBefore(node, a);
    } catch (error) {
      name = (error as Error).name;
    }
    return name;
  });
  expect(result).toBe("NotFoundError");
}, 120_000);

// Negative control: insertBefore and appendChild still work and moveBefore is an own member of
// each interface that the proposal extends.
test("insertBefore still works and moveBefore is an own interface member", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const b = document.getElementById("b") as HTMLElement;
    const node = document.getElementById("n") as HTMLElement;
    b.insertBefore(node, null);
    const moved = b.firstChild === node;
    return {
      moved,
      element: Object.prototype.hasOwnProperty.call(Element.prototype, "moveBefore"),
      document: Object.prototype.hasOwnProperty.call(Document.prototype, "moveBefore"),
      fragment: Object.prototype.hasOwnProperty.call(DocumentFragment.prototype, "moveBefore"),
    };
  });
  expect(result).toEqual({ moved: true, element: true, document: true, fragment: true });
}, 120_000);
