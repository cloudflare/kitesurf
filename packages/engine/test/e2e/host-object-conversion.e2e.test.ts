// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wind builtins must convert DOM host objects through the bridge, like Chrome.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const RUN = `
function runConversions(host) {
  var out = [];
  function rec(name, fn) {
    try { out.push(name + "=" + String(fn())); }
    catch (e) { out.push(name + "=err:" + e.name); }
  }
  rec("regexTest", function () { return /x/.test(host); });
  rec("errorMessage", function () { return new Error(host).message; });
  rec("errorToString", function () { var e = new Error("m"); e.name = host; return e.toString(); });
  rec("dateParse", function () { return Date.parse(host); });
  rec("parseInt", function () { return parseInt(host); });
  rec("mathFloor", function () { return Math.floor(host); });
  rec("stringIncludes", function () { return "abc".includes(host); });
  rec("encodeURIComponent", function () { return encodeURIComponent(host); });
  rec("jsonParse", function () { return JSON.parse(host); });
  rec("symbolFor", function () { var s = Symbol.for(host); return typeof s + ":" + Symbol.keyFor(s); });
  rec("intlStyle", function () { return new Intl.NumberFormat("en", { style: host }); });
  return out;
}
function makeHostElement() {
  var el = document.createElement("div");
  el.toString = function () { return "element-string"; };
  el.valueOf = function () { return 7; };
  return el;
}
`;

const DOCUMENT_EXPECTED = [
  "regexTest=false",
  "errorMessage=[object Document]",
  "errorToString=[object Document]: m",
  "dateParse=NaN",
  "parseInt=NaN",
  "mathFloor=NaN",
  "stringIncludes=false",
  "encodeURIComponent=%5Bobject%20Document%5D",
  "jsonParse=err:SyntaxError",
  "symbolFor=symbol:[object Document]",
  "intlStyle=err:RangeError",
].join("|");

const ELEMENT_EXPECTED = [
  "regexTest=false",
  "errorMessage=element-string",
  "errorToString=element-string: m",
  "dateParse=NaN",
  "parseInt=NaN",
  "mathFloor=7",
  "stringIncludes=false",
  "encodeURIComponent=element-string",
  "jsonParse=err:SyntaxError",
  "symbolFor=symbol:element-string",
  "intlStyle=err:RangeError",
].join("|");

test("Wind builtins convert host objects through the bridge", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      ${RUN}
      const RUN_TEXT = ${JSON.stringify(RUN)};
      window.__ksExpectedDocument = runConversions(document).join("|");
      window.__ksExpectedElement = runConversions(makeHostElement()).join("|");
      window.__ksWindDocument = window.eval(
        "(function(){" + RUN_TEXT + "; return runConversions(document).join('|');})()"
      );
      window.__ksWindElement = window.eval(
        "(function(){" + RUN_TEXT + "; return runConversions(makeHostElement()).join('|');})()"
      );
    </script></body>`,
  );
  const result = await page.evaluate(() => {
    const read = (name: string): string => String(Reflect.get(globalThis, name));
    return {
      expectedDocument: read("__ksExpectedDocument"),
      expectedElement: read("__ksExpectedElement"),
      windDocument: read("__ksWindDocument"),
      windElement: read("__ksWindElement"),
    };
  });
  expect(result.expectedDocument).toBe(DOCUMENT_EXPECTED);
  expect(result.expectedElement).toBe(ELEMENT_EXPECTED);
  expect(result.windDocument).toBe(DOCUMENT_EXPECTED);
  expect(result.windElement).toBe(ELEMENT_EXPECTED);
  expect(result.windDocument).toBe(result.expectedDocument);
  expect(result.windElement).toBe(result.expectedElement);
}, 60_000);
