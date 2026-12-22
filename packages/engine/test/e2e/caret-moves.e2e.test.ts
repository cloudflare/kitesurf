// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const STYLE = `<!doctype html><style>
  body { margin: 0; font: 20px/30px monospace } p { margin: 0 }
  #row { display: flex } #row > div { width: 200px }
</style>`;

type Step = [direction: string, granularity: string];

// Put the caret at an offset in the first text of an element, move it, and tell where it is after
// each step: the element that has the text, and the offset in it.
function walk(page: Page, selector: string, offset: number, steps: Step[]): Promise<string[]> {
  return page.evaluate(
    (root: string, at: number, moves: Step[]) => {
      const selection = getSelection()!;
      const firstText = (node: Node): Node => (node.firstChild ? firstText(node.firstChild) : node);
      selection.collapse(firstText(document.querySelector(root)!), at);
      return moves.map(([direction, granularity]) => {
        selection.modify("move", direction, granularity);
        const { focusNode, focusOffset } = selection;
        return `${focusNode?.parentElement?.id} ${focusOffset}`;
      });
    },
    selector,
    offset,
    steps,
  );
}

const forward = (granularity: string): Step => ["forward", granularity];
const backward = (granularity: string): Step => ["backward", granularity];

test("a caret steps over the letters that are shown", async ({ page }) => {
  await setContent(
    page,
    `${STYLE}<p id="a">
      ab   <b id="b">
      e\u0301\u{1f600}</b>
    </p><p id="c">f</p>`,
  );
  const letters = Array.from({ length: 6 }, () => forward("character"));
  expect(await walk(page, "#a", 7, letters)).toEqual(["a 8", "a 9", "a 10", "b 9", "b 11", "c 0"]);
  const back = Array.from({ length: 6 }, () => backward("character"));
  expect(await walk(page, "#c", 0, back)).toEqual(["b 11", "b 9", "b 7", "a 9", "a 8", "a 7"]);
});

test("a caret goes by words, paragraphs and to the ends", async ({ page }) => {
  await setContent(
    page,
    `${STYLE}<p id="a">one don't.</p>
    <p id="b">two<br>six</p><p id="c">ten</p>`,
  );
  const words = Array.from({ length: 4 }, () => forward("word"));
  expect(await walk(page, "#a", 0, words)).toEqual(["a 3", "a 9", "a 10", "b 3"]);
  expect(await walk(page, "#a", 1, [forward("paragraphboundary")])).toEqual(["a 10"]);
  const paragraphs = Array.from({ length: 3 }, () => forward("paragraph"));
  expect(await walk(page, "#a", 1, paragraphs)).toEqual(["b 1", "b 1", "c 1"]);
  expect(await walk(page, "#b", 1, [forward("documentboundary")])).toEqual(["c 3"]);
  expect(await walk(page, "#b", 1, [backward("documentboundary")])).toEqual(["a 0"]);
});

test("a caret goes from line to line on the screen and keeps its place", async ({ page }) => {
  await setContent(
    page,
    `${STYLE}<p id="a" style="width: 7em">
      aaaa bbbb cccc</p><p id="b">x</p><p id="c">
      after</p>
    <div id="row"><div><p id="d">one</p><p id="e">two</p></div>
    <div><p id="f">six</p><p id="g">ten</p></div></div>`,
  );
  const down = Array.from({ length: 5 }, () => forward("line"));
  const lines = await walk(page, "#a", 9, down);
  expect(lines).toEqual(["a 19", "b 1", "c 9", "d 2", "e 2"]);
  const up = Array.from({ length: 2 }, () => backward("line"));
  expect(await walk(page, "#c", 9, up)).toEqual(["b 1", "a 19"]);
  expect(await walk(page, "#f", 1, [forward("line")])).toEqual(["g 1"]);
  const ends = [forward("lineboundary"), backward("lineboundary")];
  expect(await walk(page, "#a", 9, ends)).toEqual(["a 16", "a 7"]);
  expect(await walk(page, "#a", 19, ends)).toEqual(["a 21", "a 17"]);
});

test("a caret does not leave the element that it edits", async ({ page }) => {
  await setContent(
    page,
    `${STYLE}<p id="a">one</p><div id="host" contenteditable><p id="b">two</p>
    <p id="c">six <i id="island" contenteditable="false">no</i> ten</p></div><p id="d">end</p>`,
  );
  for (const granularity of ["character", "word", "line", "paragraph", "documentboundary"]) {
    expect(await walk(page, "#c", 4, [forward("documentboundary")])).toEqual(["c 4"]);
    const ends = await page.evaluate((unit: string) => {
      const selection = getSelection()!;
      const [first, last] = [document.getElementById("b")!, document.getElementById("c")!];
      return [first.firstChild!, last.lastChild!].map((text, index) => {
        selection.collapse(text, index * 4);
        selection.modify("move", index ? "forward" : "backward", unit);
        return selection.focusNode === text ? selection.focusOffset : -1;
      });
    }, granularity);
    expect(ends).toEqual([0, 4]);
  }
  // The part that cannot be edited is one step, and no caret goes into it.
  const passed = await page.evaluate(() => {
    const selection = getSelection()!;
    const text = document.getElementById("c")!.firstChild!;
    selection.collapse(text, 4);
    selection.modify("move", "forward", "character");
    const { focusNode, focusOffset } = selection;
    return [focusNode === text.parentNode, focusOffset];
  });
  expect(passed).toEqual([true, 2]);
});

test("a step by line extends a selection from where it began", async ({ page }) => {
  await setContent(page, `${STYLE}<p id="a">one</p><p id="b">two</p><p id="c">six</p>`);
  const text = await page.evaluate(() => {
    const selection = getSelection()!;
    selection.collapse(document.getElementById("a")!.firstChild, 2);
    selection.modify("extend", "forward", "line");
    selection.modify("extend", "forward", "line");
    return [selection.anchorOffset, selection.focusOffset, selection.toString()];
  });
  expect(text).toEqual([2, 2, "e\n\ntwo\n\nsi"]);
});

test("a point has a caret position and a range", async ({ page }) => {
  await setContent(
    page,
    `${STYLE}<p id="a" style="text-transform: uppercase">stra\u00dfe</p>
    <input id="i" value="text" style="display: block; font: inherit; border: 0; padding: 0">
    <canvas id="k" width="50" height="50" style="display: block"></canvas>`,
  );
  const found = await page.evaluate(() => {
    const text = document.getElementById("a")!.firstChild!;
    const range = document.createRange();
    range.setStart(text, 2);
    const place = range.getBoundingClientRect();
    const [x, y] = [place.x + 2, place.y + place.height / 2];
    const position = document.caretPositionFromPoint(x, y)!;
    const caret = document.caretRangeFromPoint(x, y)!;
    const rect = position.getClientRect()!;
    const middle = (id: string) => {
      const box = document.getElementById(id)!.getBoundingClientRect();
      return [box.x + box.width / 2, box.y + box.height / 2] as const;
    };
    const canvas = document.caretPositionFromPoint(...middle("k"))!;
    const [, row] = middle("i");
    const field = document.caretPositionFromPoint(1, row)!;
    const thrown = (() => {
      try {
        return (document.caretPositionFromPoint as (x: number) => unknown)(1);
      } catch (error) {
        return (error as Error).name;
      }
    })();
    return {
      isText: position.offsetNode === text && caret.startContainer === text,
      offsets: [position.offset, caret.startOffset, caret.endOffset],
      rect: [rect.x - place.x, rect.y - place.y, rect.width, rect.height - place.height],
      isCaretPosition: position instanceof CaretPosition,
      canvas: [(canvas.offsetNode as Element).id, canvas.offset],
      field: [(field.offsetNode as Element).id, field.offset],
      fieldRange: document.caretRangeFromPoint(40, row)!.startOffset,
      outside: document.caretPositionFromPoint(-5, 5),
      thrown,
    };
  });
  expect(found).toEqual({
    isText: true,
    offsets: [2, 2, 2],
    rect: [0, 0, 0, 0],
    isCaretPosition: true,
    canvas: ["k", 0],
    field: ["i", 0],
    fieldRange: 0,
    outside: null,
    thrown: "TypeError",
  });
});

test("a caret position names no node of a shadow tree that was not asked for", async ({ page }) => {
  await setContent(page, `${STYLE}<div id="box">a<div id="host"></div>b</div>`);
  const found = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<span>hello</span>";
    const { x, y } = root.firstElementChild!.getBoundingClientRect();
    const outer = document.caretPositionFromPoint(x + 26, y + 10)!;
    const inner = document.caretPositionFromPoint(x + 26, y + 10, { shadowRoots: [root] })!;
    const box = document.getElementById("box");
    return [
      outer.offsetNode === box && outer.offset,
      inner.offsetNode === root.firstElementChild!.firstChild && inner.offset,
    ];
  });
  expect(found).toEqual([1, 2]);
});
