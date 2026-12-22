// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page scripts run on V8 and evaluated code on Wind. Both must see one value for each global.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SCRIPT = `
var out = [], geval = eval, declared = 1;
function log(name, value) { out.push(name + "=" + value); }
geval("created = 1"); log("created", created);
created = 2; log("page write", geval("created"));
window.created = 3; log("window write", geval("created"));
geval("created++"); log("eval increment", created);
created = 9; log("after increment", geval("created"));
geval("declared = 5"); log("declared", window.declared);
declared = 6; log("declared write", geval("declared"));
geval("globalThis.member = 1; member"); member = 2; log("member", geval("member"));
geval("(function () { 'use strict'; member = 3; })()"); member = 4; log("strict", geval("member"));
delete window.member; log("deleted", geval("typeof member"));
log("internal names", Object.getOwnPropertyNames(window).filter(function (n) { return /^\\$ks/.test(n); }).length);
`;

test("evaluated code and page scripts share the value of a global", async ({ page }) => {
  await setContent(page, `<!doctype html><script>${SCRIPT}</script>`);
  expect(await page.evaluate("out.join('\\n')")).toBe(
    [
      "created=1",
      "page write=2",
      "window write=3",
      "eval increment=4",
      "after increment=9",
      "declared=5",
      "declared write=6",
      "member=2",
      "strict=4",
      "deleted=undefined",
      "internal names=0",
    ].join("\n"),
  );
});
