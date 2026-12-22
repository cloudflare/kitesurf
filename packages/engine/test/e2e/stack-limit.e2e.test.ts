// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Endless recursion in Wind must throw a RangeError that the page catches, and the page must stay
// usable. Each case runs in a fresh page, three times, and with V8 and Wind frames already on
// the stack.
import type { Browser, CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface Case {
  name: string;
  body: string;
  async?: boolean;
}

const CASES: Case[] = [
  {
    name: "proxy-get",
    body: `let p; p = new Proxy({}, { get() { d++; return p.x; } }); p.x;`,
  },
  {
    name: "sort",
    body: `const f = () => { d++; [2, 1].sort(f); }; [2, 1].sort(f);`,
  },
  {
    name: "generator-next",
    body: `function* g() { d++; return g().next(); } g().next();`,
  },
  {
    name: "yield-star",
    body: `function* g() { d++; yield* g(); } g().next();`,
  },
  {
    name: "valueOf",
    body: `const o = { valueOf() { d++; return o + 1; } }; o + 1;`,
  },
  {
    name: "toPrimitive",
    body: `const o = { [Symbol.toPrimitive]() { d++; return o + 1; } }; o + 1;`,
  },
  {
    name: "getter",
    body: `const o = { get x() { d++; return o.x; } }; o.x;`,
  },
  {
    name: "toJSON",
    body: `const o = { toJSON() { d++; return JSON.stringify(o); } }; JSON.stringify(o);`,
  },
  {
    name: "array-from-length",
    body: `let a; a = { length: { valueOf() { d++; return Array.from(a); } } }; Array.from(a);`,
  },
  {
    name: "array-from-callback",
    body: `function f() { d++; return Array.from([1], f)[0]; } Array.from([1], f);`,
  },
  {
    name: "replace",
    body: `const o = { toString() { d++; return "x".replace(/x/, () => o.toString()); } }; o.toString();`,
  },
  {
    name: "reflect-construct",
    body: `class C { constructor() { d++; Reflect.construct(C, [], C); } } new C();`,
  },
  {
    name: "bound-new",
    body: `let b; function F() { d++; new b(); } b = F.bind(null); new b();`,
  },
  {
    name: "super",
    body: `class A { constructor() { d++; new B(); } } class B extends A { constructor() { super(); } } new B();`,
  },
  {
    name: "bound-call",
    body: `let b; function f() { d++; return b(); } b = f.bind(null); b();`,
  },
  {
    name: "iterator-next",
    body: `let it; it = { next() { d++; return it.next(); } }; it.next();`,
  },
  {
    name: "async-before-await",
    body: `async function f() { d++; return f(); } await f();`,
    async: true,
  },
  {
    name: "direct-eval-local",
    body: `function f() { d++; return eval("f()"); } f();`,
  },
  {
    name: "direct-eval-global",
    body: `globalThis.__d = 0; function f() { d++; globalThis.__d = d; return eval("f()"); } f();`,
  },
  {
    name: "plain",
    body: `function f() { d++; return f(); } f();`,
  },
];

const WORKING = `[1, 2].map((x) => x * 2).join()`;

function caughtExpression(c: Case): string {
  if (c.async) {
    return `(async function(){ let d = 0; try { ${c.body} return "returned:d=" + d; } catch (e) { return "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } })()`;
  }
  return `(function(){ let d = 0; try { ${c.body} return "returned:d=" + d; } catch (e) { return "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); } })()`;
}

function listenerExpression(c: Case): string {
  if (c.async) {
    return `(function(){
      let d = 0; let resolveDone; const done = new Promise((r) => { resolveDone = r; });
      document.addEventListener("stack-check", function () {
        (async function () {
          try { ${c.body} resolveDone("returned:d=" + d); }
          catch (e) { resolveDone("caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message)); }
        })();
      });
      document.dispatchEvent(new Event("stack-check"));
      return done;
    })()`;
  }
  return `(function(){
    let d = 0; let outcome = "not-run";
    document.addEventListener("stack-check", function () {
      try { ${c.body} outcome = "returned:d=" + d; }
      catch (e) { outcome = "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); }
    });
    document.dispatchEvent(new Event("stack-check"));
    return outcome;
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

async function evaluate(session: CDPSession, expression: string, awaitPromise: boolean) {
  try {
    const response = await timeout(
      session.send("Runtime.evaluate", {
        expression,
        returnByValue: true,
        awaitPromise,
      }),
      15_000,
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
  await setContent(page, "<!doctype html><title>t</title>");
  return { page, session };
}

async function closePage(page: Awaited<ReturnType<Browser["newPage"]>>, session: CDPSession) {
  await session.detach().catch(() => {});
  await page.close().catch(() => {});
}

test("endless recursion throws a RangeError the page catches", async ({ browserFactory }) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    const { page, session } = await freshPage(browser);
    for (let attempt = 1; attempt <= 3; attempt++) {
      const outcome = await evaluate(session, caughtExpression(c), Boolean(c.async));
      if (!outcome.startsWith("caught:RangeError:")) {
        failures.push(`${c.name}#${attempt}: ${outcome}`);
        break;
      }
      const working = await evaluate(session, WORKING, false);
      if (working !== "2,4") {
        failures.push(`${c.name}#${attempt} after: ${working}`);
        break;
      }
    }
    await closePage(page, session);
  }
  expect(failures).toEqual([]);
}, 600_000);

test("endless recursion inside an event listener throws a RangeError", async ({
  browserFactory,
}) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    const { page, session } = await freshPage(browser);
    const outcome = await evaluate(session, listenerExpression(c), Boolean(c.async));
    if (!outcome.startsWith("caught:RangeError:")) {
      failures.push(`${c.name}: ${outcome}`);
    } else {
      const working = await evaluate(session, WORKING, false);
      if (working !== "2,4") failures.push(`${c.name} after: ${working}`);
    }
    await closePage(page, session);
  }
  expect(failures).toEqual([]);
}, 600_000);

const CONTROL_METHODS: Array<[string, string]> = [
  ["forEach", `let v; [1].forEach(() => { v = f(k - 1); }); return v;`],
  ["map", `return [1].map(() => f(k - 1))[0];`],
  ["filter", `let v; [1].filter(() => { v = f(k - 1); return true; }); return v;`],
];

function nestedCallbacks(method: string, depth: number): string {
  return `(function(){
    let d = 0;
    function f(k) { d++; if (k <= 0) return 1; ${method} }
    try { return "OK:" + f(${depth}) + ":d=" + d; }
    catch (e) { return "caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message); }
  })()`;
}

test("nested callbacks and a deep tree still work", async ({ browserFactory }) => {
  const browser = await browserFactory();
  const { page, session } = await freshPage(browser);
  const failures: string[] = [];
  for (const [name, body] of CONTROL_METHODS) {
    for (const depth of [511, 512]) {
      const outcome = await evaluate(session, nestedCallbacks(body, depth), false);
      if (!outcome.startsWith("OK:")) failures.push(`${name}/${depth}: ${outcome}`);
    }
  }
  const tree = `(function(){
    let count = 0;
    function make(n) { const node = { children: [] }; if (n > 0) node.children.push(make(n - 1)); return node; }
    function walk(node) { count++; node.children.forEach(walk); }
    try { walk(make(300)); return "OK:" + count; }
    catch (e) { return "caught:" + (e && e.name) + ":" + String(e && e.message); }
  })()`;
  const walked = await evaluate(session, tree, false);
  if (walked !== "OK:301") failures.push(`tree: ${walked}`);
  await closePage(page, session);
  expect(failures).toEqual([]);
}, 120_000);
