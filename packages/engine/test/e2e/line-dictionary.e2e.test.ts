// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// None of these have spaces, so only a dictionary finds the places where a line can end.
const TEXTS = {
  Thai: "ภาษาไทยเป็นภาษาที่สวยงาม".repeat(4),
  Lao: "ພາສາລາວເປັນພາສາທີ່ສວຍງາມ".repeat(4),
  Khmer: "ភាសាខ្មែរជាភាសាដ៏ស្រស់ស្អាត".repeat(4),
  Burmese: "မြန်မာဘာသာစကားသည်လှပသောဘာသာစကားဖြစ်သည်".repeat(4),
};

const markup = (text: string) =>
  `<!DOCTYPE html><style>p { width: 160px; margin: 0; font-size: 16px; line-height: 20px }</style>
<p id="text">${text}</p>`;

for (const [script, text] of Object.entries(TEXTS)) {
  test(`${script} text wraps the same in the markup and added after load`, async ({ page }) => {
    const height = () =>
      page.evaluate(() => document.getElementById("text")!.getBoundingClientRect().height);

    await setContent(page, markup(""));
    expect(await height()).toBe(0);
    await page.evaluate((late) => {
      document.getElementById("text")!.textContent = late;
    }, text);
    await expect.poll(height, { timeout: 10_000 }).toBeGreaterThanOrEqual(60);
    const late = await height();

    await setContent(page, markup(text));
    await expect.poll(height, { timeout: 10_000 }).toBe(late);
  });
}
