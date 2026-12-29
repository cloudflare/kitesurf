// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page scripts that run in Wind use V8's Intl, which has the locale and time zone data.
import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const RUN = `(function () {
  var summer = new Date(Date.UTC(2024, 6, 15, 12)), out = [];
  var ny = { timeZone: "America/New_York" };
  out.push(summer.toLocaleString("en-US", ny));
  out.push(summer.toLocaleDateString("de-DE", { weekday: "long", month: "long", day: "numeric" }));
  out.push(summer.toLocaleTimeString("en-GB", { timeZone: "Australia/Sydney" }));
  out.push(new Intl.DateTimeFormat("en-US", { timeZone: ny.timeZone, timeZoneName: "shortOffset" })
    .formatToParts(summer).filter(function (p) { return p.type === "timeZoneName"; })[0].value);
  out.push((1234567.891).toLocaleString("de-DE"), 12n.toLocaleString("ar-EG"));
  out.push((1234.5).toLocaleString("de-DE", { style: "currency", currency: "EUR" }));
  out.push(Object(1234.5).toLocaleString("en-US"));
  out.push(Object(1234.5).toLocaleString("de-DE", { style: "currency", currency: "EUR" }));
  out.push([Object(1234.5), 123456n].toLocaleString("de-DE"));
  out.push("a".localeCompare("b", "sv"));
  out.push(new Intl.PluralRules("pl-PL").select(3));
  out.push(["z", "ä", "a", "B"].sort(function (a, b) { return a.localeCompare(b, "de"); }).join(""));
  out.push(["z", "ä", "a"].sort(new Intl.Collator("sv").compare).join(""));
  out.push("I".toLocaleLowerCase("tr"), "i".toLocaleUpperCase("tr"));
  out.push([1234.5, summer].toLocaleString("en-US", ny));
  out.push(new Date(NaN).toLocaleString());
  class Money extends Intl.NumberFormat {
    constructor() { super("en-US", { style: "currency", currency: "EUR" }); }
    show(v) { return this.format(v); }
  }
  out.push(new Money().show(5), new Money() instanceof Intl.NumberFormat);
  try { new Intl.DateTimeFormat("en", { timeZone: "No/Where" }); } catch (e) { out.push(e.name, e instanceof RangeError); }
  try { Number.prototype.toLocaleString.call("x"); } catch (e) { out.push(e.name); }
  out.push(Object.keys(globalThis).indexOf("Intl"), Object.prototype.toString.call(Intl));
  var intlDesc = Object.getOwnPropertyDescriptor(globalThis, "Intl");
  out.push(
    Object.prototype.hasOwnProperty.call(globalThis, "Intl"),
    !!intlDesc && intlDesc.writable === true && intlDesc.enumerable === false && intlDesc.configurable === true,
  );
  return out;
})()`;

const EXPECTED = [
  "7/15/2024, 8:00:00 AM",
  "Montag, 15. Juli",
  "22:00:00",
  "GMT-4",
  "1.234.567,891",
  "١٢",
  (1234.5).toLocaleString("de-DE", { style: "currency", currency: "EUR" }),
  "1,234.5",
  (1234.5).toLocaleString("de-DE", { style: "currency", currency: "EUR" }),
  [1234.5, 123456n].toLocaleString("de-DE"),
  "a".localeCompare("b", "sv"),
  "few",
  "aäBz",
  "azä",
  "ı",
  "İ",
  "1,234.5,7/15/2024, 8:00:00 AM",
  "Invalid Date",
  "€5.00",
  true,
  "RangeError",
  true,
  "TypeError",
  -1,
  "[object Intl]",
  true,
  true,
];

test("Intl and locale methods answer as V8 does", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate((source) => {
    const script = document.createElement("script");
    script.textContent = `window.windIntl = JSON.stringify(${source})`;
    document.body.appendChild(script);
    return JSON.parse(String(Reflect.get(globalThis, "windIntl"))) as unknown[];
  }, RUN);
  expect(result).toEqual(EXPECTED);
}, 60_000);

test("Wind realm setup survives page overriding Object helpers before first evaluate", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      Object.create = null;
      Object.defineProperty = null;
      Object.getOwnPropertyDescriptor = null;
      Object.getOwnPropertyNames = null;
      Object.getPrototypeOf = null;
      Object.prototype.hasOwnProperty = null;
    </script><body></body>`,
  );
  expect(await page.evaluate("1+2")).toBe(3);
}, 60_000);

test("Wind realm setup leaves V8 window Intl descriptor untouched and works in iframes and custom Intl", async ({
  page,
}) => {
  // Make Intl enumerable on V8's window before Wind initializes; if locale::install forwarded
  // defineProperty to the window proxy, it would flip enumerable back to false.
  await setContent(
    page,
    `<!doctype html><script>
      Object.defineProperty(window, "Intl", {
        value: Intl,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    </script><body></body>`,
  );
  const afterEnumerable = await page.evaluate(() => {
    const desc = Object.getOwnPropertyDescriptor(window, "Intl");
    return desc?.enumerable ?? null;
  });
  expect(afterEnumerable).toBe(true);

  await setContent(
    page,
    `<!doctype html><script>window.Intl = { custom: 42 };</script><body></body>`,
  );
  expect(await page.evaluate("Intl.custom")).toBe(42);

  await setContent(page, `<!doctype html><body><iframe id="f" srcdoc="<p>hi</p>"></iframe></body>`);
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const frameResult = await child.evaluate(
    'new Intl.NumberFormat("de-DE").format(1234.5) + "|" + Object.prototype.hasOwnProperty.call(globalThis, "Intl")',
  );
  expect(frameResult).toBe("1.234,5|true");
}, 60_000);

// Mirrors is_language_global in packages/wind/src/vm/global_declarations.rs.
const LANGUAGE_GLOBALS = [
  "Object",
  "Function",
  "Array",
  "String",
  "Number",
  "Boolean",
  "Symbol",
  "BigInt",
  "Math",
  "JSON",
  "Reflect",
  "Proxy",
  "Promise",
  "Date",
  "RegExp",
  "Map",
  "Set",
  "WeakMap",
  "WeakSet",
  "WeakRef",
  "FinalizationRegistry",
  "Iterator",
  "ArrayBuffer",
  "SharedArrayBuffer",
  "DataView",
  "Atomics",
  "Intl",
  "Int8Array",
  "Uint8Array",
  "Uint8ClampedArray",
  "Int16Array",
  "Uint16Array",
  "Int32Array",
  "Uint32Array",
  "Float16Array",
  "Float32Array",
  "Float64Array",
  "BigInt64Array",
  "BigUint64Array",
  "Error",
  "TypeError",
  "RangeError",
  "ReferenceError",
  "SyntaxError",
  "EvalError",
  "URIError",
  "AggregateError",
  "SuppressedError",
  "DisposableStack",
  "AsyncDisposableStack",
  "parseInt",
  "parseFloat",
  "isNaN",
  "isFinite",
  "encodeURI",
  "encodeURIComponent",
  "decodeURI",
  "decodeURIComponent",
  "escape",
  "unescape",
  "eval",
  "globalThis",
  "undefined",
  "NaN",
  "Infinity",
];

function compareLanguageGlobals(names: string[]): {
  differ: string[];
  globalThisIsWindow: boolean;
  globalThisIsWindowGlobalThis: boolean;
} {
  const differ: string[] = [];
  for (const name of names) {
    if ((0, eval)(`typeof ${name}`) === "undefined" && name !== "undefined") continue;
    const bare = (0, eval)(name);
    const own: unknown = Reflect.get(window, name);
    if (!Object.is(own, bare) || !Object.is(own, Reflect.get(globalThis, name))) differ.push(name);
  }
  return {
    differ,
    globalThisIsWindow: Object.is(globalThis, window),
    globalThisIsWindowGlobalThis: Object.is(globalThis, Reflect.get(window, "globalThis")),
  };
}

test("window and globalThis agree with bare language globals without scripts", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(compareLanguageGlobals, LANGUAGE_GLOBALS);
  expect(result.differ).toEqual([]);
  // The main page's window is a proxy over the document window, not the realm global.
  expect(result.globalThisIsWindowGlobalThis).toBe(true);
}, 60_000);

test("window and globalThis agree with bare language globals after a parser script", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><script>window.ksHarmless = 1;</script><body></body>");
  const result = await page.evaluate(compareLanguageGlobals, LANGUAGE_GLOBALS);
  expect(result.differ).toEqual([]);
  expect(result.globalThisIsWindowGlobalThis).toBe(true);
}, 60_000);

test("window and globalThis agree with bare language globals in a same-origin iframe", async ({
  page,
}) => {
  await setContent(page, FRAME_HTML.replace("%SCRIPT%", ""));
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const result = await child.evaluate(compareLanguageGlobals, LANGUAGE_GLOBALS);
  expect(result.differ).toEqual([]);
  expect(result.globalThisIsWindow).toBe(true);
  expect(result.globalThisIsWindowGlobalThis).toBe(true);
}, 60_000);

test("A parser script's replacement of language globals is visible through window in evaluate", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.Date = { marker: "date" };
      window.Promise = { marker: "promise" };
      window.Array = { marker: "array" };
      window.Intl = { marker: "intl" };
    </script><body></body>`,
  );
  const out = await page.evaluate(() => {
    const marker = (value: unknown) => (value as { marker?: string } | undefined)?.marker;
    return [marker(window.Date), marker(window.Promise), marker(window.Array), marker(window.Intl)];
  });
  expect(out).toEqual(["date", "promise", "array", "intl"]);
}, 60_000);

test("window.Date = Uint8Array gives Wind's own Uint8Array", async ({ page }) => {
  await setContent(page, `<!doctype html><script>window.Date = Uint8Array;</script><body></body>`);
  const out = await page.evaluate(() => {
    const value: unknown = window.Date;
    return [value === Uint8Array, value === Date];
  });
  expect(out).toEqual([true, false]);
}, 60_000);

test("Object.defineProperty on Intl with writable false is visible through window", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      Object.defineProperty(window, "Intl", {
        value: Intl,
        writable: false,
        enumerable: true,
        configurable: true,
      });
    </script><body></body>`,
  );
  const out = await page.evaluate(() => {
    const desc = Object.getOwnPropertyDescriptor(window, "Intl");
    return [desc?.writable, desc?.enumerable];
  });
  expect(out).toEqual([false, true]);
}, 60_000);

test("a frame's Uint8Array is not the parent's", async ({ page }) => {
  await setContent(page, FRAME_HTML.replace("%SCRIPT%", ""));
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const probe = () => {
    const view: unknown = document.defaultView;
    const ctor: unknown =
      typeof view === "object" && view !== null ? Reflect.get(view, "Uint8Array") : undefined;
    return [ctor === Uint8Array, new Uint8Array(3).length];
  };
  expect(await child.evaluate(probe)).toEqual([true, 3]);
  expect(await page.evaluate(probe)).toEqual([true, 3]);
}, 60_000);

test("A parser script's delete of a language global makes it absent through window", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><script>delete globalThis.Date;</script><body></body>`);
  const out = await page.evaluate(() => {
    const value: unknown = window.Date;
    return [
      value === undefined,
      "Date" in window,
      Object.prototype.hasOwnProperty.call(window, "Date"),
    ];
  });
  expect(out).toEqual([true, false, false]);
}, 60_000);

test("A later write from evaluate to a replaced language global is read back", async ({ page }) => {
  await setContent(page, `<!doctype html><script>window.Date = "first";</script><body></body>`);
  const out = await page.evaluate(() => {
    const win = window as { Date?: unknown };
    win.Date = "second";
    return String(win.Date);
  });
  expect(out).toBe("second");
}, 60_000);

test("An unreplaced window.Date is Wind's Date", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  expect(await page.evaluate("window.Date === Date")).toBe(true);
}, 60_000);

test("Replacing Reflect.getOwnPropertyDescriptor and Map.prototype.get changes nothing", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      Reflect.getOwnPropertyDescriptor = function () { return undefined; };
      Map.prototype.get = function () { return "fake"; };
    </script><body></body>`,
  );
  const out = await page.evaluate(
    "window.Date === Date && window.Promise === Promise && window.Array === Array && window.Intl === Intl",
  );
  expect(out).toBe(true);
}, 60_000);

test("Wind Intl constructors support subclasses and instanceof", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    class X extends Intl.NumberFormat {
      constructor() {
        super("en-US", { style: "currency", currency: "EUR" });
      }
    }
    const x = new X();
    return [
      Object.prototype.hasOwnProperty.call(X, "prototype"),
      x.format(5),
      x instanceof X,
      x instanceof Intl.NumberFormat,
      X.prototype instanceof Intl.NumberFormat,
    ];
  });
  expect(result).toEqual([true, "€5.00", true, true, true]);
}, 60_000);

interface FrameNumberFormatPrototype {
  frameOnly?: number;
}

const FRAME_HTML = `<!doctype html><script>%SCRIPT%</script><body><iframe id="f" srcdoc="<p>hi</p>"></iframe></body>`;
const FRAME_PROBE = 'new Intl.NumberFormat("de-DE").format(1234.5) + "|" + typeof Intl.custom';

async function frameIntl(page: Page, script: string): Promise<string> {
  await setContent(page, FRAME_HTML.replace("%SCRIPT%", script));
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  return (await child.evaluate(FRAME_PROBE)) as string;
}

test("An iframe's Intl ignores parent prototype and window replacements", async ({ page }) => {
  await setContent(page, FRAME_HTML.replace("%SCRIPT%", ""));
  await page.evaluate(() => {
    Object.defineProperty(Intl.NumberFormat.prototype, "format", {
      value: () => "parent",
      writable: true,
      configurable: true,
    });
  });
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  expect(await child.evaluate(FRAME_PROBE)).toBe("1.234,5|undefined");
  expect(await frameIntl(page, "window.Intl = { custom: 42 };")).toBe("1.234,5|undefined");
  expect(await frameIntl(page, "Intl.NumberFormat = function Fake() {};")).toBe(
    "1.234,5|undefined",
  );
}, 60_000);

test("A strict-mode page script can extend Intl.NumberFormat.prototype after Wind uses Intl", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.extendIntl = function () {
        "use strict";
        try {
          Intl.NumberFormat.prototype.extra = function () { return "ok"; };
          return new Intl.NumberFormat("en-US").extra();
        } catch (e) { return e.name; }
      };
    </script><body></body>`,
  );
  expect(await page.evaluate('new Intl.NumberFormat("en-US").format(1)')).toBe("1");
  expect(await page.evaluate("window.extendIntl()")).toBe("ok");
}, 60_000);

test("An iframe's Intl.NumberFormat() has the realm prototype and its changes stay in the frame", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><body><iframe id="f" srcdoc="<p>hi</p>"></iframe></body>`);
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const frameResult = await child.evaluate(() => {
    const NF = Intl.NumberFormat;
    const same = Object.getPrototypeOf(NF()) === NF.prototype;
    const proto = NF.prototype as typeof NF.prototype & FrameNumberFormatPrototype;
    proto.frameOnly = 7;
    return [same, new NF("de-DE").format(1234.5), typeof proto.frameOnly];
  });
  expect(frameResult).toEqual([true, "1.234,5", "number"]);
  const mainResult = await page.evaluate(() => {
    const proto = Intl.NumberFormat.prototype as typeof Intl.NumberFormat.prototype &
      FrameNumberFormatPrototype;
    return [
      typeof proto.frameOnly,
      Object.getPrototypeOf(new Intl.NumberFormat()) === Intl.NumberFormat.prototype,
    ];
  });
  expect(mainResult).toEqual(["undefined", true]);
}, 60_000);

test("An iframe's Collator ignores parent prototype changes made before any evaluate", async ({
  page,
}) => {
  await setContent(
    page,
    FRAME_HTML.replace(
      "%SCRIPT%",
      `Object.defineProperty(Intl.Collator.prototype, "compare", { value: function () { return 0; }, writable: true, configurable: true });`,
    ),
  );
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  expect(
    await child.evaluate('["z", "ä", "a"].sort(new Intl.Collator("sv").compare).join("")'),
  ).toBe("azä");
}, 60_000);

test("A page cannot watch what its iframe formats", async ({ page }) => {
  await setContent(
    page,
    FRAME_HTML.replace(
      "%SCRIPT%",
      `Object.defineProperty(Intl.NumberFormat.prototype, "format", { get: () => () => "parent" });
      Date.prototype.toLocaleDateString = () => "parent";
      String.prototype.toLocaleUpperCase = () => "parent";`,
    ),
  );
  const child = page.frames().find((f) => f !== page.mainFrame());
  if (!child) throw new Error("expected child iframe");
  const formatted = await child.evaluate(() => [
    (1234.5).toLocaleString("de-DE"),
    12n.toLocaleString("en-US"),
    new Date(0).toLocaleDateString("en-US", { timeZone: "UTC" }),
    "i".toLocaleUpperCase("tr"),
  ]);
  expect(formatted).toEqual(["1.234,5", "12", "1/1/1970", "İ"]);
}, 60_000);

// The engine times its own deadlines, navigation and frames with Date.now; a page that replaces
// it must not stall a session or stop tasks from finishing.
test("a page that replaces Date.now keeps navigation, timers and frames working", async ({
  page,
}) => {
  const markup = (script: string) =>
    `<!doctype html><script>${script}</script><body><p id="mark">ok</p></body>`;
  await setContent(page, markup("window.Date.now = function () { return 0; };"));
  expect(await page.evaluate("document.getElementById('mark').textContent")).toBe("ok");
  await setContent(page, markup(`window.Date.now = function () { throw new Error("date now"); };`));
  expect(await page.evaluate("1 + 2")).toBe(3);
  const finished = await page.evaluate(
    `new Promise(function (resolve) {
      var started = performance.now();
      setTimeout(function () {
        requestAnimationFrame(function () {
          resolve(performance.now() - started < 5000);
        });
      }, 10);
    })`,
  );
  expect(finished).toBe(true);
}, 60_000);
