// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The engine keeps the bytes of cross-origin images up to a limit. A page with more photos than
// that still has to show each of them when it is scrolled to.
import { readEngineMemory } from "./cdp-read";
import { expect, test } from "./harness";
import { decodePng } from "./png";

const PAGE = "https://ks.invalid/photos.html";
const PHOTOS = "https://ks-photos.invalid/";
// A photo of another origin is kept as its bytes alone, so the page cannot read them. Noise makes
// the photo heavy and gives each one pixels of its own.
const PHOTO = "https://ks-other.invalid/__fixtures/big-image.png?side=512&noise=1&seed=";
// Together these are over the limit of 16 MiB, which is not known here.
// The first is then the oldest, and goes. Its pixels are kept apart, at the size it was drawn.
const OTHERS = 32;

const HTML = `<!doctype html><style>body { margin: 0; background: #fff } img { display: block; width: 40px }</style>
<img src="${PHOTOS}first.png"><div style="height: 3000px"></div>
<script>
  window.loaded = 0;
  function addOthers() {
    for (let index = 0; index < ${OTHERS}; index++) {
      const photo = new Image();
      photo.onload = () => window.loaded++;
      photo.src = "${PHOTOS}" + index + ".png";
      document.body.append(photo);
    }
  }
</script>`;

test("a photo whose bytes were dropped is fetched once more and drawn", async ({ page }) => {
  const fetches = new Map<string, number>();
  await page.setViewport({ width: 200, height: 200 });
  await page.setRequestInterception(true);
  page.on("request", (req) => {
    const url = req.url();
    if (url === PAGE) {
      void req.respond({ status: 200, contentType: "text/html", body: HTML });
    } else if (url.startsWith(PHOTOS)) {
      fetches.set(url, (fetches.get(url) ?? 0) + 1);
      const name = url.slice(PHOTOS.length).replace(".png", "");
      const seed = name === "first" ? 0 : Number(name) + 1;
      void req.continue({ url: PHOTO + seed });
    } else {
      void req.continue();
    }
  });
  // The page behind the photo is white, so a pixel of the photo is darker than that.
  const expectDrawn = async () => {
    const shot = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
    let darkest = 255;
    for (const [x, y] of [
      [4, 4],
      [20, 20],
      [36, 36],
    ] as const) {
      const at = (y * shot.width + x) * 4;
      const [red = 255, green = 255, blue = 255] = shot.data.subarray(at, at + 3);
      darkest = Math.min(darkest, red, green, blue);
    }
    expect(darkest, "the photo is drawn").toBeLessThan(230);
  };
  await page.goto(PAGE, { waitUntil: "load" });
  // Drawing the photo reads its bytes, so this comes first or it would not be the oldest.
  await expectDrawn();
  await page.evaluate("addOthers()");
  await page.waitForFunction(`window.loaded === ${OTHERS}`);
  const { retainedImageCount } = await readEngineMemory(await page.createCDPSession());
  expect(retainedImageCount, "some photos were dropped").toBeLessThan(OTHERS + 1);
  expect(fetches.get(`${PHOTOS}first.png`)).toBe(1);

  await page.evaluate("document.images[0].style.width = '160px'");
  await expectDrawn();
  await expectDrawn();
  expect(fetches.get(`${PHOTOS}first.png`), "one fetch serves both frames").toBe(2);
}, 120_000);
