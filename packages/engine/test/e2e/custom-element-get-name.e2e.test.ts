// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// https://html.spec.whatwg.org/multipage/custom-elements.html#dom-customelementregistry-getname

test("getName() returns the defined name and rejects non-constructors", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const out: Record<string, unknown> = {};
    class Defined extends HTMLElement {}
    class Undefined extends HTMLElement {}

    const getName = customElements.getName as (value: unknown) => string | null;
    customElements.define("x-get-name", Defined);
    out.defined = getName(Defined);
    out.undefined = getName(Undefined);

    for (const [name, value] of [
      ["missing", undefined],
      ["plainObject", {}],
      ["arrow", () => {}],
    ] as const) {
      try {
        getName(value);
        out[name] = "no throw";
      } catch (error) {
        out[name] = (error as Error).name;
      }
    }
    return out;
  });

  expect(result).toEqual({
    defined: "x-get-name",
    undefined: null,
    missing: "TypeError",
    plainObject: "TypeError",
    arrow: "TypeError",
  });
});
