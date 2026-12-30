// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("range_checkbox_radio_have_visible_overflow", async ({ page }) => {
  await setContent(
    page,
    "<!doctype html><body><input id=r type=range><input id=c type=checkbox><input id=t type=text>",
  );
  const overflow = await page.evaluate(() => {
    const style = (id: string) => getComputedStyle(document.getElementById(id)!);
    return {
      range: style("r").overflow,
      checkbox: style("c").overflow,
      text: style("t").overflow,
    };
  });
  expect(overflow).toEqual({ range: "visible", checkbox: "visible", text: "clip" });
}, 60_000);
