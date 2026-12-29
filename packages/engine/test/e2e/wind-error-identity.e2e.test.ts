// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A Wind error that copies a caught V8 error's kind and message must cross as itself, not
// as the stale V8 error it copied.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SETUP = `var o;
  try { new URL(":::"); } catch (e) { o = e; o.tag = "v8"; }
  var f = new TypeError(o.message);
  f.tag = "wind";`;

const THROW_WIND = `(function () { ${SETUP} throw f; })()`;
const THROW_V8 = `(function () {
  var o;
  try { new URL(":::"); } catch (e) { o = e; o.tag = "v8"; }
  throw o;
})()`;

async function readOut(page: Parameters<typeof setContent>[0]): Promise<Record<string, unknown>> {
  const deadline = Date.now() + 15_000;
  for (;;) {
    const raw = await page.evaluate("JSON.stringify(window.__out)");
    if (typeof raw === "string") {
      const out = JSON.parse(raw) as Record<string, unknown>;
      if (out.done === true) return out;
    }
    if (Date.now() > deadline) throw new Error("timed out waiting for __out");
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
}

test("a Wind error keeps its own identity and an uncaught V8 error keeps its own", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__out = {};
      window.__events = [];
      window.addEventListener("error", function (e) {
        window.__events.push(e && e.error && e.error.tag);
      });
      try { window.eval(${JSON.stringify(THROW_WIND)}); } catch (e) { window.__out.script = e.tag; }
      try { window.eval(${JSON.stringify(THROW_V8)}); } catch (e) { window.__out.scriptV8 = e.tag; }
      window.eval(${JSON.stringify(`(function () {
        var p = Promise.resolve(1);
        p.constructor = { [Symbol.species]: function (executor) {
          executor(function () { ${SETUP} throw f; }, function () { ${SETUP} throw f; });
        } };
        p.then(function () { return 2; });
      })()`)});
      window.eval(${JSON.stringify(`(function () { ${SETUP}
        window.__windThrow = function () { throw f; };
      })()`)});
      window.eval(${JSON.stringify(`(function () { ${SETUP}
        window.__windThrowV8 = function () { throw o; };
      })()`)});
      setTimeout(function () {
        try { window.__windThrow(); } catch (e) { window.__out.timerCall = e.tag; }
        try { window.__windThrowV8(); } catch (e) { window.__out.timerCallV8 = e.tag; }
        window.__out.events = window.__events.slice();
        window.__out.done = true;
      }, 200);
    </script>`,
  );
  const out = await readOut(page);
  expect(out).toEqual({
    script: "wind",
    scriptV8: "v8",
    timerCall: "wind",
    timerCallV8: "v8",
    events: ["wind"],
    done: true,
  });
}, 60_000);

test("uncaught host DOMExceptions keep their identity on every page channel", async ({
  page,
  cdpSession,
}) => {
  const cdpErrors: string[] = [];
  cdpSession.on("Runtime.exceptionThrown", (event) => {
    cdpErrors.push(String(event.exceptionDetails.exception?.description));
  });
  await setContent(
    page,
    `<!doctype html><body><script>
      window.__seen = { errors: [], rejections: [] };
      function note(bucket) {
        return function (e) {
          var err = e.error || e.reason;
          bucket.push({
            dom: err instanceof DOMException,
            typeErr: err instanceof TypeError,
            name: err && err.name,
            ctor: err && err.constructor && err.constructor.name,
            message: err && err.message,
            stack: String(err && err.stack),
          });
        };
      }
      window.addEventListener("error", note(window.__seen.errors));
      window.addEventListener("unhandledrejection", note(window.__seen.rejections));
    </script>
    <script>
      var b = document.createElement("button");
      b.addEventListener("click", function () { document.querySelector("!!"); });
      document.body.appendChild(b);
      b.click();
      setTimeout(function () { document.querySelector("!!"); }, 0);
      window.eval('setTimeout(function () { document.querySelector("!!"); }, 10);');
      window.eval('Promise.resolve().then(function () { document.querySelector("!!"); });');
      window.eval('Promise.resolve().then(function () { try { new URL(":::"); } catch (e) {} throw new TypeError("wind-boom"); });');
    </script>
    <script>document.querySelector("!!");</script>`,
  );
  await page.waitForFunction(
    "window.__seen.errors.length >= 3 && window.__seen.rejections.length >= 2",
    { timeout: 15_000 },
  );
  const seen = (await page.evaluate("window.__seen")) as {
    errors: Record<string, unknown>[];
    rejections: Record<string, unknown>[];
  };
  expect(seen.errors).toHaveLength(3);
  for (const entry of seen.errors) {
    expect(entry).toMatchObject({ dom: true, name: "SyntaxError", ctor: "DOMException" });
  }
  expect(seen.rejections[0]).toMatchObject({
    dom: true,
    name: "SyntaxError",
    ctor: "DOMException",
  });
  expect(seen.rejections[1]).toMatchObject({
    typeErr: true,
    name: "TypeError",
    ctor: "TypeError",
    message: "wind-boom",
  });
  expect(seen.rejections[1]?.stack).toContain("TypeError: wind-boom");
  expect(seen.rejections[1]?.stack).not.toContain("wasm-glue");
  expect(cdpErrors.some((text) => text.startsWith("SyntaxError: Failed to execute"))).toBe(true);
  expect(cdpErrors.some((text) => text.includes("scopedQueryElements"))).toBe(true);
}, 60_000);

test("an uncaught host DOMException from page.evaluate keeps its identity", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, "<!doctype html><title>evaluate</title>");
  const rejection = await page.evaluate('document.querySelector("!!")').then(
    () => null,
    (error) => error as Error,
  );
  expect(rejection?.name).toBe("DOMException");
  expect(String(rejection?.message)).toMatch(/^SyntaxError: Failed to execute 'querySelectorAll'/);
  const evaluated = (await cdpSession.send("Runtime.evaluate", {
    expression: 'document.querySelector("!!")',
    returnByValue: false,
  })) as {
    exceptionDetails?: { exception?: { className?: string; description?: string } };
  };
  expect(evaluated.exceptionDetails?.exception?.className).toBe("DOMException");
  expect(String(evaluated.exceptionDetails?.exception?.description)).toMatch(
    /^SyntaxError: Failed to execute 'querySelectorAll'/,
  );
}, 60_000);

test("a parser module top-level throw keeps its own value", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__events = [];
      window.addEventListener("error", function (e) {
        var err = e.error;
        window.__events.push({
          same: err === window.__thrown,
          v8: err === window.__caught,
          tag: err && err.tag,
          name: err && err.name,
          message: err && err.message,
        });
      });
    </script><script type="module">
      try { new URL(":::"); } catch (e) { window.__caught = e; }
      var thrown = { name: "TypeError", message: window.__caught.message, tag: "parser-module" };
      window.__thrown = thrown;
      throw thrown;
    </script>`,
  );
  await page.waitForFunction("window.__events.length >= 1", { timeout: 15_000 });
  const events = await page.evaluate("window.__events");
  const message = await page.evaluate("window.__caught.message");
  expect(events).toEqual([
    { same: true, v8: false, tag: "parser-module", name: "TypeError", message },
  ]);
}, 60_000);

test("import() of a throwing module rejects with the thrown value", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__out = {};
      (async function () {
        var v8err;
        try { new URL(":::"); } catch (e) { v8err = e; }
        window.__out.message = v8err.message;
        var source = 'var v8; try { new URL(":::"); } catch (e) { v8 = e; }' +
          ' var m = { name: "TypeError", message: v8.message, tag: "module-import" };' +
          ' globalThis.__thrown = m; throw m;';
        var url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
        try {
          await window.eval('(function(){ return import(' + JSON.stringify(url) + '); })()');
          window.__out.result = "resolved";
        } catch (e) {
          window.__out.result = {
            same: e === globalThis.__thrown,
            v8: e === v8err,
            tag: e && e.tag,
            name: e && e.name,
            message: e && e.message,
          };
        }
        window.__out.done = true;
      })();
    </script>`,
  );
  const out = await readOut(page);
  expect(out.result).toEqual({
    same: true,
    v8: false,
    tag: "module-import",
    name: "TypeError",
    message: out.message,
  });
}, 60_000);

test("a module syntax error rejects with a SyntaxError", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.__out = {};
      (async function () {
        var url = URL.createObjectURL(new Blob(["var a = ;"], { type: "text/javascript" }));
        try {
          await window.eval('(function(){ return import(' + JSON.stringify(url) + '); })()');
          window.__out.result = "resolved";
        } catch (e) {
          window.__out.result = {
            syntax: e instanceof SyntaxError,
            name: e && e.name,
            message: e && e.message,
            stack: String(e && e.stack),
          };
        }
        window.__out.done = true;
      })();
    </script>`,
  );
  const out = await readOut(page);
  expect(out.result).toMatchObject({
    syntax: true,
    name: "SyntaxError",
    message: "Unexpected token ';'",
  });
  expect((out.result as { stack: string }).stack).toContain("SyntaxError: Unexpected token ';'");
}, 60_000);
