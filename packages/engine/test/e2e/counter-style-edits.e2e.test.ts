// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The symbol of every rule on the page. Each rule has a sheet of its own, so that an edit of one
// cannot carry another along, and a name without a symbol has no rule.
type Symbols = Partial<Record<"set" | "add" | "drop" | "shadow" | "adopted", string>>;

const BEFORE: Symbols = { set: "a", drop: "b", shadow: "c", adopted: "d" };
const AFTER: Symbols = { set: "p", add: "q", shadow: "r", adopted: "s" };

function rule(name: keyof Symbols, symbols: Symbols): string {
  const symbol = symbols[name];
  if (!symbol) return "";
  return `@counter-style ${name} { system: cyclic; symbols: "${symbol}"; suffix: ") "; }`;
}

function list(name: keyof Symbols): string {
  return `<ol style="list-style-type: ${name}"><li>item</li></ol>`;
}

async function show(page: Page, symbols: Symbols): Promise<void> {
  const sheets = (["set", "add", "drop"] as const).map(
    (name) => `<style id="${name}">${rule(name, symbols)}</style>`,
  );
  const lists = (["set", "add", "drop", "adopted"] as const).map(list);
  await setContent(page, `${sheets.join("")}${lists.join("")}<div id="host"></div>`);
  await page.evaluate(
    (shadowHtml, adoptedCss) => {
      document.getElementById("host")!.attachShadow({ mode: "open" }).innerHTML = shadowHtml;
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(adoptedCss);
      document.adoptedStyleSheets = [sheet];
    },
    `<style>${rule("shadow", symbols)}</style>${list("shadow")}`,
    rule("adopted", symbols),
  );
}

async function capture(page: Page): Promise<string> {
  return (await page.screenshot({ encoding: "base64" })) as string;
}

test("lists follow @counter-style rules that scripts edit, add and delete", async ({ page }) => {
  await page.setViewport({ width: 400, height: 400 });
  await show(page, BEFORE);
  const before = await capture(page);
  await page.evaluate(
    (added) => {
      const sheetIn = (root: ParentNode, selector: string) =>
        root.querySelector<HTMLStyleElement>(selector)!.sheet!;
      const setSymbols = (sheet: CSSStyleSheet, symbols: string) => {
        (sheet.cssRules[0] as CSSCounterStyleRule).symbols = symbols;
      };
      setSymbols(sheetIn(document, "#set"), '"p"');
      setSymbols(sheetIn(document.getElementById("host")!.shadowRoot!, "style"), '"r"');
      setSymbols(document.adoptedStyleSheets[0]!, '"s"');
      sheetIn(document, "#add").insertRule(added);
      sheetIn(document, "#drop").deleteRule(0);
    },
    rule("add", AFTER),
  );
  const edited = await capture(page);
  await show(page, AFTER);

  expect(edited).toBe(await capture(page));
  expect(edited).not.toBe(before);
}, 120_000);
