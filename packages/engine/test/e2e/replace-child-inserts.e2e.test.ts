// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

test("an element that replaceChild inserts runs, loads and connects", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/iframe-host.html", {
    waitUntil: "load",
    timeout: 30000,
  });
  const result = await page.evaluate(async () => {
    const connected: string[] = [];
    customElements.define(
      "x-r",
      class extends HTMLElement {
        connectedCallback() {
          connected.push((this.parentNode as Element).id);
        }
      },
    );
    const parent = Object.assign(document.createElement("div"), { id: "parent" });
    const frameParent = document.createElement("div");
    parent.append(document.createElement("p"));
    frameParent.append(document.createElement("p"));
    document.body.append(parent, frameParent);
    const observer = new MutationObserver(() => {});
    observer.observe(parent, { childList: true });
    const replaceFirst = (element: Element) => parent.replaceChild(element, parent.firstChild!);

    const script = document.createElement("script");
    script.textContent = "globalThis.__ran = true;";
    replaceFirst(script);
    replaceFirst(document.createElement("x-r"));
    parent.firstElementChild!.replaceWith(document.createElement("i"), document.createElement("b"));
    const records = observer
      .takeRecords()
      .map(({ addedNodes, removedNodes }) => [addedNodes.length, removedNodes.length]);

    const removed = parent.firstChild!;
    const range = document.createRange();
    range.selectNode(removed);
    range.deleteContents();

    const frame = document.createElement("iframe");
    frame.srcdoc = "<p>frame</p>";
    const loaded = new Promise((resolve) => {
      frame.addEventListener("load", () => resolve("loaded"), { once: true });
    });
    frameParent.replaceChild(frame, frameParent.firstChild!);
    return {
      ran: Reflect.get(globalThis, "__ran"),
      connected,
      records,
      parentAfterDelete: removed.parentNode,
      left: parent.innerHTML,
      frame: await loaded,
    };
  });

  expect(result).toEqual({
    ran: true,
    connected: ["parent"],
    records: [
      [1, 1],
      [1, 1],
      [2, 1],
    ],
    parentAfterDelete: null,
    left: "<b></b>",
    frame: "loaded",
  });
});
