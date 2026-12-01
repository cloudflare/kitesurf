// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fullscreen tracks the document's fullscreen element and fires fullscreenchange on the document
// and the element. The engine has no top layer to resize, so no layout changes follow.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP = '<!doctype html><div id="box"></div><div id="other"></div>';

test("requestFullscreen and exitFullscreen track the document element", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(async () => {
    const box = document.getElementById("box") as HTMLElement;
    const events: string[] = [];
    document.addEventListener("fullscreenchange", () => events.push("document"));
    box.addEventListener("fullscreenchange", () => events.push("box"));
    const before = document.fullscreenElement;
    const enabled = document.fullscreenEnabled;
    const legacy = document.fullscreen;
    await box.requestFullscreen();
    const after = document.fullscreenElement === box;
    const legacyAfter = document.fullscreen;
    await document.exitFullscreen();
    return {
      before,
      enabled,
      legacy,
      after,
      legacyAfter,
      afterExit: document.fullscreenElement,
      events,
    };
  });
  expect(result.before).toBe(null);
  expect(result.enabled).toBe(true);
  expect(result.legacy).toBe(false);
  expect(result.after).toBe(true);
  expect(result.legacyAfter).toBe(true);
  expect(result.afterExit).toBe(null);
  expect(result.events).toEqual(["box", "document", "box", "document"]);
}, 120_000);

test("onfullscreenchange fires on the document and the element", async ({ page }) => {
  await setContent(page, MARKUP);
  const calls = await page.evaluate(async () => {
    const box = document.getElementById("box") as HTMLElement;
    const seen: string[] = [];
    document.onfullscreenchange = () => seen.push("document");
    box.onfullscreenchange = () => seen.push("box");
    await box.requestFullscreen();
    return seen;
  });
  expect(calls).toEqual(["box", "document"]);
}, 120_000);

test("a disconnected element rejects and fires fullscreenerror at the document", async ({
  page,
}) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(async () => {
    const detached = document.createElement("div");
    let name = "";
    let documentError = false;
    let elementError = false;
    document.addEventListener("fullscreenerror", () => {
      documentError = true;
    });
    detached.addEventListener("fullscreenerror", () => {
      elementError = true;
    });
    try {
      await detached.requestFullscreen();
    } catch (error) {
      name = (error as Error).name;
    }
    return { name, documentError, elementError };
  });
  expect(result).toEqual({ name: "TypeError", documentError: true, elementError: false });
}, 120_000);

test("ShadowRoot.fullscreenElement reports a descendant, not a sibling tree", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(async () => {
    const host = document.getElementById("box") as HTMLElement;
    const root = host.attachShadow({ mode: "open" });
    const inner = document.createElement("span");
    root.appendChild(inner);
    const rootEvents: string[] = [];
    root.addEventListener("fullscreenchange", () => rootEvents.push("root"));
    await inner.requestFullscreen();
    const otherHost = document.getElementById("other") as HTMLElement;
    const otherRoot = otherHost.attachShadow({ mode: "open" });
    return {
      inner: root.fullscreenElement === inner,
      other: otherRoot.fullscreenElement,
      documentElement: document.fullscreenElement === inner,
      rootEvents,
    };
  });
  expect(result.inner).toBe(true);
  expect(result.other).toBe(null);
  expect(result.documentElement).toBe(true);
  expect(result.rootEvents).toEqual(["root"]);
}, 120_000);

// Negative control: the lenient setters ignore writes instead of throwing.
test("fullscreen IDL attributes ignore writes", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const box = document.getElementById("box") as HTMLElement;
    let threw = false;
    try {
      Reflect.set(document, "fullscreenEnabled", false);
      Reflect.set(document, "fullscreenElement", box);
      Reflect.set(document, "fullscreen", false);
    } catch {
      threw = true;
    }
    return {
      threw,
      enabled: document.fullscreenEnabled,
      element: document.fullscreenElement,
      legacy: document.fullscreen,
    };
  });
  expect(result).toEqual({ threw: false, enabled: true, element: null, legacy: false });
}, 120_000);
