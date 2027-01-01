// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("remove() detaches elements and text from a DOMParser document", async ({ page }) => {
  await setContent(page, "<p>live</p>");

  const result = await page.evaluate(() => {
    const { body } = new DOMParser().parseFromString("<p>a</p>b", "text/html");
    const paragraph = body.firstChild!;
    paragraph.remove();
    const afterParagraph = body.innerHTML;
    paragraph.remove();
    const text = body.firstChild!;
    text.remove();
    return {
      afterParagraph,
      afterText: body.innerHTML,
      detached: paragraph.parentNode === null && text.parentNode === null,
      live: document.body.innerHTML,
    };
  });

  expect(result).toEqual({
    afterParagraph: "b",
    afterText: "",
    detached: true,
    live: "<p>live</p>",
  });
});
