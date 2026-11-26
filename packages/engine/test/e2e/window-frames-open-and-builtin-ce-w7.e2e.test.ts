// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.open()'s document, customized built-in construction, and the frame tree's
// insertion-step ordering.
// https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-length
// https://html.spec.whatwg.org/multipage/custom-elements.html#customized-built-in-element

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("window.open returns a window with a mutable about:blank document", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const popup = window.open();
    const popupDocument = popup?.document ?? null;
    const body = popupDocument?.body ?? null;
    if (!popup || !popupDocument || !body) {
      return { opened: !!popup, hasDocument: !!popupDocument, hasBody: false };
    }
    const child = popupDocument.createElement("p");
    child.textContent = "popup child";
    body.appendChild(child);
    return {
      opened: true,
      hasDocument: true,
      hasBody: true,
      url: popupDocument.URL,
      text: body.textContent,
      sameDocument: child.ownerDocument === popupDocument,
      defaultView: popupDocument.defaultView === popup,
    };
  })) as {
    opened: boolean;
    hasDocument: boolean;
    hasBody: boolean;
    url?: string;
    text?: string;
    sameDocument?: boolean;
    defaultView?: boolean;
  };

  expect(report).toEqual({
    opened: true,
    hasDocument: true,
    hasBody: true,
    url: "about:blank",
    text: "popup child",
    sameDocument: true,
    defaultView: true,
  });
}, 60_000);

test("a registered customized built-in is constructible but the interface is not", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const errorName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };
    const direct = errorName(() => new HTMLScriptElement());
    const unregistered = errorName(() => {
      class Unregistered extends HTMLScriptElement {}
      return new Unregistered();
    });
    class MyScript extends HTMLScriptElement {}
    customElements.define("my-script", MyScript, { extends: "script" });
    const element = new MyScript();
    return {
      direct,
      unregistered,
      tagName: element.tagName,
      is: element.getAttribute("is"),
      instance: element instanceof MyScript,
    };
  })) as {
    direct: string | null;
    unregistered: string | null;
    tagName: string;
    is: string | null;
    instance: boolean;
  };

  expect(report).toEqual({
    direct: "TypeError",
    unregistered: "TypeError",
    tagName: "SCRIPT",
    is: "my-script",
    instance: true,
  });
}, 60_000);

test("window.frames counts only iframes whose child navigable exists", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const fragment = new DocumentFragment();
    const iframe1 = fragment.appendChild(document.createElement("iframe"));
    const iframe2 = fragment.appendChild(document.createElement("iframe"));
    const seen = {
      atFirstLoad: -1,
      atSecondLoad: -1,
      firstIsIndexZero: false,
      secondWindowAtFirstLoad: false,
    };
    iframe1.onload = () => {
      seen.atFirstLoad = window.frames.length;
      seen.firstIsIndexZero = iframe1.contentWindow === window.frames[0];
      seen.secondWindowAtFirstLoad = iframe2.contentWindow === null;
    };
    iframe2.onload = () => {
      seen.atSecondLoad = window.frames.length;
    };
    document.body.append(fragment);
    iframe1.remove();
    iframe2.remove();
    return seen;
  })) as {
    atFirstLoad: number;
    atSecondLoad: number;
    firstIsIndexZero: boolean;
    secondWindowAtFirstLoad: boolean;
  };

  expect(report).toEqual({
    atFirstLoad: 1,
    atSecondLoad: 2,
    firstIsIndexZero: true,
    secondWindowAtFirstLoad: true,
  });
}, 60_000);
