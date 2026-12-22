// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = `<!doctype html><style>
  body { margin: 0; font: 20px/30px monospace }
  #row { display: flex } #row > p { width: 200px }
</style>
<p id="a">
      one
      two <b>
      three</b>
      four
    </p>
<p id="b">one <br> two<br></p><p id="c">three</p>
<pre id="d">a  b
  c</pre>
<p id="e">a&nbsp;&nbsp; b</p>
<div id="row"><p id="left">
      left side</p><p id="right">
      right side</p></div>`;

test("a selection gives the text that is rendered", async ({ page }) => {
  await setContent(page, PAGE);
  const texts = await page.evaluate(() => {
    const byId = (id: string) => document.getElementById(id)!;
    const selection = getSelection()!;
    const read = (from: Node, start: number, to: Node, end: number) => {
      selection.setBaseAndExtent(from, start, to, end);
      return selection.toString();
    };
    const first = byId("a").firstChild as Text;
    const bold = byId("a").querySelector("b")!.firstChild as Text;
    const inFirst = (start: number, end: number) => read(first, start, first, end);
    return {
      word: inFirst(7, 10),
      wordAndSpace: inFirst(7, 17),
      spaceAndWord: inFirst(10, 20),
      onlySpace: inFirst(10, 17),
      restOfSpaceAndWord: inFirst(11, 20),
      spaceBeforeElement: inFirst(17, first.length),
      indentation: inFirst(0, 10),
      acrossElements: read(first, 18, bold, 10),
      paragraph: read(byId("a"), 0, byId("a"), byId("a").childNodes.length),
      lineBreaks: read(byId("b"), 0, byId("b"), byId("b").childNodes.length),
      breakAtEndOfBlock: read(byId("b"), 0, byId("c"), 1),
      pre: read(byId("d"), 0, byId("d"), 1),
      noBreakSpaces: read(byId("e"), 0, byId("e"), 1),
    };
  });
  expect(texts).toEqual({
    word: "one",
    wordAndSpace: "one ",
    spaceAndWord: " two",
    onlySpace: " ",
    restOfSpaceAndWord: "two",
    spaceBeforeElement: "two ",
    indentation: "one",
    acrossElements: "wo thr",
    paragraph: "one two three four",
    lineBreaks: "one\ntwo\n",
    breakAtEndOfBlock: "one\ntwo\n\nthree",
    pre: "a  b\n  c",
    noBreakSpaces: "a\u00a0\u00a0 b",
  });
});

test("a selection of a whole element gives its text as it is shown", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const read = (html: string, selector: string) =>
    page.evaluate(
      (markup: string, root: string) => {
        document.body.innerHTML = markup;
        const selection = getSelection()!;
        selection.selectAllChildren(document.querySelector(root)!);
        return selection.toString();
      },
      html,
      selector,
    );
  const cells = "<table><tr><td>a<td>b<tr><td>c<td>d</table>";
  expect(await read(cells, "table")).toBe("\na\tb\nc\td\n");
  expect(await read('<p style="text-transform:uppercase">stra\u00dfe</p>', "p")).toBe("STRASSE");
  const capitals = '<p style="text-transform:capitalize">on<b>e two</b> don\'t</p>';
  expect(await read(capitals, "p")).toBe("One Two Don't");
  expect(await read("<p>a</p><p>b</p>", "body")).toBe("a\n\nb");
  expect(await read("<div>a<br></div><div>b</div>", "body")).toBe("a\nb");
  expect(await read("<ul><li>x<li>y</ul>", "ul")).toBe("x\ny");
  const hidden =
    '<div>one <b>two</b><span style="display:none">hid</span> ' +
    '<i style="visibility:hidden">vis</i> <button>btn</button> ' +
    "<input value=val><textarea>ta</textarea></div>";
  expect(await read(hidden, "div")).toBe("one two  btn ");
  const images = "<p>a</p> <img> <p>b</p>";
  expect(await read(images, "body")).toBe("a\n\nb");
  expect(await read("<p>a <img> b</p>", "body")).toBe("a  b");
});

test("only a paragraph has a blank line after it", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const read = (html: string) =>
    page.evaluate((markup: string) => {
      document.body.innerHTML = markup;
      getSelection()!.selectAllChildren(document.body);
      return getSelection()!.toString();
    }, html);
  expect(await read("<h2>a</h2><p>b</p>")).toBe("a\nb");
  expect(await read("<div>a</div><p>b</p><div>c</div>")).toBe("a\nb\n\nc");
  expect(await read("<p>x</p><table><tr><td>a</table><p>y</p>")).toBe("x\n\na\ny");
  const rows = "<table><tr><td>a<td>b<tr><td>c<td>d</table>";
  expect(await read(`<p>x</p>${rows}<p>y</p>`)).toBe("x\n\na\tb\nc\td\ny");
  expect(await read("<div>x</div><table><tr><td>a</table><div>y</div>")).toBe("x\na\ny");
});

test("the ends of a selection can be in text that is not shown", async ({ page }) => {
  const hidden = '<b style="display:none">hidden</b>';
  await setContent(page, `<!doctype html><p>${hidden}one</p><p>two ${hidden}</p><p>six</p>`);
  const text = await page.evaluate(() => {
    const [first, last] = Array.from(document.querySelectorAll("b"), (b) => b.firstChild!);
    if (!first || !last) throw new Error("the page has two hidden texts");
    getSelection()!.setBaseAndExtent(first, 2, last, 3);
    return getSelection()!.toString();
  });
  expect(text).toBe("one\n\ntwo");
});

test("a selection from the middle of a capitalized word keeps its letters", async ({ page }) => {
  await setContent(page, '<p id="p" style="text-transform:capitalize">one two</p>');
  const text = await page.evaluate(() => {
    const node = document.getElementById("p")!.firstChild!;
    getSelection()!.setBaseAndExtent(node, 1, node, 5);
    return getSelection()!.toString();
  });
  expect(text).toBe("ne T");
});

test("a drag selects the letters under the mouse", async ({ page, cdpSession }) => {
  await setContent(page, PAGE);
  const place = (id: string, offset: number) =>
    page.evaluate(
      (name: string, at: number) => {
        const range = document.createRange();
        range.setStart(document.getElementById(name)!.firstChild!, at);
        const rect = range.getBoundingClientRect();
        return { x: rect.x + 2, y: rect.y + rect.height / 2 };
      },
      id,
      offset,
    );
  const drag = async (id: string, from: number, to: number) => {
    const [start, end] = [await place(id, from), await place(id, to)];
    const left = { button: "left", buttons: 1, clickCount: 1 } as const;
    await cdpSession.send("Input.dispatchMouseEvent", { type: "mousePressed", ...left, ...start });
    await cdpSession.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...left, ...end });
    const found = await page.evaluate(() => {
      const selection = getSelection()!;
      const owner = selection.anchorNode?.parentElement?.id;
      return [owner, selection.anchorOffset, selection.focusOffset, selection.toString()];
    });
    const up = { ...left, buttons: 0 };
    await cdpSession.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...up, ...end });
    return found;
  };
  expect(await drag("a", 7, 19)).toEqual(["a", 7, 19, "one tw"]);
  expect(await drag("a", 19, 8)).toEqual(["a", 19, 8, "ne tw"]);
  expect(await drag("left", 8, 13)).toEqual(["left", 8, 13, "eft s"]);
  expect(await drag("right", 8, 14)).toEqual(["right", 8, 14, "ight s"]);
});
