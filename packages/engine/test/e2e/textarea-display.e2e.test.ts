// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The HTML rendering section gives a <textarea> the same display as an <input>,
// and WPT css/css-display/textarea-display.html asserts it.
// https://html.spec.whatwg.org/multipage/rendering.html#the-textarea-element-rendering
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const html = `<!doctype html><html><body style="margin:0">
  <textarea style="width:240px;box-sizing:border-box"></textarea>
  <input><div></div>
</body></html>`;

test("a textarea computes display: inline-block", async ({ page }) => {
  await setContent(page, html);
  const result = await page.evaluate(() => {
    const display = (selector: string) =>
      getComputedStyle(document.querySelector(selector)!).display;
    const textarea = document.querySelector("textarea")!;
    return {
      textarea: display("textarea"),
      input: display("input"),
      div: display("div"),
      rectWidth: textarea.getBoundingClientRect().width,
      cssWidth: getComputedStyle(textarea).width,
    };
  });

  expect(result.textarea).toBe("inline-block");

  // Negative controls: the neighbouring UA displays are unchanged.
  expect(result.input).toBe("inline-block");
  expect(result.div).toBe("block");

  // The inline-block box still lays out at its authored width.
  expect(result.cssWidth).toBe("240px");
  expect(result.rectWidth).toBe(240);
}, 60_000);
