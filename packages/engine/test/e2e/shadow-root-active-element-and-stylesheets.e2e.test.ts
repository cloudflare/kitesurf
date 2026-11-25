// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DocumentOrShadowRoot.activeElement retargets at the context object's
// boundary, focus does not survive its element leaving the document, and a
// shadow root enumerates only its own connected sheets.
// https://html.spec.whatwg.org/multipage/interaction.html#dom-document-activeelement
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("ShadowRoot.activeElement retargets focus and drops it when the host leaves", async ({
  page,
}) => {
  await setContent(page, `<p id="outside">outside</p>`);
  const modes = await page.evaluate(() => {
    const run = (mode: ShadowRootMode) => {
      const host = document.createElement("div");
      document.body.appendChild(host);
      const root = host.attachShadow({ mode });
      const input = document.createElement("input");
      root.appendChild(input);

      const beforeFocus = root.activeElement;
      input.focus();
      const focused = root.activeElement === input;
      const documentSeesHost = document.activeElement === host;

      host.remove();
      const shadowAfterRemove = root.activeElement;
      const documentAfterRemove = document.activeElement === document.body;

      document.body.appendChild(host);
      const shadowAfterReappend = root.activeElement;

      host.remove();
      return {
        beforeFocus,
        focused,
        documentSeesHost,
        shadowAfterRemove,
        documentAfterRemove,
        shadowAfterReappend,
      };
    };
    return { open: run("open"), closed: run("closed") };
  });

  const expected = {
    beforeFocus: null,
    focused: true,
    documentSeesHost: true,
    shadowAfterRemove: null,
    documentAfterRemove: true,
    shadowAfterReappend: null,
  };
  expect(modes).toEqual({ open: expected, closed: expected });
});

test("nested shadow roots retarget focus one boundary at a time", async ({ page }) => {
  await setContent(page, `<p id="outside">outside</p>`);
  const result = await page.evaluate(() => {
    const outerHost = document.createElement("div");
    document.body.appendChild(outerHost);
    const outerShadow = outerHost.attachShadow({ mode: "open" });
    const innerHost = document.createElement("div");
    outerShadow.appendChild(innerHost);
    const innerShadow = innerHost.attachShadow({ mode: "open" });
    const innerInput = document.createElement("input");
    innerShadow.appendChild(innerInput);

    const siblingHost = document.createElement("div");
    document.body.appendChild(siblingHost);
    const siblingShadow = siblingHost.attachShadow({ mode: "open" });

    innerInput.focus();
    const nested = {
      inner: innerShadow.activeElement === innerInput,
      outer: outerShadow.activeElement === innerHost,
      document: document.activeElement === outerHost,
      sibling: siblingShadow.activeElement === null,
    };

    const outerButton = document.createElement("button");
    outerShadow.appendChild(outerButton);
    outerButton.focus();
    const movedOut = {
      inner: innerShadow.activeElement === null,
      outer: outerShadow.activeElement === outerButton,
      document: document.activeElement === outerHost,
    };
    return { nested, movedOut };
  });

  expect(result).toEqual({
    nested: { inner: true, outer: true, document: true, sibling: true },
    movedOut: { inner: true, outer: true, document: true },
  });
});

test("clearing a host's light DOM keeps focus inside its shadow root", async ({ page }) => {
  await setContent(page, `<p id="outside">outside</p>`);
  const result = await page.evaluate(() => {
    const host = document.createElement("div");
    host.textContent = "Content";
    document.body.appendChild(host);
    const root = host.attachShadow({ mode: "open" });
    const button = document.createElement("button");
    root.appendChild(button);

    button.focus();
    const before = {
      document: document.activeElement === host,
      shadow: root.activeElement === button,
    };

    host.textContent = "New Content";
    return {
      before,
      after: {
        document: document.activeElement === host,
        shadow: root.activeElement === button,
      },
    };
  });

  const focused = { document: true, shadow: true };
  expect(result).toEqual({ before: focused, after: focused });
});

test("ShadowRoot.styleSheets lists only the root's own connected sheets", async ({ page }) => {
  await setContent(page, `<p id="outside">outside</p>`);
  const modes = await page.evaluate(() => {
    const run = (mode: ShadowRootMode) => {
      const host = document.createElement("div");
      const root = host.attachShadow({ mode });
      root.innerHTML = "<span></span><style>a.rule {}</style><style>b.rule {}</style>";
      const styles = root.querySelectorAll("style");

      const disconnected = {
        length: root.styleSheets.length,
        first: styles[0]?.sheet === null,
        second: styles[1]?.sheet === null,
      };

      document.body.appendChild(host);
      const list = root.styleSheets;
      const connected = {
        length: list.length,
        first: list[0] === styles[0]?.sheet,
        second: list[1] === styles[1]?.sheet,
        item: list.item(0) === styles[0]?.sheet,
        sameObject: root.styleSheets === list,
        iterated: Array.from(list).length,
      };

      const nestedHost = document.createElement("div");
      root.appendChild(nestedHost);
      const nestedRoot = nestedHost.attachShadow({ mode: "open" });
      nestedRoot.innerHTML = "<style>c.rule {}</style>";
      const nestedExcluded = root.styleSheets.length === 2;

      const sheet = new CSSStyleSheet();
      sheet.replaceSync("span { color: rgb(1, 2, 3); }");
      root.adoptedStyleSheets = [sheet];
      const adoptedExcluded = root.styleSheets.length === 2;

      host.remove();
      const removed = {
        length: root.styleSheets.length,
        first: styles[0]?.sheet === null,
      };

      root.adoptedStyleSheets = [];
      return { disconnected, connected, nestedExcluded, adoptedExcluded, removed };
    };
    return { open: run("open"), closed: run("closed") };
  });

  const expected = {
    disconnected: { length: 0, first: true, second: true },
    connected: {
      length: 2,
      first: true,
      second: true,
      item: true,
      sameObject: true,
      iterated: 2,
    },
    nestedExcluded: true,
    adoptedExcluded: true,
    removed: { length: 0, first: true },
  };
  expect(modes).toEqual({ open: expected, closed: expected });
});

test("light-DOM focus leaves shadow roots unfocused", async ({ page }) => {
  await setContent(page, `<input id="light"><p id="outside">outside</p>`);
  const result = await page.evaluate(() => {
    const lightInput = document.querySelector("input");
    if (!lightInput) throw new Error("missing light input");
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = host.attachShadow({ mode: "open" });
    root.appendChild(document.createElement("span"));

    lightInput.focus();
    return {
      document: document.activeElement === lightInput,
      shadow: root.activeElement === null,
    };
  });

  expect(result).toEqual({ document: true, shadow: true });
});

test("a style element has a sheet only while it is connected", async ({ page }) => {
  await setContent(page, `<p id="outside">outside</p>`);
  const result = await page.evaluate(() => {
    const connectedStyle = document.createElement("style");
    connectedStyle.textContent = "p { color: rgb(1, 2, 3); }";
    document.head.appendChild(connectedStyle);
    const connectedSheet = connectedStyle.sheet !== null;

    connectedStyle.remove();
    const detachedSheet = connectedStyle.sheet === null;

    return { connectedSheet, detachedSheet };
  });

  expect(result).toEqual({ connectedSheet: true, detachedSheet: true });
});
