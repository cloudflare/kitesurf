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
      <p id="interval">idle</p>
      <p id="idle">idle</p>
      <button id="btn">go</button>
      <script>
        document.getElementById("btn").addEventListener("click", () => {
          document.getElementById("listener").textContent = "clicked";
        });
        window.__rafCount = 0;
        const tickRaf = () => {
          window.__rafCount++;
          requestAnimationFrame(tickRaf);
        };
        requestAnimationFrame(tickRaf);
        window.__armTimers = () => {
          setTimeout(() => {
            document.getElementById("timer").textContent = "fired";
          }, 600);
          setTimeout('document.getElementById("str-timer").textContent = "fired";', 600);
          setInterval(() => {
            document.getElementById("interval").textContent = "fired";
          }, 600);
        };
      </script>
    </body></html>`,
  );

  // Schedule timers after navigation settles so CI load latency cannot expire them before disable.
  await page.evaluate(() => {
    const armTimers = Reflect.get(window, "__armTimers");
    if (typeof armTimers !== "function") throw new Error("missing __armTimers");
    armTimers();
  });
  await page.setJavaScriptEnabled(false);
  const rafAtDisable = await page.evaluate(() => Reflect.get(window, "__rafCount") as number);

  // Also queue an idle callback while disabled to verify requestIdleCallback honors the gate.
  await page.evaluate(() => {
    requestIdleCallback(() => {
      const el = document.getElementById("idle");
      if (el) el.textContent = "fired";
    });
  });

  await page.click("#btn");
  await new Promise((resolve) => setTimeout(resolve, 750));

  const texts = await page.evaluate(() => ({
    listener: document.getElementById("listener")?.textContent,
    timer: document.getElementById("timer")?.textContent,
    strTimer: document.getElementById("str-timer")?.textContent,
    interval: document.getElementById("interval")?.textContent,
    idle: document.getElementById("idle")?.textContent,
    rafCount: Reflect.get(window, "__rafCount") as number,
  }));
  expect(texts).toEqual({
    listener: "initial",
    timer: "idle",
    strTimer: "idle",
    interval: "idle",
    idle: "idle",
    rafCount: rafAtDisable,
  });
});

test("live disable stops observer and MessagePort callbacks", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <p id="io">idle</p>
      <p id="mo">idle</p>
      <p id="mp">idle</p>
      <div id="target" style="width:20px;height:20px;margin-top:1200px"></div>
      <script>
        new IntersectionObserver(() => {
          document.getElementById("io").textContent = "fired";
        }).observe(document.getElementById("target"));
        new MutationObserver(() => {
          document.getElementById("mo").textContent = "fired";
        }).observe(document.body, { childList: true });
        const ch = new MessageChannel();
        ch.port1.onmessage = () => {
          document.getElementById("mp").textContent = "fired";
        };
        window.__postPort = () => ch.port2.postMessage("ping");
      </script>
    </body></html>`,
  );

  await page.setJavaScriptEnabled(false);
  await page.evaluate(() => {
    const io = document.getElementById("io");
    if (io) io.textContent = "idle";
    const postPort = Reflect.get(window, "__postPort");
    if (typeof postPort !== "function") throw new Error("missing __postPort");
    postPort();
    document.body.appendChild(document.createElement("span"));
  });
  await page.setViewport({ width: 100, height: 1500 });
  await new Promise((resolve) => setTimeout(resolve, 250));

  const texts = await page.evaluate(() => ({
    io: document.getElementById("io")?.textContent,
    mo: document.getElementById("mo")?.textContent,
    mp: document.getElementById("mp")?.textContent,
  }));
  expect(texts).toEqual({
    io: "idle",
    mo: "idle",
    mp: "idle",
  });
});

test("native select option click still works when scripts are disabled", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <p id="changed">no</p>
      <select id="s"><option>one</option><option>two</option></select>
      <script>
        document.getElementById("s").addEventListener("change", () => {
          document.getElementById("changed").textContent = "yes";
        });
      </script>
    </body></html>`,
  );

  await page.setJavaScriptEnabled(false);
  await page.click("#s");
  await page.click('[data-kitesurf-ua="select-option"]:nth-child(2)');

  const result = await page.evaluate(() => {
    const select = document.getElementById("s");
    return {
      selectedIndex: select instanceof HTMLSelectElement ? select.selectedIndex : -1,
      changed: document.getElementById("changed")?.textContent,
    };
  });
  expect(result).toEqual({
    selectedIndex: 1,
    changed: "no",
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

test("setInterval pauses while scripts are disabled and resumes on re-enable", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <script>
        window.__count = 0;
        window.__cleared = 0;
        window.__timeoutFired = false;
        setInterval(() => { window.__count++; }, 0);
        window.__clearedId = setInterval(() => { window.__cleared++; }, 0);
        window.__armTimeout = () => {
          setTimeout(() => { window.__timeoutFired = true; }, 500);
        };
      </script>
    </body></html>`,
  );

  // Arm the one-shot page setTimeout before disable so it expires during the paused window.
  await page.evaluate(() => {
    const armTimeout = Reflect.get(window, "__armTimeout");
    if (typeof armTimeout !== "function") throw new Error("missing __armTimeout");
    armTimeout();
  });
  await page.setJavaScriptEnabled(false);
  const atDisable = await page.evaluate(() => {
    clearInterval(Reflect.get(window, "__clearedId") as number);
    return {
      count: Reflect.get(window, "__count") as number,
      cleared: Reflect.get(window, "__cleared") as number,
      timeoutFired: Reflect.get(window, "__timeoutFired") as boolean,
    };
  });
  expect(atDisable.timeoutFired).toBe(false);

  await new Promise((resolve) => setTimeout(resolve, 650));
  const afterPause = await page.evaluate(() => ({
    count: Reflect.get(window, "__count") as number,
    cleared: Reflect.get(window, "__cleared") as number,
    timeoutFired: Reflect.get(window, "__timeoutFired") as boolean,
  }));
  expect(afterPause).toEqual({
    count: atDisable.count,
    cleared: atDisable.cleared,
    timeoutFired: false,
  });

  await page.setJavaScriptEnabled(true);
  await new Promise((resolve) => setTimeout(resolve, 200));
  const afterResume = await page.evaluate(() => ({
    count: Reflect.get(window, "__count") as number,
    cleared: Reflect.get(window, "__cleared") as number,
    timeoutFired: Reflect.get(window, "__timeoutFired") as boolean,
  }));
  expect(afterResume.count).toBeGreaterThan(atDisable.count);
  expect(afterResume.cleared).toBe(atDisable.cleared);
  expect(afterResume.timeoutFired).toBe(false);
});

test("Puppeteer waitForSelector visible works while scripts are disabled", async ({ page }) => {
  await page.setJavaScriptEnabled(false);
  await setContent(
    page,
    `<!doctype html><html><body>
      <p id="status">blocked</p>
      <script>document.getElementById("status").textContent = "ran";</script>
    </body></html>`,
  );

  const pending = page.waitForSelector("#late", { visible: true, timeout: 5_000 });
  await new Promise((resolve) => setTimeout(resolve, 60));
  await page.evaluate(() => {
    const el = document.createElement("div");
    el.id = "late";
    el.style.width = "20px";
    el.style.height = "20px";
    el.textContent = "appeared";
    document.body.appendChild(el);
  });

  const handle = await pending;
  expect(handle).not.toBeNull();
  const result = await page.evaluate(() => ({
    late: document.getElementById("late")?.textContent,
    status: document.getElementById("status")?.textContent,
  }));
  expect(result).toEqual({ late: "appeared", status: "blocked" });
});

test("isolated-world chained rAF, timers, and async observers keep working while scripts are disabled", async ({
  page,
  cdpSession: cdp,
}) => {
  await page.setJavaScriptEnabled(false);
  await setContent(
    page,
    `<!doctype html><html><body>
      <button id="b">go</button>
      <p id="status">blocked</p>
      <script>document.getElementById("status").textContent = "ran";</script>
    </body></html>`,
  );

  const { frameTree } = await cdp.send("Page.getFrameTree");
  const world = (await cdp.send("Page.createIsolatedWorld", {
    frameId: frameTree.frame.id,
    worldName: "utility",
  })) as { executionContextId: number };

  const evalRes = (await cdp.send("Runtime.evaluate", {
    contextId: world.executionContextId,
    awaitPromise: true,
    returnByValue: true,
    expression: `(async () => {
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      await new Promise((resolve) => setTimeout(resolve, 10));
      const observed = await new Promise((resolve) => {
        const mo = new MutationObserver(() => {
          mo.disconnect();
          resolve(true);
        });
        mo.observe(document.body, { childList: true });
        setTimeout(() => document.body.appendChild(document.createElement("span")), 0);
      });
      return observed;
    })()`,
  })) as { result: { value?: unknown }; exceptionDetails?: unknown };

  expect(evalRes.exceptionDetails).toBeUndefined();
  expect(evalRes.result.value).toBe(true);
  await page.click("#b");
  expect(await page.evaluate(() => document.getElementById("status")?.textContent)).toBe("blocked");
});

test("evaluateOnNewDocument still runs on navigation when scripts are disabled", async ({
  page,
}) => {
  await page.evaluateOnNewDocument(() => {
    Reflect.set(globalThis, "__preNav", "ran");
  });
  await page.setJavaScriptEnabled(false);
  await page.goto(
    `data:text/html,${encodeURIComponent(
      "<!doctype html><html><body><p>x</p><script>window.__pageRan = true;</script></body></html>",
    )}`,
  );

  const result = await page.evaluate(() => ({
    preNav: Reflect.get(globalThis, "__preNav") ?? "absent",
    pageRan: Reflect.get(globalThis, "__pageRan") ?? false,
  }));
  expect(result).toEqual({ preNav: "ran", pageRan: false });
});

test("evaluateOnNewDocument still runs on initial about:blank when scripts are disabled", async ({
  page,
}) => {
  await page.evaluateOnNewDocument(() => {
    Reflect.set(globalThis, "__preNav", "ran");
  });
  await page.setJavaScriptEnabled(false);

  const result = await page.evaluate(() => Reflect.get(globalThis, "__preNav") ?? "absent");
  expect(result).toBe("ran");
});
