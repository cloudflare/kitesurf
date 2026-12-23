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
// Together these are over the limit of 16 MiB, which is not known here.
// The first is then the oldest, and goes. Its pixels are kept apart, at the size it was drawn.
const OTHERS = 32;
const PHOTO_BYTES = 600 * 1024;
// 512 pixels wide and high, so a small drawing of it does not serve a large one.
const RED_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAgAAAAIAAQMAAADOtka5AAAAA1BMVEX/AAAZ4gk3AAAANklEQVR42u3BAQEAAACCIP+vbkhAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB8G4IAAAFjdVCkAAAAAElFTkSuQmCC",
  "base64",
);

const HTML = `<!doctype html><style>body { margin: 0 } img { display: block; width: 40px }</style>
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
  // What follows the end of a PNG is not read, so it only makes the photo heavy.
  // Its pixels stay the same.
  const photo = Buffer.concat([RED_PNG, Buffer.alloc(PHOTO_BYTES)]);
  const fetches = new Map<string, number>();
  await page.setViewport({ width: 200, height: 200 });
  await page.setRequestInterception(true);
  page.on("request", (req) => {
    const url = req.url();
    if (url === PAGE) {
      void req.respond({ status: 200, contentType: "text/html", body: HTML });
    } else if (url.startsWith(PHOTOS)) {
      fetches.set(url, (fetches.get(url) ?? 0) + 1);
      void req.respond({ status: 200, contentType: "image/png", body: photo });
    } else {
      void req.continue();
    }
  });
  const expectRed = async () => {
    const shot = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
    const middle = (20 * shot.width + 20) * 4;
    const [red = 0, green = 255, blue = 255] = shot.data.subarray(middle, middle + 3);
    expect(red).toBeGreaterThan(200);
    expect(Math.max(green, blue)).toBeLessThan(80);
  };
  await page.goto(PAGE, { waitUntil: "load" });
  // Drawing the photo reads its bytes, so this comes first or it would not be the oldest.
  await expectRed();
  await page.evaluate("addOthers()");
  await page.waitForFunction(`window.loaded === ${OTHERS}`);
  const { retainedImageCount } = await readEngineMemory(await page.createCDPSession());
  expect(retainedImageCount, "some photos were dropped").toBeLessThan(OTHERS + 1);
  expect(fetches.get(`${PHOTOS}first.png`)).toBe(1);

  await page.evaluate("document.images[0].style.width = '160px'");
  await expectRed();
  await expectRed();
  expect(fetches.get(`${PHOTOS}first.png`), "one fetch serves both frames").toBe(2);
}, 120_000);
