// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: native document.evaluate/XPathResult and <body onload>.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = `<!doctype html>
<html><head><title>xpath</title></head><body>
<div class="item" data-k="a"><span>one</span></div>
<div class="item" data-k="b"><span>two</span></div>
<div class="other"><span>three</span></div>
</body></html>`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 document.evaluate and XPathResult", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);

    expect(
      await evaluate(
        cdp,
        `(function(){
          var r = document.evaluate("//div[@class='item']", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE);
          var out = [];
          for (var i = 0; i < r.snapshotLength; i++) out.push(r.snapshotItem(i).getAttribute("data-k"));
          return r.resultType + ":" + r.snapshotLength + ":" + out.join(",") + ":" + (r.snapshotItem(9) === null);
        })()`,
      ),
    ).toBe("7:2:a,b:true");

    expect(
      await evaluate(
        cdp,
        `(function(){
          var r = document.evaluate("//div[@class='item'] | //div[@class='other'] | //div[@class='item']", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE);
          var out = [];
          for (var i = 0; i < r.snapshotLength; i++) out.push(r.snapshotItem(i).textContent);
          return out.join(",");
        })()`,
      ),
    ).toBe("one,two,three");

    expect(
      await evaluate(
        cdp,
        `(function(){
          var r = document.evaluate(".//span[contains(text(),'two')]", document.body, null, XPathResult.FIRST_ORDERED_NODE_TYPE);
          var none = document.evaluate("//div[@class='missing']", document, null, XPathResult.FIRST_ORDERED_NODE_TYPE);
          return r.singleNodeValue.textContent + ":" + (none.singleNodeValue === null);
        })()`,
      ),
    ).toBe("two:true");

    expect(
      await evaluate(
        cdp,
        `(function(){
          var r = document.evaluate("//div[@class='item']", document, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE);
          var out = [];
          var n;
          while ((n = r.iterateNext())) out.push(n.getAttribute("data-k"));
          return r.resultType + ":" + out.join(",") + ":" + (r.iterateNext() === null) + ":" + r.invalidIteratorState;
        })()`,
      ),
    ).toBe("5:a,b:true:false");

    expect(
      await evaluate(
        cdp,
        `(function(){
          var r = document.evaluate("//div[span][position() > 1]/following-sibling::div | //div[1]/span", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE);
          var out = [];
          for (var i = 0; i < r.snapshotLength; i++) out.push(r.snapshotItem(i).textContent);
          return out.join(",");
        })()`,
      ),
    ).toBe("one,three");

    expect(
      await evaluate(
        cdp,
        `(function(){
          var count = document.evaluate("count(//div[@class='item'])", document, null, XPathResult.NUMBER_TYPE).numberValue;
          var text = document.evaluate("normalize-space(string(//div[@class='other']))", document, null, XPathResult.STRING_TYPE).stringValue;
          var bool = document.evaluate("boolean(//div[@class='missing'])", document, null, XPathResult.BOOLEAN_TYPE).booleanValue;
          var any = document.evaluate("//div[@class='item']", document, null, XPathResult.ANY_TYPE).resultType;
          return count + ":" + text + ":" + bool + ":" + any;
        })()`,
      ),
    ).toBe("2:three:false:5");

    expect(
      await evaluate(
        cdp,
        `(function(){
          try {
            document.evaluate("//div[", document, null, XPathResult.ANY_TYPE);
            return "no-throw";
          } catch (e) {
            return e.name + ":" + e.code;
          }
        })()`,
      ),
    ).toBe("SyntaxError:12");
    expect(
      await evaluate(
        cdp,
        `(function(){
          try {
            document.evaluate("//div/", document, null, XPathResult.ANY_TYPE);
            return "no-throw";
          } catch (e) {
            return e.name;
          }
        })()`,
      ),
    ).toBe("SyntaxError");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

const BODY_ONLOAD_PAGE = `<!doctype html>
<html><head><title>body-onload</title></head><body onload="window.__bodyLoaded = true">
<div class="item"><span>one</span></div>
<div class="item"><span>two</span></div>
</body></html>`;

test("KITESURF_DROP_V8 Puppeteer XPath selectors and body onload", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  try {
    await setContent(page, BODY_ONLOAD_PAGE);
    expect(await page.evaluate(() => (window as unknown as { __bodyLoaded?: boolean }).__bodyLoaded)).toBe(
      true,
    );

    const items = await page.$$("xpath///div[@class='item']");
    expect(items).toHaveLength(2);
    expect(await Promise.all(items.map((handle) => handle.evaluate((el) => el.textContent)))).toEqual([
      "one",
      "two",
    ]);

    const first = await page.$("xpath///div[@class='item']");
    expect(first).not.toBeNull();
    const spans = await first!.$$("xpath/.//span");
    expect(spans).toHaveLength(1);
    expect(await spans[0]!.evaluate((el) => el.textContent)).toBe("one");
    expect(await page.$("xpath///div[@class='missing']")).toBeNull();
  } finally {
    await page.close();
  }
}, 120_000);
