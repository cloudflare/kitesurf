// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// DOM §2.9: the event path is built once, retargeted from that snapshot, and only reaches
// window for a tree that is connected to the page document.
// https://dom.spec.whatwg.org/#concept-event-dispatch

test("composed events reach window only from a connected tree", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const labels = new Map<EventTarget, string>();
    const named = <T extends EventTarget>(target: T, label: string): T => {
      labels.set(target, label);
      return target;
    };
    named(window, "window");
    named(document, "document");
    named(document.documentElement, "html");
    named(document.body, "body");
    const pathOf = (event: Event): string[] =>
      event.composedPath().map((target) => labels.get(target) ?? "unlabelled");

    // A detached tree ends its walk at the detached host, so window is not in the path.
    const detachedHost = named(document.createElement("div"), "detachedHost");
    const detachedRoot = named(detachedHost.attachShadow({ mode: "open" }), "detachedRoot");
    const detachedTarget = named(
      detachedRoot.appendChild(document.createElement("span")),
      "detachedTarget",
    );
    let detachedWindowHits = 0;
    const onDetached = () => detachedWindowHits++;
    window.addEventListener("rc1-detached", onDetached);
    let detachedPath: string[] = [];
    detachedTarget.addEventListener("rc1-detached", (event) => {
      detachedPath = pathOf(event);
    });
    detachedTarget.dispatchEvent(new Event("rc1-detached", { bubbles: true, composed: true }));
    window.removeEventListener("rc1-detached", onDetached);

    // A connected tree puts window last in the path and invokes its listeners.
    const host = named(document.createElement("div"), "host");
    document.body.append(host);
    const root = named(host.attachShadow({ mode: "open" }), "root");
    const target = named(root.appendChild(document.createElement("span")), "target");
    let connectedWindowHits = 0;
    const onConnected = () => connectedWindowHits++;
    window.addEventListener("rc1-connected", onConnected);
    let connectedPath: string[] = [];
    target.addEventListener("rc1-connected", (event) => {
      connectedPath = pathOf(event);
    });
    target.dispatchEvent(new Event("rc1-connected", { bubbles: true, composed: true }));
    window.removeEventListener("rc1-connected", onConnected);

    // load events on a connected node stop at the document.
    const image = named(document.createElement("img"), "image");
    document.body.append(image);
    let loadPath: string[] = [];
    image.addEventListener("load", (event) => {
      loadPath = pathOf(event);
    });
    image.dispatchEvent(new Event("load"));

    return { detachedPath, detachedWindowHits, connectedPath, connectedWindowHits, loadPath };
  })) as {
    detachedPath: string[];
    detachedWindowHits: number;
    connectedPath: string[];
    connectedWindowHits: number;
    loadPath: string[];
  };

  expect(report.detachedPath).toEqual(["detachedTarget", "detachedRoot", "detachedHost"]);
  expect(report.detachedWindowHits).toBe(0);
  expect(report.connectedPath).toEqual([
    "target",
    "root",
    "host",
    "body",
    "html",
    "document",
    "window",
  ]);
  expect(report.connectedWindowHits).toBe(1);
  expect(report.loadPath).toEqual(["image", "body", "html", "document"]);
});

test("window.event is scoped to listeners outside the shadow trees", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const before = window.event;

    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "closed" });
    const target = root.appendChild(document.createElement("span"));

    let insideShadowIsUndefined = false;
    let atHostIsEvent = false;
    let atDocumentIsEvent = false;
    target.addEventListener("rc6", () => {
      insideShadowIsUndefined = window.event === undefined;
    });
    host.addEventListener("rc6", (event) => {
      atHostIsEvent = window.event === event;
    });
    document.addEventListener("rc6", (event) => {
      atDocumentIsEvent = window.event === event;
    });
    target.dispatchEvent(new Event("rc6", { bubbles: true, composed: true }));

    // A light-DOM listener that moves the target into a shadow tree does not change what
    // the other listeners on the same at-target entry see.
    const moveHost = document.createElement("div");
    document.body.append(moveHost);
    const moveRoot = moveHost.attachShadow({ mode: "open" });
    const moveTarget = document.createElement("div");
    document.body.append(moveTarget);
    let afterMoveIsEvent = false;
    moveTarget.addEventListener("rc6-move", () => {
      moveRoot.append(moveTarget);
    });
    moveTarget.addEventListener("rc6-move", (event) => {
      afterMoveIsEvent = window.event === event;
    });
    moveTarget.dispatchEvent(new Event("rc6-move"));

    return {
      insideShadowIsUndefined,
      atHostIsEvent,
      atDocumentIsEvent,
      afterMoveIsEvent,
      restored: window.event === before,
      moved: moveTarget.parentNode === moveRoot,
    };
  })) as {
    insideShadowIsUndefined: boolean;
    atHostIsEvent: boolean;
    atDocumentIsEvent: boolean;
    afterMoveIsEvent: boolean;
    restored: boolean;
    moved: boolean;
  };

  expect(report.insideShadowIsUndefined).toBe(true);
  expect(report.atHostIsEvent).toBe(true);
  expect(report.atDocumentIsEvent).toBe(true);
  expect(report.afterMoveIsEvent).toBe(true);
  expect(report.restored).toBe(true);
  expect(report.moved).toBe(true);
});
