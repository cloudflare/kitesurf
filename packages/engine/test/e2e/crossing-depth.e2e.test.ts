// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Endless recursion across Wind and V8 must throw a RangeError the page catches, and the page
// must stay usable. Fixed depths that fit Chrome's event dispatch limit must still work.
import type { Browser, CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface CrossingCase {
  name: string;
  setup?: string;
  body: string;
  result?: string;
}

const CASES: CrossingCase[] = [
  {
    name: "plain-method",
    setup: `const probe = { toString() { d++; document.body.setAttribute("data-ks-cross", probe); return "x"; } };`,
    body: `document.body.setAttribute("data-ks-cross", probe);`,
  },
  {
    name: "dispatch-event",
    setup: `document.addEventListener("ks-cross", function () { try { d++; document.dispatchEvent(new Event("ks-cross")); } catch (e) { caught = "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } });`,
    body: `caught = "none"; document.dispatchEvent(new Event("ks-cross"));`,
    result: `caught`,
  },
  {
    name: "append-child",
    setup: `class KsCrossEl extends HTMLElement { connectedCallback() { try { d++; document.body.appendChild(document.createElement("ks-cross-el")); } catch (e) { caught = "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } } } customElements.define("ks-cross-el", KsCrossEl);`,
    body: `caught = "none"; document.body.appendChild(document.createElement("ks-cross-el"));`,
    result: `caught`,
  },
  {
    name: "getter",
    setup: `Object.defineProperty(document.body, "ksRecurse", { configurable: true, get() { d++; return document.body.ksRecurse; } });`,
    body: `void document.body.ksRecurse;`,
  },
  {
    name: "eval-listener",
    setup: `document.addEventListener("ks-eval", function () { try { d++; eval("document.dispatchEvent(new Event('ks-eval'))"); } catch (e) { caught = "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } });`,
    body: `caught = "none"; document.dispatchEvent(new Event("ks-eval"));`,
    result: `caught`,
  },
];

const SAFE_EVENT_DEPTH = 43;

function endlessExpression(c: CrossingCase, prefix = 0): string {
  const run =
    prefix === 0
      ? `runBody();`
      : `(function(){ function wind(n){ if (n <= 0) { runBody(); return; } wind(n - 1); } wind(${prefix}); })();`;
  return `(function(){
    let d = 0;
    let caught = "none";
    let outcome = "not-run";
    try {
      ${c.setup ?? ""}
      if (d !== 0) return "setup-ran:" + d;
      function runBody() {
        try {
          ${c.body}
          outcome = ${c.result ? c.result : `"returned:d=" + d`};
        } catch (e) {
          outcome = "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message);
        }
      }
      ${run}
      return outcome;
    } catch (e) { return "outer:" + (e && e.name) + ":" + String(e && e.message); }
  })()`;
}

function safeEventExpression(depth: number): string {
  return `(function(){
    let d = 0;
    document.addEventListener("ks-safe", function () {
      d++;
      if (d < ${depth}) document.dispatchEvent(new Event("ks-safe"));
    });
    try { document.dispatchEvent(new Event("ks-safe")); return "ok:" + d; }
    catch (e) { return "caught:" + (e && e.name) + ":" + String(e && e.message); }
  })()`;
}

function timeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout:" + label)), ms);
    p.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

async function evaluate(session: CDPSession, expression: string) {
  try {
    const response = await timeout(
      session.send("Runtime.evaluate", {
        expression,
        returnByValue: true,
      }),
      20_000,
      "evaluate",
    );
    if (response.exceptionDetails) {
      const details = response.exceptionDetails;
      const name = details.exception?.className ?? details.text;
      const description = String(details.exception?.description ?? "").slice(0, 120);
      return "uncaught:" + name + ":" + description;
    }
    return String(response.result.value ?? "");
  } catch (error: unknown) {
    return "error:" + String(error instanceof Error ? error.message : error).slice(0, 160);
  }
}

async function freshPage(browser: Browser) {
  const page = await browser.newPage();
  const session = await page.createCDPSession();
  await setContent(page, "<!doctype html><title>t</title><body></body>");
  return { page, session };
}

async function closePage(page: Awaited<ReturnType<Browser["newPage"]>>, session: CDPSession) {
  await session.detach().catch(() => {});
  await page.close().catch(() => {});
}

async function pageStillWorks(session: CDPSession): Promise<string> {
  const title = await evaluate(
    session,
    `(function(){ document.title = "after"; return document.title; })()`,
  );
  if (title !== "after") return "title:" + title;
  return await evaluate(session, "[1, 2].map((x) => x * 2).join()");
}

test("endless crossing recursion throws a RangeError the page catches", async ({
  browserFactory,
}) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    for (let attempt = 1; attempt <= 2; attempt++) {
      const { page, session } = await freshPage(browser);
      const outcome = await evaluate(session, endlessExpression(c));
      if (!outcome.startsWith("caught:RangeError:")) {
        failures.push(`${c.name}#${attempt}: ${outcome}`);
        await closePage(page, session);
        break;
      }
      const working = await pageStillWorks(session);
      if (working !== "2,4") {
        failures.push(`${c.name}#${attempt} after: ${working}`);
        await closePage(page, session);
        break;
      }
      await closePage(page, session);
    }
  }
  expect(failures).toEqual([]);
}, 600_000);

test("endless crossing recursion inside Wind frames throws a RangeError", async ({
  browserFactory,
}) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    const { page, session } = await freshPage(browser);
    const outcome = await evaluate(session, endlessExpression(c, 100));
    if (!outcome.startsWith("caught:RangeError:")) {
      failures.push(`${c.name}: ${outcome}`);
    } else {
      const working = await pageStillWorks(session);
      if (working !== "2,4") failures.push(`${c.name} after: ${working}`);
    }
    await closePage(page, session);
  }

  expect(failures).toEqual([]);
}, 600_000);

test("normal event dispatch at the Chrome depth still works", async ({ browserFactory }) => {
  const browser = await browserFactory();
  const { page, session } = await freshPage(browser);
  const outcome = await evaluate(session, safeEventExpression(SAFE_EVENT_DEPTH));
  expect(outcome).toBe("ok:" + SAFE_EVENT_DEPTH);
  const working = await pageStillWorks(session);
  expect(working).toBe("2,4");
  await closePage(page, session);
}, 120_000);
