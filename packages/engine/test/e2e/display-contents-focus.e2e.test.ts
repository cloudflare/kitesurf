// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A display: contents element generates no box but keeps its focusability.
// https://drafts.csswg.org/css-display-3/#box-generation
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("display: contents elements take focus and match :focus", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
    <style>
      #test { --test-var: test-not-focused; }
      #test:focus { --test-var: test-focused; }
    </style>
    <div id="test" style="display: contents" tabindex="1">Hello</div>
    <button id="button" style="display: contents">x</button>
    <a id="link" href="#" style="display: contents">x</a>
    <div id="none" style="display: none"><span id="hidden" tabindex="0" style="display: contents">h</span></div>
    </body></html>`,
  );

  const report = await page.evaluate(() => {
    const test = document.getElementById("test");
    const button = document.getElementById("button");
    const link = document.getElementById("link");
    const hidden = document.getElementById("hidden");
    if (!test || !button || !link || !hidden) throw new Error("Missing element");
    const before = getComputedStyle(test).getPropertyValue("--test-var").trim();
    test.focus();
    const focused = document.activeElement === test;
    const style = getComputedStyle(test).getPropertyValue("--test-var").trim();
    button.focus();
    const buttonFocused = document.activeElement === button;
    link.focus();
    const linkFocused = document.activeElement === link;
    hidden.focus();
    const hiddenFocused = document.activeElement === hidden;
    return { before, focused, style, buttonFocused, linkFocused, hiddenFocused };
  });

  expect(report).toEqual({
    before: "test-not-focused",
    focused: true,
    style: "test-focused",
    buttonFocused: true,
    linkFocused: true,
    hiddenFocused: false,
  });
}, 60_000);
