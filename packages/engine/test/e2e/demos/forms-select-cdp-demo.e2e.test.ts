// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "../harness";

const selectedIndex = (page: Page, id: string) =>
  page.$eval(`#${id}`, (element) => (element as HTMLSelectElement).selectedIndex);

const TOPS = { a: 10, reference: 60 };

/** The picture of one select. Both sit on whole pixels and have the same size. */
async function picture(page: Page, id: keyof typeof TOPS): Promise<string> {
  const clip = { x: 10, y: TOPS[id], width: 120, height: 24 };
  return Buffer.from(await page.screenshot({ type: "png", clip })).toString("base64");
}

/** Whether `#a` looks like a select whose only option is `label`. */
async function shows(page: Page, label: string): Promise<boolean> {
  await page.evaluate((label) => {
    const reference = document.getElementById("reference") as HTMLSelectElement;
    reference.replaceChildren(new Option(label));
  }, label);
  return (await picture(page, "a")) === (await picture(page, "reference"));
}

test("forms-select-cdp-demo", async ({ page }) => {
  await page.goto(
    "data:text/html," +
      encodeURIComponent(`<!doctype html><html><head><style>
        select { position: absolute; left: 10px; top: ${TOPS.a}px; width: 120px; height: 24px }
        #reference { top: ${TOPS.reference}px }
      </style></head><body>
        <select id="a"><option value="a">Apple</option><option value="b" selected>Banana</option><option value="c">Cherry</option></select>
        <select id="reference"></select>
      </body></html>`),
    { waitUntil: "load" },
  );

  expect(await shows(page, "Banana"), "parse-time label = selected option").toBe(true);
  expect(await shows(page, "Apple"), "another label is another picture").toBe(false);
  const lastChild = await page.$eval("#a", (select) => select.lastChild?.nodeName);
  expect(lastChild, "the label adds nothing to the page's DOM").toBe("OPTION");

  await page.select("#a", "c");
  expect(await shows(page, "Cherry"), "page.select() refreshed label").toBe(true);

  await page.evaluate(() => {
    (document.getElementById("a") as HTMLSelectElement).value = "a";
  });
  expect(await shows(page, "Apple"), "select.value setter refreshed label").toBe(true);

  await page.evaluate(() => {
    (document.getElementById("a") as HTMLSelectElement).selectedIndex = 1;
  });
  expect(await shows(page, "Banana"), "select.selectedIndex setter refreshed label").toBe(true);

  await page.evaluate(() => {
    (document.getElementById("a") as HTMLSelectElement).options[2].selected = true;
  });
  expect(await shows(page, "Cherry"), "option.selected=true refreshed label").toBe(true);

  await page.evaluate(() => {
    (document.getElementById("a") as HTMLSelectElement).options[2].selected = false;
  });
  expect(await shows(page, "Apple"), "option.selected=false selects the first option").toBe(true);

  await page.evaluate(() => {
    (document.getElementById("a") as HTMLSelectElement).value = "no-such-value";
  });
  expect(await selectedIndex(page, "a"), "an unknown value selects nothing").toBe(-1);
  expect(await shows(page, ""), "a select without a selection is blank").toBe(true);

  await page.evaluate(() => {
    const select = document.getElementById("a") as HTMLSelectElement;
    select.add(new Option("Date", "d"));
    select.value = "d";
  });
  expect(await shows(page, "Date"), "select.add + select.value refreshed label").toBe(true);

  await page.evaluate(() => {
    const select = document.getElementById("a") as HTMLSelectElement;
    select.remove(select.selectedIndex);
  });
  expect(await shows(page, "Apple"), "select.remove selects the first option").toBe(true);
});
