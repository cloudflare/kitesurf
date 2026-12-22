// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
  <rect width="4" height="4" fill="red"/></svg>`;
const RED = "data:image/svg+xml," + encodeURIComponent(SVG);
const PARSED = `<!doctype html><body><img src="${RED}"><canvas></canvas><p></p></body>`;

// A parsed document counts its nodes from the start again, so its image can have the id of one in
// the page. It loads nothing and its canvas is blank, so there is nothing of them to draw.
test("the images and canvases of a parsed document draw nothing", async ({ page }) => {
  await setContent(page, `<!doctype html><body><img src="${RED}"></body>`);
  const result = await page.evaluate((markup) => {
    const context = document.createElement("canvas").getContext("2d")!;
    const painted = () => Array.from(context.getImageData(1, 1, 1, 1).data);
    const parsed = new DOMParser().parseFromString(markup, "text/html");
    const nameOf = (run: () => unknown) => {
      try {
        run();
        return "no error";
      } catch (error) {
        return (error as Error).name;
      }
    };
    const draw = (selector: string) =>
      nameOf(() => context.drawImage(parsed.querySelector(selector) as HTMLImageElement, 0, 0));
    const drawn = [draw("img"), draw("canvas"), draw("p")];
    const imagePattern = context.createPattern(parsed.querySelector("img")!, "repeat");
    const canvasPattern = context.createPattern(parsed.querySelector("canvas")!, "repeat");
    const isPattern = canvasPattern instanceof CanvasPattern;
    context.fillStyle = canvasPattern!;
    context.fillRect(0, 0, 4, 4);
    const blank = painted();
    context.drawImage(document.querySelector("img")!, 0, 0);
    return { drawn, imagePattern, isPattern, blank, page: painted() };
  }, PARSED);

  expect(result).toEqual({
    drawn: ["no error", "no error", "TypeError"],
    imagePattern: null,
    isPattern: true,
    blank: [0, 0, 0, 0],
    page: [255, 0, 0, 255],
  });
});

test("a page can observe a document that it parsed or that a frame holds", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/iframe-host.html", {
    waitUntil: "load",
    timeout: 30000,
  });
  const result = await page.evaluate(() => {
    const observer = new MutationObserver(() => {});
    const options = { childList: true, attributes: true, subtree: true };
    const parsed = new DOMParser().parseFromString("<p>a</p>", "text/html");
    observer.observe(parsed, options);
    observer.observe(parsed.body, options);
    observer.observe(document.querySelector("iframe")!.contentDocument!, options);
    for (const element of document.querySelectorAll("*")) element.setAttribute("title", "t");
    const foreign = observer.takeRecords().length;

    document.body.append(parsed.body.firstChild!);
    document.querySelector("p")!.setAttribute("title", "u");
    return { foreign, adopted: observer.takeRecords().length };
  });
  expect(result).toEqual({ foreign: 0, adopted: 0 });
});
