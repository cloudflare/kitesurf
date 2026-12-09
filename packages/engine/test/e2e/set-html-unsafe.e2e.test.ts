// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// setHTMLUnsafe parses markup like innerHTML and then converts the declarative shadow roots it
// created. innerHTML alone leaves those templates in the light tree.
// https://html.spec.whatwg.org/#dom-element-sethtmlunsafe
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("setHTMLUnsafe converts open, closed and nested declarative roots", async ({ page }) => {
  await setContent(page, `<!doctype html><body></body>`, { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(() => {
    // The shim accepts null to prove setHTMLUnsafe has no [LegacyNullToEmptyString]; lib.dom
    // types only the string overload.
    const setUnsafe = (element: Element, value: string | null) =>
      (element as Element & { setHTMLUnsafe(html: string | null): void }).setHTMLUnsafe(value);
    const host = (html: string) => {
      const div = document.createElement("div");
      document.body.appendChild(div);
      setUnsafe(div, html);
      return div;
    };
    const declaredHost = (innerHtml: string) => host(`<div>${innerHtml}</div>`).firstElementChild!;

    const plain = host("<b>hi</b>");
    const topLevel = host("<template shadowrootmode=open><i>top</i></template>");
    const open = declaredHost("<template shadowrootmode=open><i>x</i></template>");
    const closed = declaredHost("<template shadowrootmode=closed><i>secret</i></template>");
    let closedReattach = "ok";
    try {
      // A root exists even though shadowRoot hides a closed one, so a second attach is refused.
      closed.attachShadow({ mode: "open" });
    } catch (e) {
      closedReattach = (e as DOMException).name;
    }
    const nested = declaredHost(
      "<template shadowrootmode=open><div id=inner><template shadowrootmode=open><i>deep</i></template></div></template>",
    );
    const inner = nested.shadowRoot!.getElementById("inner")!;
    const nulled = host("");
    setUnsafe(nulled, null);
    const viaInnerHTML = document.createElement("div");
    viaInnerHTML.innerHTML = "<template shadowrootmode=open><i>x</i></template>";
    document.body.appendChild(viaInnerHTML);
    (globalThis as any).__setHTMLUnsafeElementRan = false;
    const scripted = host("<b>ok</b><script>globalThis.__setHTMLUnsafeElementRan = true</script>");

    return {
      plain: plain.innerHTML,
      topLevelRoot: topLevel.shadowRoot,
      topLevelTemplate: topLevel.querySelector("template") !== null,
      openRoot: open.shadowRoot !== null,
      openHTML: open.shadowRoot!.innerHTML,
      openTemplate: open.querySelector("template"),
      closedHidden: closed.shadowRoot,
      closedReattach,
      closedTemplate: closed.querySelector("template"),
      nestedOuter: nested.shadowRoot !== null,
      nestedInner: inner.shadowRoot?.innerHTML ?? null,
      nestedInnerLight: inner.innerHTML,
      nullText: nulled.textContent,
      innerHTMLRoot: viaInnerHTML.shadowRoot,
      innerHTMLTemplate: viaInnerHTML.querySelector("template") !== null,
      scriptKept: scripted.querySelector("b") !== null,
      scriptRan: (globalThis as any).__setHTMLUnsafeElementRan,
    };
  });
  expect(got).toEqual({
    plain: "<b>hi</b>",
    topLevelRoot: null,
    topLevelTemplate: true,
    openRoot: true,
    openHTML: "<i>x</i>",
    openTemplate: null,
    closedHidden: null,
    closedReattach: "NotSupportedError",
    closedTemplate: null,
    nestedOuter: true,
    nestedInner: "<i>deep</i>",
    nestedInnerLight: "",
    nullText: "null",
    innerHTMLRoot: null,
    innerHTMLTemplate: true,
    scriptKept: true,
    scriptRan: false,
  });
});

test("ShadowRoot.setHTMLUnsafe replaces the tree, keeps adopted sheets and leaves scripts inert", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><div id="host"></div>`, { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<u>old</u>";
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("b { color: rgb(1, 2, 3); }");
    root.adoptedStyleSheets = [sheet];
    (globalThis as any).__setHTMLUnsafeRan = false;
    root.setHTMLUnsafe(
      "<div id=inner><template shadowrootmode=open><i>nested</i></template></div>" +
        "<b>kept</b><script>globalThis.__setHTMLUnsafeRan = true</script>",
    );
    const inner = root.getElementById("inner")!;
    return {
      replacedOld: root.querySelector("u"),
      nestedInner: inner.shadowRoot?.innerHTML ?? null,
      sheets: root.adoptedStyleSheets.length,
      boldColor: getComputedStyle(root.querySelector("b")!).color,
      ran: (globalThis as any).__setHTMLUnsafeRan,
    };
  });
  expect(got).toEqual({
    replacedOld: null,
    nestedInner: "<i>nested</i>",
    sheets: 1,
    boldColor: "rgb(1, 2, 3)",
    ran: false,
  });
});
