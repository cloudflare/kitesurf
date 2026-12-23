// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("outerHTML parses table and select fragments in the parent element context", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <table id="tbl">
        <caption id="cap">Old</caption>
        <colgroup id="cg"><col id="c1"></colgroup>
        <tbody id="tb"><tr id="r1"><td id="d1">1</td></tr></tbody>
      </table>
      <select id="sel"><option id="o1" value="1">A</option></select>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const td = document.getElementById("d1")!;
    td.outerHTML = '<td class="k">9</td>';
    const trAfterTd = document.getElementById("r1")!;
    const tdResult = {
      childCount: trAfterTd.children.length,
      tag: trAfterTd.firstElementChild?.tagName,
      cls: trAfterTd.firstElementChild?.className,
      text: trAfterTd.firstElementChild?.textContent,
    };

    const tr = document.getElementById("r1")!;
    tr.outerHTML = '<tr class="row"><td>2</td><td>3</td></tr>';
    const tbAfterTr = document.getElementById("tb")!;
    const newRow = tbAfterTr.firstElementChild!;
    const trResult = {
      rowCount: tbAfterTr.children.length,
      tag: newRow.tagName,
      cls: newRow.className,
      cells: Array.from(newRow.children).map((cell) => [cell.tagName, cell.textContent]),
    };

    const caption = document.getElementById("cap")!;
    caption.outerHTML = '<caption class="new-cap">Updated</caption>';
    const capEl = document.querySelector("#tbl > caption")!;

    const col = document.getElementById("c1")!;
    col.outerHTML = '<col class="wide" span="2">';
    const colEl = document.querySelector("#cg > col")!;

    const option = document.getElementById("o1")!;
    option.outerHTML = '<option value="2">B</option>';
    const sel = document.getElementById("sel") as HTMLSelectElement;
    const newOpt = sel.firstElementChild as HTMLOptionElement;
    const optResult = {
      count: sel.children.length,
      tag: newOpt.tagName,
      value: newOpt.value,
      text: newOpt.textContent,
    };

    newOpt.outerHTML = '<optgroup label="G"><option value="3">C</option></optgroup>';
    const optgroup = sel.firstElementChild!;

    return {
      tdResult,
      trResult,
      caption: [capEl.tagName, capEl.className, capEl.textContent],
      col: [colEl.tagName, colEl.className, colEl.getAttribute("span")],
      optResult,
      optgroup: [
        optgroup.tagName,
        optgroup.getAttribute("label"),
        optgroup.firstElementChild?.tagName,
        optgroup.firstElementChild?.textContent,
      ],
    };
  });

  expect(result).toEqual({
    tdResult: { childCount: 1, tag: "TD", cls: "k", text: "9" },
    trResult: {
      rowCount: 1,
      tag: "TR",
      cls: "row",
      cells: [
        ["TD", "2"],
        ["TD", "3"],
      ],
    },
    caption: ["CAPTION", "new-cap", "Updated"],
    col: ["COL", "wide", "2"],
    optResult: { count: 1, tag: "OPTION", value: "2", text: "B" },
    optgroup: ["OPTGROUP", "G", "OPTION", "C"],
  });
});

test("outerHTML handles regular, DocumentFragment, foreign, and custom-element parents", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <div id="box"><span id="s1">old</span></div>
      <svg id="sv"><rect id="r1" width="4" height="4"></rect></svg>
      <math id="m1"><mi id="mi1">x</mi></math>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const s1 = document.getElementById("s1")!;
    s1.outerHTML = '<em class="hi">new</em><i>two</i>';
    const box = document.getElementById("box")!;
    const regular = Array.from(box.children).map((el) => [
      el.tagName,
      el.className,
      el.textContent,
    ]);

    const frag = document.createDocumentFragment();
    const fragChild = document.createElement("div");
    fragChild.textContent = "before";
    frag.appendChild(fragChild);
    fragChild.outerHTML = '<span class="f">after</span><b>!</b>';
    const fragmentNodes = Array.from(frag.childNodes).map((n) => [n.nodeName, n.textContent]);

    const rect = document.getElementById("r1")!;
    rect.outerHTML = '<circle cx="5" cy="5" r="4"></circle>';
    const svgChild = document.getElementById("sv")!.firstElementChild!;

    const mi = document.getElementById("mi1")!;
    mi.outerHTML = "<mn>42</mn>";
    const mathChild = document.getElementById("m1")!.firstElementChild!;

    let constructed = 0;
    customElements.define(
      "x-outer-host",
      class extends HTMLElement {
        constructor() {
          super();
          constructed++;
        }
      },
    );
    const host = document.createElement("x-outer-host");
    const inner = document.createElement("span");
    host.appendChild(inner);
    document.body.appendChild(host);
    const beforeSet = constructed;
    inner.outerHTML = "<strong>replaced</strong>";

    return {
      regular,
      fragmentNodes,
      svg: [svgChild.namespaceURI, svgChild.localName, svgChild.getAttribute("r")],
      math: [mathChild.namespaceURI, mathChild.localName, mathChild.textContent],
      customHost: [beforeSet, constructed, host.firstElementChild?.tagName],
    };
  });

  expect(result).toEqual({
    regular: [
      ["EM", "hi", "new"],
      ["I", "", "two"],
    ],
    fragmentNodes: [
      ["SPAN", "after"],
      ["B", "!"],
    ],
    svg: ["http://www.w3.org/2000/svg", "circle", "4"],
    math: ["http://www.w3.org/1998/Math/MathML", "mn", "42"],
    customHost: [1, 1, "STRONG"],
  });
});
