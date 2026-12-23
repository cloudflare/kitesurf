// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page scripts that run in Wind use V8's Intl, which has the locale and time zone data.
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
