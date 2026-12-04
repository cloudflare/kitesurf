// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const EXTERNAL_SCRIPT = `data:text/javascript,${encodeURIComponent(
  'document.getElementById("external").textContent = "external-ran";',
)}`;

const MODULE_SCRIPT = `data:text/javascript,${encodeURIComponent(
  'document.getElementById("module").textContent = "module-ran";',
)}`;

const PAGE = `<!doctype html><html><body>
<p id="inline">inline-blocked</p>
<p id="external">external-blocked</p>
<p id="module">module-blocked</p>
<p id="handler">handler-blocked</p>
<button id="btn" onclick="document.getElementById('handler').textContent = 'handler-ran'">go</button>
<script>document.getElementById("inline").textContent = "inline-ran";</script>
<script src="${EXTERNAL_SCRIPT}"></script>
<script type="module" src="${MODULE_SCRIPT}"></script>
</body></html>`;

test("Emulation.setScriptExecutionDisabled blocks page scripts while keeping Runtime.evaluate working", async ({
  page,
}) => {
  await page.setJavaScriptEnabled(false);
  await setContent(page, PAGE);

  const texts = await page.evaluate(() => ({
    inline: document.getElementById("inline")?.textContent,
    external: document.getElementById("external")?.textContent,
    module: document.getElementById("module")?.textContent,
    handler: document.getElementById("handler")?.textContent,
  }));
  expect(texts).toEqual({
    inline: "inline-blocked",
    external: "external-blocked",
    module: "module-blocked",
    handler: "handler-blocked",
  });

  await page.click("#btn");
  expect(await page.evaluate(() => document.getElementById("handler")?.textContent)).toBe(
    "handler-blocked",
  );

  // Dynamically inserted <script> elements stay blocked too.
  await page.evaluate(() => {
    const s = document.createElement("script");
    s.textContent = 'document.getElementById("inline").textContent = "dynamic-ran";';
    document.body.appendChild(s);
  });
  expect(await page.evaluate(() => document.getElementById("inline")?.textContent)).toBe(
    "inline-blocked",
  );
});

test("re-enabling scripts via setJavaScriptEnabled(true) restores normal execution", async ({
  page,
}) => {
  await page.setJavaScriptEnabled(false);
  await setContent(page, PAGE);
  expect(await page.evaluate(() => document.getElementById("inline")?.textContent)).toBe(
    "inline-blocked",
  );

  await page.setJavaScriptEnabled(true);
  await setContent(page, PAGE);

  const texts = await page.evaluate(() => ({
    inline: document.getElementById("inline")?.textContent,
    external: document.getElementById("external")?.textContent,
    module: document.getElementById("module")?.textContent,
  }));
  expect(texts).toEqual({
    inline: "inline-ran",
    external: "external-ran",
    module: "module-ran",
  });

  await page.click("#btn");
  expect(await page.evaluate(() => document.getElementById("handler")?.textContent)).toBe(
    "handler-ran",
  );
});

test("toggling setScriptExecutionDisabled live blocks newly inserted scripts and handlers", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <p id="out">initial</p>
      <button id="btn" onclick="document.getElementById('out').textContent = 'clicked'">go</button>
    </body></html>`,
  );

  await page.setJavaScriptEnabled(false);
  await page.click("#btn");
  expect(await page.evaluate(() => document.getElementById("out")?.textContent)).toBe("initial");

  await page.evaluate(() => {
    const s = document.createElement("script");
    s.textContent = 'document.getElementById("out").textContent = "dynamic";';
    document.body.appendChild(s);
  });
  expect(await page.evaluate(() => document.getElementById("out")?.textContent)).toBe("initial");

  await page.setJavaScriptEnabled(true);
  await page.click("#btn");
  expect(await page.evaluate(() => document.getElementById("out")?.textContent)).toBe("clicked");
});

test("live disable stops already-registered listeners and queued timers", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <p id="listener">initial</p>
      <p id="timer">idle</p>
      <p id="str-timer">idle</p>
      <button id="btn">go</button>
      <script>
        document.getElementById("btn").addEventListener("click", () => {
          document.getElementById("listener").textContent = "clicked";
        });
        setTimeout(() => {
          document.getElementById("timer").textContent = "fired";
        }, 50);
        setTimeout('document.getElementById("str-timer").textContent = "fired";', 50);
      </script>
    </body></html>`,
  );

  await page.setJavaScriptEnabled(false);
  await page.click("#btn");
  await new Promise((resolve) => setTimeout(resolve, 200));

  const texts = await page.evaluate(() => ({
    listener: document.getElementById("listener")?.textContent,
    timer: document.getElementById("timer")?.textContent,
    strTimer: document.getElementById("str-timer")?.textContent,
  }));
  expect(texts).toEqual({
    listener: "initial",
    timer: "idle",
    strTimer: "idle",
  });
});

test("CSP-refused inline handler logs once across repeated clicks", async ({ page }) => {
  const errors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") {
      errors.push(msg.text());
    }
  });
  await setContent(
    page,
    `<!doctype html><html><head>
      <meta http-equiv="Content-Security-Policy" content="script-src 'none'">
    </head><body>
      <button id="btn" onclick="void 0">go</button>
    </body></html>`,
  );

  await page.click("#btn");
  await page.click("#btn");
  await page.click("#btn");

  expect(errors).toHaveLength(1);
});
