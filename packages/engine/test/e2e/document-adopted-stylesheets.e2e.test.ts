// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The document's adopted-sheet mirrors are real <style> children, so rewriting <body> must not
// leave the page without its adopted rules.
test("document adopted sheets survive a body rewrite", async ({ page }) => {
  await setContent(page, `<p id=p>x</p>`);
  const result = await page.evaluate(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("p { color: rgb(0, 128, 0); }");
    document.adoptedStyleSheets = [sheet];
    const color = () => getComputedStyle(document.getElementById("p")!).color;
    const before = color();
    document.body.innerHTML = "<p id=p>y</p>";
    const afterInnerHTML = color();
    document.body.replaceChildren(Object.assign(document.createElement("p"), { id: "p" }));
    const afterReplaceChildren = color();
    document.body.textContent = "";
    document.body.append(Object.assign(document.createElement("p"), { id: "p", textContent: "z" }));
    const afterText = color();
    const makeBody = (text: string) => {
      const next = document.createElement("body");
      const p = document.createElement("p");
      p.id = "p";
      p.textContent = text;
      next.appendChild(p);
      return next;
    };
    document.body.replaceWith(makeBody("w"));
    const afterReplaceWith = color();
    document.documentElement.replaceChild(makeBody("r"), document.body);
    const afterReplaceChild = color();
    document.body.remove();
    document.documentElement.appendChild(makeBody("a"));
    const afterRemoveAndAppend = color();
    document.body.outerHTML = "<p id=p>o</p>";
    const afterOuterHtml = color();
    // Negative control: draining documentElement children must terminate even when mirrors fall
    // back onto the root after <body> is removed.
    let removed = 0;
    while (document.documentElement.firstChild && removed < 20) {
      document.documentElement.removeChild(document.documentElement.firstChild);
      removed++;
    }
    const drained = document.documentElement.firstChild === null;
    // Adopting sheets while body is absent must create exactly one mirror per sheet.
    const second = new CSSStyleSheet();
    second.replaceSync("p { font-weight: 700; }");
    document.adoptedStyleSheets = [sheet, second];
    const mirrorsWithoutBody = document.querySelectorAll("style[data-ks-adopted]").length;
    return {
      before,
      afterInnerHTML,
      afterReplaceChildren,
      afterText,
      afterReplaceWith,
      afterReplaceChild,
      afterRemoveAndAppend,
      afterOuterHtml,
      drained,
      mirrorsWithoutBody,
    };
  });
  expect(result).toEqual({
    before: "rgb(0, 128, 0)",
    afterInnerHTML: "rgb(0, 128, 0)",
    afterReplaceChildren: "rgb(0, 128, 0)",
    afterText: "rgb(0, 128, 0)",
    afterReplaceWith: "rgb(0, 128, 0)",
    afterReplaceChild: "rgb(0, 128, 0)",
    afterRemoveAndAppend: "rgb(0, 128, 0)",
    afterOuterHtml: "rgb(0, 128, 0)",
    drained: true,
    mirrorsWithoutBody: 2,
  });
});

test("an adopted sheet applies nested rules and what follows an open bracket", async ({ page }) => {
  await setContent(page, `<div class=a><p id=p>x</p></div><i id=i>x</i>`);
  const result = await page.evaluate(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(
      ".a { color: red; & #p { color: rgb(0, 128, 0); } }" +
        "#i { width: [1px }" +
        "#i { color: rgb(0, 0, 255); }",
    );
    document.adoptedStyleSheets = [sheet];
    return ["p", "i"].map((id) => getComputedStyle(document.getElementById(id)!).color);
  });
  expect(result).toEqual(["rgb(0, 128, 0)", "rgb(0, 0, 255)"]);
});

// A data: stylesheet is CORS-same-origin, so its sheet is readable and editable like a normal
// same-origin sheet.
test("a data: stylesheet is not treated as cross-origin", async ({ page }) => {
  await setContent(
    page,
    `<link id=l rel=stylesheet href="data:text/css,p%7Bcolor%3Ared%7D"><p id=p>data</p>`,
  );
  const result = await page.evaluate(async () => {
    const link = document.getElementById("l") as HTMLLinkElement;
    const deadline = Date.now() + 5000;
    while (!link.sheet && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    const sheet = link.sheet;
    if (!sheet) return { loaded: false, error: "no sheet" };
    try {
      sheet.insertRule("p { background-color: rgb(0, 0, 255); }", 0);
    } catch (error) {
      return { loaded: true, error: (error as Error).name };
    }
    return {
      loaded: true,
      rules: sheet.cssRules.length,
      color: getComputedStyle(document.getElementById("p")!).color,
    };
  });
  // The inserted rule is readable through cssRules; the cascade for an external sheet is not
  // rewritten here, so only the sheet's own text keeps painting.
  expect(result).toEqual({ loaded: true, rules: 2, color: "rgb(255, 0, 0)" });
});
