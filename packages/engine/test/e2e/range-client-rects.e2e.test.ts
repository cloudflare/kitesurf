// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Each rect is written as `line:letters before+letters`. The letters of a monospace font are all
// as wide and every line is 30px high, so this says the same with any such font.
const HTML = `<!DOCTYPE html><style>
  body { margin: 0; font: 20px/30px monospace; }
  p { margin: 0; width: 400px; }
  .narrow { width: 6.5em; }
</style>
<p id="unit"><span>m</span></p>
<p id="plain">hello world</p>
<p id="spaces">  a   b  </p>
<p id="mixed">one <b>two</b> three</p>
<p id="narrow" class="narrow">aaaa bbbb cccc</p>
<p id="link" class="narrow">aa <a>bbbb cccc dddd</a> ee</p>
<p id="rtl" dir="rtl">\u05d0\u05d1\u05d2</p>
<p id="break">a<br>b</p>
<p id="pre" style="white-space: pre">ab\ncd</p>
<p id="upper" style="text-transform: uppercase">stra\u00dfe</p>
<p id="spaced" style="letter-spacing: 1ch">abc</p>
<p id="contents" style="display: contents">text</p>
<p id="none" hidden>text</p>
<p id="split"><span>xx<i style="display: block">b</i>yy</span></p>
<div style="height: 9000px"></div>
<p id="far" class="narrow">aaaa bbbb cccc</p>
<script>
  const byId = (id) => document.getElementById(id);
  const isNear = (a, b) => Math.abs(a - b) < 0.05;
  let unit;
  const show = (id, rects) => {
    const block = byId(id).getBoundingClientRect();
    return [...rects].map((r) => {
      const line = Math.floor((r.top - block.top) / 30);
      const [from, count] = [r.left - block.left, r.width].map((x) => +(x / unit.width).toFixed(1));
      return line + ":" + from + "+" + count;
    }).join(" ");
  };
  const range = (start, startOffset, end, endOffset) => {
    const r = document.createRange();
    r.setStart(start, startOffset);
    r.setEnd(end, endOffset);
    return r;
  };
  const inText = (id, start, end) => {
    const text = byId(id).firstChild;
    return show(id, range(text, start, text, end).getClientRects());
  };
  const sizes = (rects) => [...rects].map((r) => [r.width, r.height]);
  window.__read = () => {
    unit = byId("unit").firstChild.getBoundingClientRect();
    const [mixed, link, br] = [byId("mixed"), byId("link"), byId("break")];
    const [one, two, three] = mixed.childNodes;
    const across = range(one, 2, three, 3);
    const [bounds, first] = [across.getBoundingClientRect(), across.getClientRects()[0]];
    const hebrew = range(byId("rtl").firstChild, 0, byId("rtl").firstChild, 1);
    const linkRects = link.querySelector("a").getClientRects();
    const linkBounds = link.querySelector("a").getBoundingClientRect();
    const detached = document.createElement("p");
    detached.textContent = "text";
    const outside = range(detached, 0, detached, 1);
    return {
      word: inText("plain", 6, 11),
      caret: inText("plain", 3, 3),
      spaces: [inText("spaces", 0, 9), inText("spaces", 3, 6)],
      wrapped: inText("narrow", 0, 14),
      acrossNodes: show("mixed", across.getClientRects()),
      acrossBounds: show("mixed", [bounds]),
      asHighAsAnElement: isNear(first.height, unit.height) && isNear(first.top, bounds.top),
      element: show("mixed", range(mixed, 1, mixed, 2).getClientRects()),
      link: show("link", linkRects),
      linkBounds: isNear(linkBounds.top, linkRects[0].top) &&
        isNear(linkBounds.bottom, linkRects[1].bottom),
      startsAtTheRight: isNear(hebrew.getBoundingClientRect().right, 400),
      br: show("break", br.childNodes[1].getClientRects()),
      newline: inText("pre", 1, 4),
      upper: inText("upper", 4, 5),
      spaced: inText("spaced", 1, 2),
      boxless: ["contents", "none"].map((id) => byId(id).getClientRects().length),
      boxlessBounds: sizes(["contents", "none"].map((id) => byId(id).getBoundingClientRect())),
      split: byId("split").firstChild.getClientRects().length,
      outside: [outside.getClientRects().length, ...sizes([outside.getBoundingClientRect()])[0]],
      far: inText("far", 0, 14),
    };
  };
</script>`;

const EXPECTED = {
  word: "0:6+5",
  caret: "0:3+0",
  spaces: ["0:0+3", "0:1+1"],
  wrapped: "0:0+9 1:0+4",
  acrossNodes: "0:2+2 0:4+3 0:4+3 0:7+3",
  acrossBounds: "0:2+8",
  asHighAsAnElement: true,
  element: "0:4+3 0:4+3",
  link: "0:3+4 1:0+9",
  linkBounds: true,
  startsAtTheRight: true,
  br: "0:1+0",
  newline: "0:1+1 0:2+0 1:0+1",
  upper: "0:4+2",
  spaced: "0:2+2",
  boxless: [0, 0],
  boxlessBounds: [
    [0, 0],
    [0, 0],
  ],
  split: 3,
  outside: [0, 0, 0],
  far: "0:0+9 1:0+4",
};

test("getClientRects has one rect for each box and each line of a range", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, HTML);
  expect(await page.evaluate("window.__read()")).toEqual(EXPECTED);
  await page.evaluate("window.scrollTo(0, 8800)");
  expect(await page.evaluate("window.__read()")).toEqual(EXPECTED);
}, 60_000);
