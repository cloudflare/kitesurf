// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("appending a DOMParser node moves its subtree out of the parsed document", async ({
  page,
}) => {
  await setContent(page, '<div id="dest"></div>');

  const result = await page.evaluate(() => {
    const parsed = new DOMParser().parseFromString(
      "<p>a<b>bold</b></p><!--note--><i>c</i>text",
      "text/html",
    );
    const source = parsed.body;
    const dest = document.getElementById("dest")!;
    // Bounded so a node that never leaves the parsed document fails the test instead of hanging.
    let moves = 0;
    while (source.firstChild && moves < 10) {
      dest.appendChild(source.firstChild);
      moves++;
    }
    const list = new DOMParser().parseFromString("<ul><li>1</li><li>2</li></ul>", "text/html");
    dest.appendChild(list.querySelector("li")!);
    return {
      moves,
      sourceLeft: source.childNodes.length,
      destHTML: dest.innerHTML,
      listLeft: list.querySelector("ul")!.outerHTML,
    };
  });

  expect(result).toEqual({
    moves: 4,
    sourceLeft: 0,
    destHTML: "<p>a<b>bold</b></p><!--note--><i>c</i>text<li>1</li>",
    listLeft: "<ul><li>2</li></ul>",
  });
});

test("a parsed node placed beside page nodes is an ordinary page node", async ({ page }) => {
  await setContent(page, '<div id="dest"><i>a</i><b id="anchor">b</b></div>');

  const result = await page.evaluate(() => {
    const markup = "<p>stays</p><button>go</button><svg><rect></rect></svg>";
    const parsed = new DOMParser().parseFromString(markup, "text/html");
    const dest = document.getElementById("dest")!;
    const anchor = document.getElementById("anchor")!;
    const button = parsed.querySelector("button")!;
    const label = button.firstChild!;
    Reflect.set(button, "note", "kept");
    anchor.before(button);
    let clicks = 0;
    button.addEventListener("click", () => clicks++);
    button.click();
    anchor.replaceWith(parsed.querySelector("svg")!);
    const svg = dest.lastElementChild!;
    return {
      html: dest.innerHTML,
      left: parsed.body.innerHTML,
      clicks,
      note: Reflect.get(button, "note"),
      same: dest.querySelector("button") === button && button.firstChild === label,
      typed: button instanceof HTMLButtonElement,
      owner: button.ownerDocument === document && label.ownerDocument === document,
      namespaces: [svg.namespaceURI, svg.firstElementChild!.namespaceURI],
    };
  });

  expect(result).toEqual({
    html: "<i>a</i><button>go</button><svg><rect></rect></svg>",
    left: "<p>stays</p>",
    clicks: 1,
    note: "kept",
    same: true,
    typed: true,
    owner: true,
    namespaces: ["http://www.w3.org/2000/svg", "http://www.w3.org/2000/svg"],
  });
});

test("a parsed custom element upgrades in place when insertBefore connects it", async ({
  page,
}) => {
  await setContent(page, '<div id="dest"><i></i></div>');

  const result = await page.evaluate(() => {
    let connected = 0;
    class ParsedWidget extends HTMLElement {
      connectedCallback() {
        connected++;
      }
    }
    customElements.define("parsed-widget", ParsedWidget);
    const parsed = new DOMParser().parseFromString("<parsed-widget></parsed-widget>", "text/html");
    const widget = parsed.querySelector("parsed-widget")!;
    const dest = document.getElementById("dest")!;
    dest.insertBefore(widget, dest.firstChild);
    return [dest.firstChild === widget, widget instanceof ParsedWidget, connected];
  });

  expect(result).toEqual([true, true, 1]);
});

test("a rejected appendChild leaves the parsed document unchanged", async ({ page }) => {
  await setContent(page, '<div id="host"></div>');

  const result = await page.evaluate(() => {
    const parsed = new DOMParser().parseFromString('<div id="a"><p>x</p></div>', "text/html");
    const div = parsed.querySelector("#a")!;
    let leafErr = "";
    try {
      document.createTextNode("t").appendChild(div);
    } catch (e) {
      leafErr = (e as Error).name;
    }
    const leftAfterLeaf = parsed.body.innerHTML;

    let docErr = "";
    try {
      document.appendChild(parsed.documentElement);
    } catch (e) {
      docErr = (e as Error).name;
    }
    return {
      leafErr,
      leftAfterLeaf,
      docErr,
      docStillHasRoot: parsed.documentElement !== null,
      leftAfterDoc: parsed.body?.innerHTML ?? "",
    };
  });

  expect(result).toEqual({
    leafErr: "HierarchyRequestError",
    leftAfterLeaf: '<div id="a"><p>x</p></div>',
    docErr: "HierarchyRequestError",
    docStillHasRoot: true,
    leftAfterDoc: '<div id="a"><p>x</p></div>',
  });
});

test("DOMParser leaf appendChild and insertBefore throw HierarchyRequestError without orphaning", async ({
  page,
}) => {
  const errors: string[] = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") errors.push(msg.text());
  });
  await setContent(page, "<p>host</p>");

  const result = await page.evaluate(() => {
    const doc = new DOMParser().parseFromString("<p>hi</p><!--c--><b>x</b>", "text/html");
    const text = doc.body.firstChild!.firstChild!;
    const comment = doc.body.childNodes[1]!;
    const bold = doc.body.lastChild!;
    const tryOp = (fn: () => void) => {
      try {
        fn();
        return "ok";
      } catch (e) {
        return (e as Error).name;
      }
    };
    const textAppendErr = tryOp(() => text.appendChild(bold));
    const textInsertErr = tryOp(() => text.insertBefore(bold, null));
    const commentAppendErr = tryOp(() => comment.appendChild(bold));
    const parentAfterReject = bold.parentNode === doc.body;
    const foundAfterReject = doc.querySelector("b") === bold;

    // Negative control: appending into a parsed Element still reparents normally.
    const para = doc.body.firstElementChild!;
    para.appendChild(bold);
    return {
      textAppendErr,
      textInsertErr,
      commentAppendErr,
      parentAfterReject,
      foundAfterReject,
      movedHtml: para.outerHTML,
    };
  });

  expect(errors).toEqual([]);
  expect(result).toEqual({
    textAppendErr: "HierarchyRequestError",
    textInsertErr: "HierarchyRequestError",
    commentAppendErr: "HierarchyRequestError",
    parentAfterReject: true,
    foundAfterReject: true,
    movedHtml: "<p>hi<b>x</b></p>",
  });
});
