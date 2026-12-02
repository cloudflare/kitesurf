// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// getHTML serializes an element's children and, on request, the shadow roots hosted inside as
// declarative <template shadowrootmode>. A serializable root is included by
// serializableShadowRoots, and any root by the explicit shadowRoots list.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// getHTML returns an element's descendants, so a host's own shadow root appears when its parent
// is serialized, not when the host itself is.
const MARKUP = '<!doctype html><div id="parent"><div id="host"><i>light</i></div></div>';

test("getHTML equals innerHTML when no shadow root is requested", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    host.attachShadow({ mode: "open", serializable: true }).innerHTML = "<span>shadow</span>";
    return {
      noOptions: host.getHTML(),
      inner: host.innerHTML,
      serializableOff: host.getHTML({ serializableShadowRoots: false }),
    };
  });
  expect(result.noOptions).toBe(result.inner);
  expect(result.serializableOff).toBe(result.inner);
}, 120_000);

test("serializableShadowRoots includes a serializable root", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const parent = document.getElementById("parent") as HTMLElement;
    host.attachShadow({ mode: "open", serializable: true }).innerHTML = "<span>shadow</span>";
    return parent.getHTML({ serializableShadowRoots: true });
  });
  expect(result).toBe(
    '<div id="host"><template shadowrootmode="open" shadowrootserializable><span>shadow</span></template><i>light</i></div>',
  );
}, 120_000);

test("the explicit shadowRoots list includes a non-serializable root", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const parent = document.getElementById("parent") as HTMLElement;
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<span>shadow</span>";
    return {
      listed: parent.getHTML({ shadowRoots: [root] }),
      serializableOff: parent.getHTML({ serializableShadowRoots: true }),
    };
  });
  expect(result.listed).toBe(
    '<div id="host"><template shadowrootmode="open"><span>shadow</span></template><i>light</i></div>',
  );
  expect(result.serializableOff).toBe('<div id="host"><i>light</i></div>');
}, 120_000);

test("a closed serializable root is serialized by serializableShadowRoots", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const parent = document.getElementById("parent") as HTMLElement;
    host.attachShadow({ mode: "closed", serializable: true }).innerHTML = "<b>closed</b>";
    return {
      shadowRoot: host.shadowRoot,
      html: parent.getHTML({ serializableShadowRoots: true }),
    };
  });
  expect(result.shadowRoot).toBe(null);
  expect(result.html).toBe(
    '<div id="host"><template shadowrootmode="closed" shadowrootserializable><b>closed</b></template><i>light</i></div>',
  );
}, 120_000);

test("ShadowRoot.getHTML serializes nested serializable roots", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const root = host.attachShadow({ mode: "open", serializable: true });
    root.innerHTML = '<div id="inner"><i>light</i></div>';
    const inner = root.getElementById("inner") as HTMLElement;
    inner.attachShadow({ mode: "open", serializable: true }).innerHTML = "<u>deep</u>";
    return {
      root: root.getHTML({ serializableShadowRoots: true }),
      element: root.getHTML(),
    };
  });
  expect(result.root).toBe(
    '<div id="inner"><template shadowrootmode="open" shadowrootserializable><u>deep</u></template><i>light</i></div>',
  );
  expect(result.element).toBe('<div id="inner"><i>light</i></div>');
}, 120_000);

test("getHTML rejects a shadowRoots value that is not a ShadowRoot sequence", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const outcome = (value: unknown): string => {
      try {
        host.getHTML({ shadowRoots: value as ShadowRoot[] });
        return "did-not-throw";
      } catch (error) {
        return (error as Error).name;
      }
    };
    return {
      notIterable: outcome(42),
      wrongElement: outcome([{}]),
      string: outcome("nope"),
    };
  });
  expect(result).toEqual({
    notIterable: "TypeError",
    wrongElement: "TypeError",
    string: "TypeError",
  });
}, 120_000);
