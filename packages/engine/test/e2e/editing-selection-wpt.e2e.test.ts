// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

async function dispatchKey(
  session: CDPSession,
  key: string,
  code: string,
  vk: number,
  modifiers = 0,
): Promise<void> {
  await session.send("Input.dispatchKeyEvent", {
    type: "rawKeyDown",
    key,
    code,
    windowsVirtualKeyCode: vk,
    modifiers,
  });
  await session.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key,
    code,
    windowsVirtualKeyCode: vk,
    modifiers,
  });
}

test("iframe Selection identity, constructor, and document.open()", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(async () => {
    const iframe = document.createElement("iframe");
    const loaded = new Promise<void>((resolve) => {
      iframe.onload = () => resolve();
    });
    document.body.appendChild(iframe);
    await loaded;

    const cw = iframe.contentWindow as Window & { Selection: typeof Selection };
    const cd = iframe.contentDocument!;
    const winSel = cw.getSelection()!;
    const docSel = cd.getSelection()!;

    const initial = {
      hasSelectionCtor: "Selection" in cw,
      winInstanceOf: winSel instanceof cw.Selection,
      docInstanceOf: docSel instanceof cw.Selection,
      sameWinAndDoc: winSel === docSel,
      distinctFromTop: winSel !== window.getSelection(),
      detachedIsNull: cd.implementation.createHTMLDocument("").getSelection() === null,
      initialRangeCount: winSel.rangeCount,
    };

    cd.body.appendChild(cd.createTextNode("foo"));
    const range = cd.createRange();
    range.selectNodeContents(cd.body);
    winSel.addRange(range);
    const addedRangeCount = winSel.rangeCount;

    cd.open();
    const afterOpen = {
      sameSelection: cw.getSelection() === winSel,
      rangeCount: cw.getSelection()!.rangeCount,
    };
    document.body.removeChild(iframe);
    return { initial, addedRangeCount, afterOpen };
  });

  expect(result).toEqual({
    initial: {
      hasSelectionCtor: true,
      winInstanceOf: true,
      docInstanceOf: true,
      sameWinAndDoc: true,
      distinctFromTop: true,
      detachedIsNull: true,
      initialRangeCount: 0,
    },
    addedRangeCount: 1,
    afterOpen: {
      sameSelection: true,
      rangeCount: 1,
    },
  });
});

test("shadow DOM removal keeps shadow Range and rescopes composed ranges", async ({ page }) => {
  await setContent(page, '<div id="container"></div>');

  const result = await page.evaluate(() => {
    const container = document.getElementById("container")!;
    const sel = getSelection()!;

    const checkShadowRemoval = (mode: ShadowRootMode, op: string) => {
      container.innerHTML = "";
      const host = document.createElement("div");
      const root = host.attachShadow({ mode });
      root.innerHTML = '<div id="in-shadow">ABC</div>';
      const wrapper = document.createElement("div");
      if (op === "wrapper") {
        wrapper.appendChild(host);
        container.appendChild(wrapper);
      } else {
        container.appendChild(host);
      }
      const text = root.firstChild!.firstChild!;
      sel.collapse(text, 2);
      const range = sel.getRangeAt(0);
      if (op === "host") host.remove();
      else if (op === "wrapper") wrapper.remove();
      else if (op === "replaceWith") host.replaceWith(host);
      else container.replaceChild(host, host);
      return {
        sameContainer: range.startContainer === text,
        startOffset: range.startOffset,
        rangeCount: sel.rangeCount,
      };
    };

    const removals = {
      openHost: checkShadowRemoval("open", "host"),
      closedWrapper: checkShadowRemoval("closed", "wrapper"),
      openReplaceWith: checkShadowRemoval("open", "replaceWith"),
      closedReplaceChild: checkShadowRemoval("closed", "replaceChild"),
    };

    container.innerHTML = 'a<div id="host"></div>b';
    const host = container.querySelector("#host")!;
    const shadowRoot = host.attachShadow({ mode: "open" });
    shadowRoot.innerHTML = "hello, world";
    sel.setBaseAndExtent(shadowRoot.firstChild!, 7, container, 2);
    shadowRoot.innerHTML = "";
    const composedAfterInnerHtml = (
      sel as Selection & {
        getComposedRanges(opts?: { shadowRoots?: ShadowRoot[] }): StaticRange[];
      }
    ).getComposedRanges({ shadowRoots: [shadowRoot] })[0];

    shadowRoot.innerHTML = "hello, world";
    sel.setBaseAndExtent(shadowRoot.firstChild!, 7, container, 2);
    shadowRoot.textContent = "";
    const composedAfterTextContent = (
      sel as Selection & {
        getComposedRanges(opts?: { shadowRoots?: ShadowRoot[] }): StaticRange[];
      }
    ).getComposedRanges({ shadowRoots: [shadowRoot] })[0];

    if (!composedAfterInnerHtml || !composedAfterTextContent) {
      throw new Error("missing composed range");
    }

    return {
      removals,
      innerHtmlStartIsRoot: composedAfterInnerHtml.startContainer === shadowRoot,
      innerHtmlOffsets: [
        composedAfterInnerHtml.startOffset,
        composedAfterInnerHtml.endContainer === container,
        composedAfterInnerHtml.endOffset,
      ],
      textContentStartIsRoot: composedAfterTextContent.startContainer === shadowRoot,
      textContentOffsets: [
        composedAfterTextContent.startOffset,
        composedAfterTextContent.endContainer === container,
        composedAfterTextContent.endOffset,
      ],
    };
  });

  expect(result).toEqual({
    removals: {
      openHost: { sameContainer: true, startOffset: 2, rangeCount: 0 },
      closedWrapper: { sameContainer: true, startOffset: 2, rangeCount: 0 },
      openReplaceWith: { sameContainer: true, startOffset: 2, rangeCount: 0 },
      closedReplaceChild: { sameContainer: true, startOffset: 2, rangeCount: 0 },
    },
    innerHtmlStartIsRoot: true,
    innerHtmlOffsets: [0, true, 2],
    textContentStartIsRoot: true,
    textContentOffsets: [0, true, 2],
  });
});

test("Selection.modify handles spaces, non-editable spans, lines, and words", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <div id="ws" contenteditable>abc  <span>def</span></div>
      <div id="ne" contenteditable> <span contenteditable="false">non-editable</span>editable<span contenteditable="false">non-editable</span> </div>
      <div id="flex" style="display:flex;flex-direction:column;font-family:monospace">
        <p id="one">One</p><p id="two">Two</p><p id="three">Three</p>
      </div>
      <div id="kr" contenteditable>희진DJ</div>
      <div id="sym" contenteditable>~&gt;&gt;&gt;&gt;&gt;p+++</div>
      <div>Prefix: <span id="inlinehost" contenteditable>Editable</span>: Suffix</div>
      <div id="paras" contenteditable>
        <p>P1</p>
        <p>Line 1 <span contenteditable="false">No</span> <span id="pend">End</span></p>
      </div>
    </body></html>`,
  );

  const result = await page.evaluate(() => {
    const sel = getSelection()!;

    // 1. Collapsed whitespace across inline boundary.
    const ws = document.getElementById("ws")!;
    const wsFirst = ws.firstChild!;
    const wsSpanText = ws.querySelector("span")!.firstChild!;
    sel.collapse(wsFirst, 3);
    sel.modify("move", "forward", "character");
    const wsRight1 = [sel.focusNode === wsFirst, sel.focusOffset];
    sel.modify("move", "forward", "character");
    const wsRight2 = [sel.focusNode === wsSpanText, sel.focusOffset];
    sel.collapse(wsSpanText, 0);
    sel.modify("move", "backward", "character");
    const wsLeft1 = [sel.focusNode === wsFirst, sel.focusOffset];

    // 2. Non-editable inline islands.
    const ne = document.getElementById("ne")!;
    const neLead = ne.childNodes[0]!;
    const neMid = ne.childNodes[2]!;
    const neTrail = ne.childNodes[4]!;
    sel.collapse(neLead, 1);
    sel.modify("move", "forward", "character");
    const neFwdStart = [sel.focusNode === ne, sel.focusOffset];
    sel.collapse(neMid, 8);
    sel.modify("move", "forward", "character");
    const neFwdEnd = [sel.focusNode === ne, sel.focusOffset];
    sel.collapse(neMid, 0);
    sel.modify("move", "backward", "character");
    const neBackStart = [sel.focusNode === ne, sel.focusOffset];
    sel.collapse(neTrail, 0);
    sel.modify("move", "backward", "character");
    const neBackEnd = [sel.focusNode === ne, sel.focusOffset];

    // 3. Column-preserving line extension.
    const one = document.getElementById("one")!.firstChild!;
    const two = document.getElementById("two")!.firstChild!;
    const three = document.getElementById("three")!.firstChild!;
    sel.collapse(one, 2);
    sel.modify("extend", "forward", "line");
    const line1 = [sel.focusNode === two, sel.focusOffset];
    sel.modify("extend", "forward", "line");
    const line2 = [sel.focusNode === three, sel.focusOffset];
    const lineText = sel.toString().replaceAll("\r\n", "\n");

    // 4. Korean/Latin and symbol word boundaries.
    const krText = document.getElementById("kr")!.firstChild!;
    sel.collapse(krText, 0);
    sel.modify("move", "forward", "word");
    const krFwd = sel.focusOffset;
    sel.collapse(krText, 4);
    sel.modify("move", "backward", "word");
    const krBack = sel.focusOffset;

    const symText = document.getElementById("sym")!.firstChild!;
    sel.collapse(symText, 6);
    sel.modify("move", "backward", "word");
    const symBack = sel.focusOffset;
    sel.collapse(symText, 7);
    sel.modify("move", "forward", "word");
    const symFwd = sel.focusOffset;

    // 5. Inline editing host after preceding space stays clamped inside host.
    const inlineHostText = document.getElementById("inlinehost")!.firstChild!;
    sel.collapse(inlineHostText, 1);
    sel.modify("move", "backward", "lineboundary");
    const inlineHostBack = [sel.focusNode === inlineHostText, sel.focusOffset];

    // 6. Backward paragraph move across collapsed inter-block whitespace.
    const pendText = document.getElementById("pend")!.firstChild!;
    sel.collapse(pendText, 3);
    sel.modify("move", "backward", "paragraph");
    const paraBack = [sel.anchorNode?.nodeValue ?? "", sel.anchorOffset];

    return {
      wsRight1,
      wsRight2,
      wsLeft1,
      neFwdStart,
      neFwdEnd,
      neBackStart,
      neBackEnd,
      line1,
      line2,
      lineText,
      krFwd,
      krBack,
      symBack,
      symFwd,
      inlineHostBack,
      paraBack,
    };
  });

  expect(result).toEqual({
    wsRight1: [true, 4],
    wsRight2: [true, 1],
    wsLeft1: [true, 3],
    neFwdStart: [true, 2],
    neFwdEnd: [true, 4],
    neBackStart: [true, 1],
    neBackEnd: [true, 3],
    line1: [true, 2],
    line2: [true, 2],
    lineText: "e\n\nTwo\n\nTh",
    krFwd: 2,
    krBack: 2,
    symBack: 0,
    symFwd: 10,
    inlineHostBack: [true, 0],
    paraBack: ["P1", 2],
  });
});

test("keyboard nav, selectstart, and backspace selectionchange", async ({ page, cdpSession }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <textarea id="ta">DJ희진</textarea>
      <input id="inp" value="hello">
      <div id="ce" contenteditable>abc</div>
    </body></html>`,
  );

  // Ctrl modifier bit in CDP Input.dispatchKeyEvent is 2.
  const CTRL = 2;
  const SHIFT = 8;

  await page.evaluate(() => {
    const ta = document.getElementById("ta") as HTMLTextAreaElement;
    ta.focus();
    ta.setSelectionRange(0, 0);
  });
  await dispatchKey(cdpSession, "ArrowRight", "ArrowRight", 39, CTRL);
  const taFwd = await page.evaluate(
    () => (document.getElementById("ta") as HTMLTextAreaElement).selectionStart,
  );
  await page.evaluate(() => {
    const ta = document.getElementById("ta") as HTMLTextAreaElement;
    ta.setSelectionRange(4, 4);
  });
  await dispatchKey(cdpSession, "ArrowLeft", "ArrowLeft", 37, CTRL);
  const taBack = await page.evaluate(
    () => (document.getElementById("ta") as HTMLTextAreaElement).selectionStart,
  );

  await page.evaluate(() => {
    const inp = document.getElementById("inp") as HTMLInputElement;
    inp.focus();
    inp.setSelectionRange(5, 5);
    inp.dataset.selEvents = "0";
    inp.addEventListener("selectionchange", () => {
      inp.dataset.selEvents = String(Number(inp.dataset.selEvents ?? "0") + 1);
    });
  });
  await new Promise((r) => setTimeout(r, 30));
  await page.evaluate(() => {
    const inp = document.getElementById("inp") as HTMLInputElement;
    inp.dataset.selEvents = "0";
  });
  await dispatchKey(cdpSession, "Backspace", "Backspace", 8);
  await new Promise((r) => setTimeout(r, 30));
  const inpAfterBs = await page.evaluate(() => {
    const inp = document.getElementById("inp") as HTMLInputElement;
    return {
      value: inp.value,
      start: inp.selectionStart,
      events: Number(inp.dataset.selEvents ?? "0"),
    };
  });

  // selectstart fires on Shift+key extension from collapsed caret and respects preventDefault.
  await page.evaluate(() => {
    const ce = document.getElementById("ce")!;
    ce.focus();
    ce.dataset.selectStarts = "0";
    ce.dataset.cancelSelectStart = "0";
    document.addEventListener("selectstart", (ev) => {
      ce.dataset.selectStarts = String(Number(ce.dataset.selectStarts ?? "0") + 1);
      if (ce.dataset.cancelSelectStart === "1") ev.preventDefault();
    });
    getSelection()!.collapse(ce, 0);
  });
  await dispatchKey(cdpSession, "Home", "Home", 36, SHIFT);
  const shiftHomeAtStart = await page.evaluate(() => ({
    collapsed: getSelection()!.isCollapsed,
    starts: Number(document.getElementById("ce")!.dataset.selectStarts ?? "0"),
  }));

  await page.evaluate(() => {
    const ce = document.getElementById("ce")!;
    ce.dataset.selectStarts = "0";
    ce.dataset.cancelSelectStart = "1";
    getSelection()!.collapse(ce.firstChild!, 1);
  });
  await dispatchKey(cdpSession, "ArrowRight", "ArrowRight", 39, SHIFT);
  const shiftRightCanceled = await page.evaluate(() => ({
    collapsed: getSelection()!.isCollapsed,
    starts: Number(document.getElementById("ce")!.dataset.selectStarts ?? "0"),
  }));

  await page.evaluate(() => {
    const ce = document.getElementById("ce")!;
    ce.dataset.selectStarts = "0";
    ce.dataset.cancelSelectStart = "0";
    ce.dataset.docSelEvents = "0";
    getSelection()!.collapse(ce.firstChild!, 0);
    document.addEventListener("selectionchange", () => {
      ce.dataset.docSelEvents = String(Number(ce.dataset.docSelEvents ?? "0") + 1);
    });
  });
  await new Promise((r) => setTimeout(r, 30));
  await page.evaluate(() => {
    document.getElementById("ce")!.dataset.docSelEvents = "0";
  });
  await dispatchKey(cdpSession, "End", "End", 35);
  await dispatchKey(cdpSession, "ArrowLeft", "ArrowLeft", 37, SHIFT);
  const shiftLeftFired = await page.evaluate(() => ({
    collapsed: getSelection()!.isCollapsed,
    starts: Number(document.getElementById("ce")!.dataset.selectStarts ?? "0"),
  }));
  await dispatchKey(cdpSession, "Backspace", "Backspace", 8);
  await new Promise((r) => setTimeout(r, 30));
  const ceAfterBs = await page.evaluate(() => {
    const ce = document.getElementById("ce")!;
    return {
      text: ce.textContent,
      docEvents: Number(ce.dataset.docSelEvents ?? "0"),
    };
  });

  expect(taFwd).toBe(2);
  expect(taBack).toBe(2);
  expect(inpAfterBs).toEqual({ value: "hell", start: 4, events: 1 });
  expect(shiftHomeAtStart).toEqual({ collapsed: true, starts: 0 });
  expect(shiftRightCanceled).toEqual({ collapsed: true, starts: 1 });
  expect(shiftLeftFired).toEqual({ collapsed: false, starts: 1 });
  expect(ceAfterBs.text).toBe("ab");
  expect(ceAfterBs.docEvents).toBeGreaterThanOrEqual(1);
});

test("execCommand supports text controls and dispatches InputEvent", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><html><body>
      <input id="inp" type="text">
      <textarea id="ta"></textarea>
      <div id="host"></div>
      <div id="ed" contenteditable>foo<b>bar</b>baz</div>
    </body></html>`,
  );

  const result = await page.evaluate(async () => {
    const inp = document.getElementById("inp") as HTMLInputElement;
    const ta = document.getElementById("ta") as HTMLTextAreaElement;

    const events: Array<{ type: string; inputType?: string; targetId: string }> = [];
    let beforeinputCount = 0;
    window.addEventListener("beforeinput", () => beforeinputCount++, { capture: true });
    window.addEventListener(
      "input",
      (e) => {
        const ie = e as InputEvent;
        events.push({
          type: ie.type,
          inputType: ie.inputType,
          targetId: (ie.target as Element)?.id ?? "",
        });
      },
      { capture: true },
    );

    inp.value = "abc";
    inp.focus();
    inp.setSelectionRange(1, 2);
    const boldEnabled = document.queryCommandEnabled("bold");
    const boldRes = document.execCommand("bold");
    const delRes = document.execCommand("delete");
    const afterDel = [inp.value, inp.selectionStart, inp.selectionEnd];
    const undoRes = document.execCommand("undo");
    const afterUndo = [inp.value, inp.selectionStart, inp.selectionEnd];
    const redoRes = document.execCommand("redo");
    const afterRedo = [inp.value, inp.selectionStart, inp.selectionEnd];
    const insHtmlRes = document.execCommand("insertHTML", false, "<b>xy</b>");
    const afterInsHtml = [inp.value, inp.selectionStart, inp.selectionEnd];
    const copyRes = document.execCommand("selectAll") && document.execCommand("copy");
    const paraOnInput = document.execCommand("insertParagraph");

    ta.value = "ab";
    ta.focus();
    ta.setSelectionRange(1, 1);
    const paraOnTa = document.execCommand("insertParagraph");
    const taAfterPara = [ta.value, ta.selectionStart, ta.selectionEnd];
    const pasteOnTa = document.execCommand("paste");
    const taAfterPaste = ta.value;

    // Shadow-tree text control selectionchange redirected to document.
    const host = document.getElementById("host")!;
    const sr = host.attachShadow({ mode: "open" });
    sr.innerHTML = '<input id="shinp" value="foo">';
    const shinp = sr.getElementById("shinp") as HTMLInputElement;
    shinp.focus();
    shinp.setSelectionRange(0, 0);
    await new Promise((r) => setTimeout(r, 30));
    let docSelChanges = 0;
    document.addEventListener("selectionchange", () => docSelChanges++);
    document.execCommand("selectAll");
    await new Promise((r) => setTimeout(r, 30));
    const afterShadowSelectAll = docSelChanges;
    document.execCommand("delete");
    await new Promise((r) => setTimeout(r, 30));
    const afterShadowDelete = docSelChanges;
    document.execCommand("insertText", false, "bar");
    await new Promise((r) => setTimeout(r, 30));
    const afterShadowInsert = docSelChanges;
    const shadowVal = shinp.value;

    // Direct execCommand on contenteditable dispatches trusted bubbling InputEvent.
    shinp.blur();
    const ed = document.getElementById("ed")!;
    const range = document.createRange();
    range.selectNodeContents(ed.querySelector("b")!);
    getSelection()!.removeAllRanges();
    getSelection()!.addRange(range);
    type CeInputInfo = {
      bubbles: boolean;
      cancelable: boolean;
      trusted: boolean;
      isInput: boolean;
    };
    let ceInput: CeInputInfo | null = null;
    ed.addEventListener("input", (e) => {
      ceInput = {
        bubbles: e.bubbles,
        cancelable: e.cancelable,
        trusted: e.isTrusted,
        isInput: Object.getPrototypeOf(e) === InputEvent.prototype,
      };
    });
    const ceBold = document.execCommand("italic");

    return {
      beforeinputCount,
      boldEnabled,
      boldRes,
      delRes,
      afterDel,
      undoRes,
      afterUndo,
      redoRes,
      afterRedo,
      insHtmlRes,
      afterInsHtml,
      copyRes,
      paraOnInput,
      paraOnTa,
      taAfterPara,
      pasteOnTa,
      taAfterPaste,
      afterShadowSelectAll,
      afterShadowDelete,
      afterShadowInsert,
      shadowVal,
      ceBold,
      ceInput,
      inputTypes: events.map((e) => `${e.targetId}:${e.inputType}`),
    };
  });

  expect(result).toEqual({
    beforeinputCount: 0,
    boldEnabled: false,
    boldRes: false,
    delRes: true,
    afterDel: ["ac", 1, 1],
    undoRes: true,
    afterUndo: ["abc", 1, 2],
    redoRes: true,
    afterRedo: ["ac", 1, 1],
    insHtmlRes: true,
    afterInsHtml: ["axyc", 3, 3],
    copyRes: true,
    paraOnInput: false,
    paraOnTa: true,
    taAfterPara: ["a\nb", 2, 2],
    pasteOnTa: true,
    taAfterPaste: "a\naxycb",
    afterShadowSelectAll: 1,
    afterShadowDelete: 2,
    afterShadowInsert: 3,
    shadowVal: "bar",
    ceBold: true,
    ceInput: { bubbles: true, cancelable: false, trusted: true, isInput: true },
    inputTypes: [
      "inp:deleteContentBackward",
      "inp:historyUndo",
      "inp:historyRedo",
      "inp:insertText",
      "ta:insertParagraph",
      "ta:insertFromPaste",
      "host:deleteContentBackward",
      "host:insertText",
      "ed:",
    ],
  });
});
