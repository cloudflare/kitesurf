// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("batched DOM writes flush transparently before topology, selector, and style reads", async ({
  page,
}) => {
  await setContent(
    page,
    `<style>input:checked + label { color: rgb(255, 0, 0); }</style><div id="root"></div>`,
  );

  const result = await page.evaluate(() => {
    const root = document.getElementById("root")!;
    const ul = document.createElement("ul");
    ul.setAttribute("class", "list");

    const li1 = document.createElement("li");
    const li2 = document.createElement("li");
    const li3 = document.createElement("li");
    li1.textContent = "one";
    li2.textContent = "two";
    li3.textContent = "three";
    ul.appendChild(li1);
    ul.appendChild(li3);
    ul.insertBefore(li2, li3);

    const comment = document.createComment("marker");
    ul.insertBefore(comment, li2);

    const li2Replacement = document.createElement("li");
    const t = document.createTextNode("TWO");
    li2Replacement.appendChild(t);
    t.data = "TWO-UPDATED";
    ul.replaceChild(li2Replacement, li2);

    const input = document.createElement("input");
    input.setAttribute("type", "checkbox");
    input.checked = true;
    const label = document.createElement("label");
    label.textContent = "done";
    root.appendChild(ul);
    root.appendChild(input);
    root.appendChild(label);

    // Move li3 before li1 (same-parent move inside batch), then remove li1.
    ul.insertBefore(li3, li1);
    ul.removeChild(li1);
    ul.setAttribute("data-temp", "1");
    ul.removeAttribute("data-temp");

    return {
      childCount: ul.childNodes.length,
      elemCount: ul.childElementCount,
      firstTag: ul.firstElementChild?.tagName,
      firstText: ul.firstElementChild?.textContent,
      lastText: ul.lastElementChild?.textContent,
      commentNext: comment.nextElementSibling?.textContent,
      removedParent: li1.parentNode === null,
      hasTemp: ul.hasAttribute("data-temp"),
      cls: ul.getAttribute("class"),
      checkedMatch: root.querySelector("input:checked") === input,
      labelColor: getComputedStyle(label).color,
    };
  });

  expect(result).toEqual({
    childCount: 3,
    elemCount: 2,
    firstTag: "LI",
    firstText: "three",
    lastText: "TWO-UPDATED",
    commentNext: "TWO-UPDATED",
    removedParent: true,
    hasTemp: false,
    cls: "list",
    checkedMatch: true,
    labelColor: "rgb(255, 0, 0)",
  });
});

test("subtree flags propagate across childSeq bumps and outerHTML, and textContent prunes window ids synchronously", async ({
  page,
}) => {
  await setContent(page, `<div id="box"><span id="gone">hi</span></div>`);

  const result = await page.evaluate(() => {
    const hadBefore = "gone" in window;
    const box = document.getElementById("box")!;
    box.textContent = "bye";
    // Pure JS prototype-chain check with no intervening DOM read.
    const hasAfterImmediate = "gone" in window;

    // 1. Stale childSeq before setAttribute("id") on a detached descendant.
    const outer1 = document.createElement("div");
    const inner1 = document.createElement("div");
    outer1.appendChild(inner1);
    // Bump childSeq via an unrelated mutation so inner1._parentIdSeq is stale.
    document.body.appendChild(document.createElement("i"));
    inner1.setAttribute("id", "lateId");
    document.body.appendChild(outer1);
    const hasLateId = "lateId" in window && Reflect.get(window, "lateId") === inner1;

    // 2. Stale childSeq before innerHTML inserting a <script> on a detached descendant.
    const outer2 = document.createElement("div");
    const inner2 = document.createElement("div");
    outer2.appendChild(inner2);
    document.body.appendChild(document.createElement("i"));
    inner2.innerHTML = `<span id="lateParsed"></span>`;
    document.body.appendChild(outer2);
    const hasLateParsed = "lateParsed" in window;

    // 3. outerHTML on a child of a fresh detached element.
    const outer3 = document.createElement("div");
    const placeholder = document.createElement("div");
    outer3.appendChild(placeholder);
    placeholder.outerHTML = `<span id="fromOuterHtml">ok</span>`;
    document.body.appendChild(outer3);
    const hasFromOuterHtml = "fromOuterHtml" in window;

    return {
      hadBefore,
      hasAfterImmediate,
      hasLateId,
      hasLateParsed,
      hasFromOuterHtml,
    };
  });

  expect(result).toEqual({
    hadBefore: true,
    hasAfterImmediate: false,
    hasLateId: true,
    hasLateParsed: true,
    hasFromOuterHtml: true,
  });
});

test("batched radio checkedness inside a ShadowRoot does not panic", async ({ page }) => {
  await setContent(page, `<div id="host"></div>`);

  const result = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const sr = host.attachShadow({ mode: "open" });
    sr.innerHTML =
      `<input type="radio" name="g" value="a" checked>` + `<input type="radio" name="g" value="b">`;
    const inputs = sr.querySelectorAll("input");
    const first = inputs[0] as HTMLInputElement;
    const second = inputs[1] as HTMLInputElement;
    second.checked = true;
    const checked = Array.from(sr.querySelectorAll("input:checked")).map(
      (el) => (el as HTMLInputElement).value,
    );
    return {
      firstChecked: first.checked,
      secondChecked: second.checked,
      checked,
    };
  });

  expect(result).toEqual({
    firstChecked: false,
    secondChecked: true,
    checked: ["b"],
  });
});

test("style.textContent = '' clears CSSOM insertRule mirror and same-batch empty-set-clear works", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="target">x</div><div id="empty"></div><p class="row">a</p><p class="row">b</p>`,
  );

  const result = await page.evaluate(() => {
    const target = document.getElementById("target")!;
    const style = document.createElement("style");
    document.head.appendChild(style);
    style.sheet!.insertRule("#target { color: rgb(0, 128, 0); }", 0);
    const colorBefore = getComputedStyle(target).color;
    style.textContent = "";
    const colorAfter = getComputedStyle(target).color;
    const styleChildrenAfter = style.childNodes.length;

    // Parsed empty element: set non-empty then clear within the same batch.
    const empty = document.getElementById("empty")!;
    empty.textContent = "transient";
    empty.textContent = "";
    const emptyTextAfter = empty.textContent;

    // Multi-element textContent loop with an installed named global on window.
    const rows = document.querySelectorAll(".row");
    for (let i = 0; i < rows.length; i++) rows[i].textContent = `row-${i}`;
    const rowTexts = Array.from(rows).map((r) => r.textContent);

    return {
      colorBefore,
      colorAfter,
      styleChildrenAfter,
      emptyTextAfter,
      rowTexts,
    };
  });

  expect(result).toEqual({
    colorBefore: "rgb(0, 128, 0)",
    colorAfter: "rgb(0, 0, 0)",
    styleChildrenAfter: 0,
    emptyTextAfter: "",
    rowTexts: ["row-0", "row-1"],
  });
});
