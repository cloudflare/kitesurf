// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The engine must keep working when a page replaces the built-ins of the window they share.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const WORK = `
  window.log = [];
  const button = document.createElement("button");
  button.addEventListener("click", (event) => log.push(event.type, [1, 2].concat(3).length));
  document.body.append(button);
  button.click();
  log.push(new TextDecoder().decode(new Uint8Array([111, 107])));
  log.push(document.querySelectorAll("button").length, JSON.stringify([...button.classList]));
  document.title = "done";
`;
const EXPECTED = ["click", 3, "ok", 1, "[]"];

const REPLACEMENTS: Record<string, string> = {
  "the same Array": "window.Array = [].constructor;",
  "an Array without isArray": "window.Array = function () {};",
  "its own Array.isArray": "Array.isArray = (value) => value instanceof Array;",
  "an ArrayBuffer without isView": "window.ArrayBuffer = function () {};",
  "an Object without statics": "window.Object = function () {};",
};

for (const [name, script] of Object.entries(REPLACEMENTS)) {
  test(`a page replaces a built-in with ${name}`, async ({ page }) => {
    await setContent(page, `<!doctype html><body><script>${script}${WORK}</script></body>`);
    expect(await page.title()).toBe("done");
    expect(await page.evaluate("JSON.stringify(window.log)")).toBe(JSON.stringify(EXPECTED));
  }, 60_000);
}

test("Array keeps its identity on the window", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      window.Array = [].constructor;
      window.same = [window.Array === Array, Array === [].constructor, [] instanceof window.Array,
        window.Array.isArray([]), document.createTreeWalker(document).constructor !== Array].join();
    </script>`,
  );
  expect(await page.evaluate("window.same")).toBe("true,true,true,true,true");
}, 60_000);
