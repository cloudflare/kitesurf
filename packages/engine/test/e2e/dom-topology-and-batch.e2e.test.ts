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
    for (let i = 0; i < rows.length; i++) rows[i]!.textContent = `row-${i}`;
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

test("hardens topology exports, template cycle checks, prototype overrides, and Boa fast-path reads", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <div id="keep-global"></div>
      <div id="stage">
        <span id="drop-global">one</span>
        <span id="kept-wrapper">two</span>
      </div>
      <div id="list"><p>a</p><p>b</p><p>c</p></div>
    </body></html>`,
  );

  const result = await page.evaluate(() => {
    // domDebug must not expose linear-memory topology views to page code.
    const internals = Reflect.get(globalThis, Symbol.for("kitesurf.internals")) as
      | Record<string, unknown>
      | undefined;
    const domDebug = internals?.domDebug as Record<string, unknown> | undefined;
    const exposedViews = {
      header: typeof domDebug?.topologyHeader,
      dir: typeof domDebug?.topologyDir,
      view: typeof domDebug?.topologyView,
    };

    // Fresh batched <template> must still enforce host-including ancestor cycle checks.
    const t = document.createElement("template");
    const p = document.createElement("p");
    t.content.appendChild(p);
    let templateCycleErr = "";
    try {
      p.appendChild(t);
    } catch (err) {
      templateCycleErr = err instanceof Error ? err.name : String(err);
    }

    // Overriding String.prototype.charCodeAt must not hijack or corrupt batched encoding.
    const origCharCodeAt = String.prototype.charCodeAt;
    let charCodeHookCalls = 0;
    const probe = document.createElement("div");
    document.body.appendChild(probe);
    String.prototype.charCodeAt = function (idx: number) {
      charCodeHookCalls++;
      return origCharCodeAt.call(this, idx);
    };
    try {
      probe.setAttribute("data-safe", "ok-value");
    } finally {
      String.prototype.charCodeAt = origCharCodeAt;
    }
    const probeAttr = probe.getAttribute("data-safe");

    // Cached Boa fast-path method closure must see batched writes performed after capture.
    const cachedGetAttr = probe.getAttribute;
    probe.setAttribute("data-after", "fresh");
    const cachedAttrRead = cachedGetAttr.call(probe, "data-after");

    // textContent clears removed named globals while preserving unrelated ones and wrapped nodes.
    const stage = document.getElementById("stage")!;
    const keptWrapper = document.getElementById("kept-wrapper")!;
    stage.textContent = "replaced";
    const dropGlobalAfter = "drop-global" in window;
    const keepGlobalAfter = "keep-global" in window;
    const keptStillDetached = keptWrapper.parentNode === null && keptWrapper.textContent === "two";

    // Parsed removeChild loop works accurately with non-flushing pending parent reads.
    const list = document.getElementById("list")!;
    const items = Array.from(list.children);
    for (const item of items) list.removeChild(item);
    const listAfterCount = list.childNodes.length;
    let secondRemoveErr = "";
    try {
      list.removeChild(items[0]!);
    } catch (err) {
      secondRemoveErr = err instanceof Error ? err.name : String(err);
    }

    return {
      exposedViews,
      templateCycleErr,
      charCodeHookCalls,
      probeAttr,
      cachedAttrRead,
      dropGlobalAfter,
      keepGlobalAfter,
      keptStillDetached,
      listAfterCount,
      secondRemoveErr,
    };
  });

  expect(result).toEqual({
    exposedViews: { header: "undefined", dir: "undefined", view: "undefined" },
    templateCycleErr: "HierarchyRequestError",
    charCodeHookCalls: 0,
    probeAttr: "ok-value",
    cachedAttrRead: "fresh",
    dropGlobalAfter: false,
    keepGlobalAfter: true,
    keptStillDetached: true,
    listAfterCount: 0,
    secondRemoveErr: "NotFoundError",
  });
});

test("pending created IDs do not shadow higher Rust-minted nodes from innerHTML or cloneNode", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><html><body><ul id="list"></ul></body></html>`);

  const result = await page.evaluate(() => {
    const list = document.getElementById("list")!;
    // Reserve the first external-ID chunk so Rust's next_external jumps past it.
    const firstBatchNode = document.createElement("div");
    // innerHTML flushes firstBatchNode and mints <li> nodes above the reserved chunk.
    list.innerHTML = `<li id="a">one</li><li id="b">two</li>`;
    const liA = list.firstElementChild!;
    const liB = list.lastElementChild!;
    const cloned = liB.cloneNode(true) as HTMLElement;
    list.appendChild(cloned);

    // Trigger a read so cloned is flushed into the topology table, then create a new
    // batched node whose ID comes from the earlier reserved chunk (lower than liA/liB/cloned).
    const countBefore = list.children.length;
    const pending = document.createElement("span");

    const parentMatches = liA.parentNode === list;
    const containsLiA = list.contains(liA);
    const connectedLiA = liA.isConnected;
    const clonedParentMatches = cloned.parentNode === list;
    const pendingParentNull = pending.parentNode === null;
    const removed = list.removeChild(liA);
    const removedOk = removed === liA && liA.parentNode === null && !liA.isConnected;

    // Also roll over the 256-ID chunk in a single batch and confirm liB stays attached.
    const parent = document.createElement("div");
    for (let i = 0; i < 270; i++) {
      const item = document.createElement("i");
      item.textContent = String(i);
      parent.appendChild(item);
    }
    const liBStillAttached = liB.parentNode === list && liB.isConnected;
    list.appendChild(parent);

    return {
      firstTag: firstBatchNode.tagName,
      countBefore,
      parentMatches,
      containsLiA,
      connectedLiA,
      clonedParentMatches,
      pendingParentNull,
      removedOk,
      liBStillAttached,
      rolledChildren: parent.children.length,
    };
  });

  expect(result).toEqual({
    firstTag: "DIV",
    countBefore: 3,
    parentMatches: true,
    containsLiA: true,
    connectedLiA: true,
    clonedParentMatches: true,
    pendingParentNull: true,
    removedOk: true,
    liBStillAttached: true,
    rolledChildren: 270,
  });
});
