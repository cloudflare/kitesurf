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
    name: "proxy-set",
    body: `let p; p = new Proxy({}, { set() { d++; p.x = 1; return true; } }); p.x = 1;`,
  },
  {
    name: "proxy-apply",
    body: `let p; p = new Proxy(function () {}, { apply() { d++; return p(); } }); p();`,
  },
  {
    name: "proxy-construct",
    body: `let p; p = new Proxy(function () {}, { construct() { d++; return new p(); } }); new p();`,
  },
  {
    name: "proxy-has",
    body: `let p; p = new Proxy({}, { has() { d++; return "x" in p; } }); "x" in p;`,
  },
  {
    name: "proxy-own-keys",
    body: `let p; p = new Proxy({}, { ownKeys() { d++; return Object.keys(p); } }); Object.keys(p);`,
  },
  {
    name: "proxy-descriptor",
    body: `let p; p = new Proxy({}, { getOwnPropertyDescriptor() { d++; return Object.getOwnPropertyDescriptor(p, "x"); } }); Object.getOwnPropertyDescriptor(p, "x");`,
  },
  {
    name: "proxy-define",
    body: `let p; p = new Proxy({}, { defineProperty() { d++; Object.defineProperty(p, "x", { value: 1 }); return true; } }); Object.defineProperty(p, "x", { value: 1 });`,
  },
  {
    name: "proxy-delete",
    body: `let p; p = new Proxy({}, { deleteProperty() { d++; return delete p.x; } }); delete p.x;`,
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
    name: "unary-plus-valueOf",
    body: `function f() { d++; return +{ valueOf() { return f(); } }; } f();`,
  },
  {
    name: "number-builtin-valueOf",
    body: `const o = { valueOf() { d++; return Number(o); } }; Number(o);`,
  },
  {
    name: "unary-plus-toPrimitive",
    body: `const o = { [Symbol.toPrimitive]() { d++; return +o; } }; +o;`,
  },
  {
    name: "toString",
    body: `const o = { toString() { d++; return String(o); } }; String(o);`,
  },
  {
    name: "template-toString",
    body: `const o = { toString() { d++; return \`\${this}\`; } }; \`\${o}\`;`,
  },
  {
    name: "array-join-toString",
    body: `const o = { toString() { d++; return [this].join(); } }; [o].join();`,
  },
  {
    name: "ge-valueOf",
    body: `const o = { valueOf() { d++; return this >= 1; } }; o >= 1;`,
  },
  {
    name: "loose-eq-valueOf",
    body: `const o = { valueOf() { d++; return this == 1; } }; o == 1;`,
  },
  {
    name: "regexp-test-toString",
    body: `const o = { toString() { d++; return /a/.test(this); } }; /a/.test(o);`,
  },
  {
    name: "pow-valueOf",
    body: `const o = { valueOf() { d++; return this ** 2; } }; o ** 2;`,
  },
  {
    name: "define-property-key-toString",
    body: `const o = { toString() { d++; Object.defineProperty({}, this, {}); return "a"; } }; Object.defineProperty({}, o, {});`,
  },
  {
    name: "template-toPrimitive",
    body: `const o = { [Symbol.toPrimitive]() { d++; return \`\${this}\`; } }; \`\${o}\`;`,
  },
  {
    name: "pow-toPrimitive",
    body: `const o = { [Symbol.toPrimitive]() { d++; return this ** 2; } }; o ** 2;`,
  },
  {
    name: "bigint-valueOf",
    body: `const o = { valueOf() { d++; return BigInt(this); } }; BigInt(o);`,
  },
  {
    name: "computed-key-toString",
    body: `const o = { toString() { d++; return o[this]; } }; o[o];`,
  },
  {
    name: "mixed-conversion",
    body: `const o = { toString() { d++; return Number(this); }, valueOf() { d++; return \`\${this}\`; } }; \`\${o}\`;`,
  },
  {
    name: "regexp-exec-custom",
    body: `const r = { exec() { d++; return /a/.test.call(r, "a"); } }; /a/.test.call(r, "a");`,
  },
  {
    name: "setter",
    body: `const o = { set x(v) { d++; o.x = v; } }; o.x = 1;`,
  },
  {
    name: "promise-executor",
    async: true,
    body: `function f() { d++; return new Promise((resolve) => { resolve(f()); }); } await f();`,
  },
  {
    name: "reflect-apply",
    body: `function f() { d++; return Reflect.apply(f, null, []); } Reflect.apply(f, null, []);`,
  },
  {
    name: "new",
    body: `function F() { d++; return new F(); } new F();`,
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
    name: "map-callback",
    body: `function f() { d++; return [1].map(f)[0]; } [1].map(f);`,
  },
  {
    name: "filter-callback",
    body: `function f() { d++; return [1].filter(f)[0]; } [1].filter(f);`,
  },
  {
    name: "find-callback",
    body: `function f() { d++; return [1].find(f); } [1].find(f);`,
  },
  {
    name: "forEach-callback",
    body: `function f() { d++; [1].forEach(f); } [1].forEach(f);`,
  },
  {
    name: "flat-map-callback",
    body: `function f() { d++; [1].flatMap(f); } [1].flatMap(f);`,
  },
  {
    name: "reduce-callback",
    body: `function f() { d++; return [1, 2].reduce(f); } [1, 2].reduce(f);`,
  },
  {
    name: "typed-array-from-callback",
    body: `function f() { d++; return Uint8Array.from([1], f)[0]; } Uint8Array.from([1], f);`,
  },
  {
    name: "map-forEach-callback",
    body: `function f() { d++; new Map([[1, 1]]).forEach(f); } new Map([[1, 1]]).forEach(f);`,
  },
  {
    name: "set-forEach-callback",
    body: `function f() { d++; new Set([1]).forEach(f); } new Set([1]).forEach(f);`,
  },
  {
    name: "json-reviver",
    body: `const r = (k, v) => { d++; return JSON.parse('{"a":1}', r); }; JSON.parse('{"a":1}', r);`,
  },
  {
    name: "json-replacer",
    body: `const r = (k, v) => { d++; return JSON.stringify({ a: 1 }, r); }; JSON.stringify({ a: 1 }, r);`,
  },
  {
    name: "replace",
    body: `const o = { toString() { d++; return "x".replace(/x/, () => o.toString()); } }; o.toString();`,
  },
  {
    name: "tagged-template",
    body: "function t() { d++; return t`x`; } t`x`;",
  },
  {
    name: "reflect-construct",
    body: `class C { constructor() { d++; Reflect.construct(C, [], C); } } new C();`,
  },
  {
    name: "reflect-apply",
    body: `function f() { d++; return Reflect.apply(f, null, []); } Reflect.apply(f, null, []);`,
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

function scriptExpression(c: Case): string {
  const outcome =
    `try { ${c.body} globalThis.__ksResolve("returned:d=" + d); }` +
    ` catch (e) { globalThis.__ksResolve("caught:" + (e && e.name) + ":d=" + d + ":" + String(e && e.message)); }`;
  const text = c.async
    ? `var d = 0; (async function(){ ${outcome} })()`
    : `var d = 0; (function(){ ${outcome} })()`;
  return `(function(){
    let resolveDone; const done = new Promise((r) => { resolveDone = r; });
    globalThis.__ksResolve = resolveDone;
    const script = document.createElement("script");
    script.textContent = ${JSON.stringify(text)};
    document.body.appendChild(script);
    return done;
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

function errorText(error: unknown): string {
  return "error:" + String(error instanceof Error ? error.message : error).slice(0, 160);
}

// A crashed page must not hide the cases after it: close it, record the failure and let the
// next case open a new page.
async function runCase(
  browser: Browser,
  failures: string[],
  label: string,
  run: (session: CDPSession) => Promise<void>,
): Promise<void> {
  let page: Awaited<ReturnType<Browser["newPage"]>> | undefined;
  let session: CDPSession | undefined;
  try {
    ({ page, session } = await freshPage(browser));
    await run(session);
  } catch (error: unknown) {
    failures.push(`${label}: ${errorText(error)}`);
  } finally {
    if (page !== undefined && session !== undefined) {
      await timeout(closePage(page, session), 15_000, "closePage").catch(() => {});
    }
  }
}

test("endless recursion throws a RangeError the page catches", async ({ browserFactory }) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    await runCase(browser, failures, c.name, async (session) => {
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
    });
  }
  expect(failures).toEqual([]);
}, 600_000);

test("endless recursion inside an event listener throws a RangeError", async ({
  browserFactory,
}) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    await runCase(browser, failures, c.name, async (session) => {
      const outcome = await evaluate(session, listenerExpression(c), Boolean(c.async));
      if (!outcome.startsWith("caught:RangeError:")) {
        failures.push(`${c.name}: ${outcome}`);
      } else {
        const working = await evaluate(session, WORKING, false);
        if (working !== "2,4") failures.push(`${c.name} after: ${working}`);
      }
    });
  }
  expect(failures).toEqual([]);
}, 600_000);

test("endless recursion in an inserted script throws a RangeError", async ({ browserFactory }) => {
  const browser = await browserFactory();
  const failures: string[] = [];
  for (const c of CASES) {
    await runCase(browser, failures, c.name, async (session) => {
      const outcome = await evaluate(session, scriptExpression(c), true);
      if (!outcome.startsWith("caught:RangeError:")) {
        failures.push(`${c.name}: ${outcome}`);
      } else {
        const working = await evaluate(session, WORKING, false);
        if (working !== "2,4") failures.push(`${c.name} after: ${working}`);
      }
    });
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
  const failures: string[] = [];
  await runCase(browser, failures, "nested", async (session) => {
    for (const [name, body] of CONTROL_METHODS) {
      for (const depth of [511, 512]) {
        const outcome = await evaluate(session, nestedCallbacks(body, depth), false);
        if (!outcome.startsWith("OK:")) failures.push(`${name}/${depth}: ${outcome}`);
      }
    }
    const from100 = await evaluate(
      session,
      nestedCallbacks(`return Array.from([1], () => f(k - 1))[0];`, 100),
      false,
    );
    if (!from100.startsWith("OK:")) failures.push(`from/100: ${from100}`);
    const arrayLike100 = await evaluate(
      session,
      `(function(){ let d = 0; let a; a = { length: { valueOf() { d++; return d >= 100 ? 0 : Array.from(a); } } };
        try { Array.from(a); return "OK:" + d; }
        catch (e) { return "caught:" + (e && e.name) + ":d=" + d; } })()`,
      false,
    );
    if (!arrayLike100.startsWith("OK:")) failures.push(`array-like/100: ${arrayLike100}`);
    for (const [name, body] of [
      [
        "iterable",
        `function* g() { yield 1; } function f(x) { d++; if (d < 200) Array.from(g(), f); return x; } Array.from(g(), f);`,
      ],
      [
        "packed",
        `function f(x) { d++; if (d < 200) Array.from([1], f); return x; } Array.from([1], f);`,
      ],
    ]) {
      const outcome = await evaluate(
        session,
        `(function(){ let d = 0; try { ${body} return "OK:" + d; } catch (e) { return "caught:" + (e && e.name) + ":d=" + d; } })()`,
        false,
      );
      if (!outcome.startsWith("OK:")) failures.push(`from-${name}/200: ${outcome}`);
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
  });
  expect(failures).toEqual([]);
}, 120_000);
