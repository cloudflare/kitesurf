// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1 hosts same-origin iframe documents and exposes frame metadata.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SRCDOC_PAGE = `<!doctype html>
<html><head><title>frames-host</title></head><body>
<iframe id="f" srcdoc="<!doctype html><html><head><title>sub</title></head><body><p id='p'>inside-frame</p></body></html>"></iframe>
</body></html>`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 exposes srcdoc contentDocument and frame tree", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, SRCDOC_PAGE);

    expect(
      await evaluate(
        cdp,
        "document.getElementById('f').contentDocument.getElementById('p').textContent",
      ),
    ).toBe("inside-frame");
    expect(
      await evaluate(
        cdp,
        "document.getElementById('f').contentWindow.document.getElementById('p').textContent",
      ),
    ).toBe("inside-frame");

    const tree = await cdp.send("Page.getFrameTree");
    const children = tree.frameTree.childFrames ?? [];
    const child = children.find(
      (entry) =>
        entry.frame.url === "about:srcdoc" && entry.frame.parentId === tree.frameTree.frame.id,
    );
    expect(child, "srcdoc iframe is a child frame").toBeTruthy();
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 installs same-origin iframe fixture content", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.goto("https://ks.invalid/__fixtures/iframe-host.html", {
      waitUntil: "load",
      timeout: 30_000,
    });
    await expect
      .poll(
        () =>
          evaluate(
            cdp,
            "document.querySelector('iframe[name=child-a]').contentDocument" +
              "?.getElementById('hdr')?.textContent ?? null",
          ),
        { timeout: 10_000 },
      )
      .toBe("Child heading");

    const tree = await cdp.send("Page.getFrameTree");
    const children = tree.frameTree.childFrames ?? [];
    const child = children.find(
      (entry) => entry.frame.url === "https://ks.invalid/__fixtures/iframe-child.html",
    );
    expect(child, "src iframe is a child frame").toBeTruthy();
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
