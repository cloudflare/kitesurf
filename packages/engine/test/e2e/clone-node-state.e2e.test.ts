// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("cloning scripts keeps the already started flag", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <script>window.__runs = { parsed: 0, fresh: 0, ran: 0 };</script>
      <div id="parsed"><span>a</span><script>window.__runs.parsed++</script></div>
      <div id="holder"></div>
    </body>`,
  );
  const runs = await page.evaluate(() => {
    const state: Record<string, number> = Reflect.get(window, "__runs");
    const freshBox = document.createElement("div");
    const fresh = document.createElement("script");
    fresh.textContent = "window.__runs.fresh++";
    freshBox.append(document.createElement("span"), fresh);
    const ranBox = document.createElement("div");
    const ran = document.createElement("script");
    ran.textContent = "window.__runs.ran++";
    ranBox.append(document.createElement("span"), ran);
    document.body.append(ranBox);
    document
      .getElementById("holder")!
      .append(
        document.getElementById("parsed")!.cloneNode(true),
        freshBox.cloneNode(true),
        ranBox.cloneNode(true),
      );
    return { ...state };
  });
  expect(runs).toEqual({ parsed: 1, fresh: 1, ran: 1 });
});

test("cloning nested templates keeps their contents independent", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <div id="wrap"><p>outer</p><template id="t1"><span>a</span><template id="t2"><b>b</b></template></template></div>
    </body>`,
  );
  const result = await page.evaluate(() => {
    const wrap = document.getElementById("wrap")!;
    const clone = wrap.cloneNode(true) as HTMLElement;
    const t1 = clone.querySelector("#t1") as HTMLTemplateElement;
    const t2 = t1.content.querySelector("#t2") as HTMLTemplateElement;
    const originalT1 = wrap.querySelector("#t1") as HTMLTemplateElement;
    const originalT2 = originalT1.content.querySelector("#t2") as HTMLTemplateElement;
    const cloneSpan = t1.content.querySelector("span")!;
    cloneSpan.textContent = "changed";
    return {
      t1Children: Array.from(t1.content.children, (child) => child.localName),
      t2Text: t2.content.querySelector("b")?.textContent ?? null,
      originalT1Text: originalT1.content.querySelector("span")?.textContent ?? null,
      originalT2Text: originalT2.content.querySelector("b")?.textContent ?? null,
    };
  });
  expect(result).toEqual({
    t1Children: ["span", "template"],
    t2Text: "b",
    originalT1Text: "a",
    originalT2Text: "b",
  });
});

test("cloning and importing templates keeps materialized contents independent", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <div id="wrap"><span>before</span><template id="t"><b>x</b><template id="inner"><em>y</em></template></template><span>after</span></div>
    </body>`,
  );
  const result = await page.evaluate(() => {
    const wrap = document.getElementById("wrap")!;
    const t = document.getElementById("t") as HTMLTemplateElement;
    const content = t.content;
    content.append(document.createElement("i"));
    const inner = content.querySelector("#inner") as HTMLTemplateElement;
    inner.content.append(document.createElement("u"));
    const expected = '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>';
    const serializeFragment = (frag: DocumentFragment): string => {
      const holder = document.createElement("div");
      for (const child of Array.from(frag.childNodes)) holder.append(child.cloneNode(true));
      return holder.innerHTML;
    };

    const wrapClone = wrap.cloneNode(true) as HTMLElement;
    const tClone = wrapClone.querySelector("#t") as HTMLTemplateElement;
    const clonedInnerHtml = tClone.innerHTML;
    const clonedContentHtml = serializeFragment(tClone.content);
    const originalInnerHtml = t.innerHTML;
    tClone.content.append(document.createElement("s"));
    const originalAfterCloneMutation = t.innerHTML;

    const shallow = t.cloneNode(false) as HTMLTemplateElement;
    const imported = document.importNode(t, true) as HTMLTemplateElement;
    const importedShallow = document.importNode(t, false) as HTMLTemplateElement;
    return {
      expected,
      clonedInnerHtml,
      clonedContentHtml,
      originalInnerHtml,
      originalAfterCloneMutation,
      shallowChildren: shallow.content.childNodes.length,
      importedInnerHtml: imported.innerHTML,
      importedContentHtml: serializeFragment(imported.content),
      importedShallowChildren: importedShallow.content.childNodes.length,
    };
  });
  expect(result).toEqual({
    expected: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    clonedInnerHtml: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    clonedContentHtml: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    originalInnerHtml: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    originalAfterCloneMutation: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    shallowChildren: 0,
    importedInnerHtml: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    importedContentHtml: '<b>x</b><template id="inner"><em>y</em><u></u></template><i></i>',
    importedShallowChildren: 0,
  });
});

test("cloning inside a shadow root keeps state and rejects cloning the root", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><div id="host"></div><div><span>plain</span></div></body>`,
  );
  const result = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const shadow = host.attachShadow({ mode: "open" });
    shadow.innerHTML =
      '<div><span>plain</span></div><section><p>hi</p><!--m--><input type="checkbox"></section>';
    const section = shadow.querySelector("section")!;
    const checkbox = section.querySelector("input") as HTMLInputElement;
    checkbox.checked = true;
    checkbox.indeterminate = true;
    const clone = section.cloneNode(true) as HTMLElement;
    const cloneCheckbox = clone.querySelector("input") as HTMLInputElement;
    const comment = Array.from(clone.childNodes).find((node) => node.nodeType === 8);
    let rootCloneError = "no error";
    try {
      const cloneFn: unknown = Reflect.get(shadow, "cloneNode");
      if (typeof cloneFn === "function") Reflect.apply(cloneFn, shadow, [true]);
    } catch (error) {
      rootCloneError = String(Reflect.get(Object(error), "name"));
    }
    return {
      detached: clone.parentNode === null,
      originalDetached: section.parentNode === shadow,
      paragraph: clone.querySelector("p")?.textContent ?? null,
      comment: comment?.nodeValue ?? null,
      checkbox: [cloneCheckbox.checked, cloneCheckbox.indeterminate],
      rootCloneError,
    };
  });
  expect(result).toEqual({
    detached: true,
    originalDetached: true,
    paragraph: "hi",
    comment: "m",
    checkbox: [true, true],
    rootCloneError: "NotSupportedError",
  });
});

test("a cloned customized built-in is constructed once", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      const w = window;
      w.__ctorCount = 0;
      class XP extends HTMLParagraphElement {
        constructor() { super(); w.__ctorCount++; }
      }
      customElements.define("x-p", XP, { extends: "p" });
      const el = document.createElement("p", { is: "x-p" });
      const afterCreate = w.__ctorCount;
      const shallow = el.cloneNode(false);
      const afterShallow = w.__ctorCount;
      const shallowInstance = shallow instanceof XP;
      const box = document.createElement("div");
      const span = document.createElement("span");
      span.textContent = "x";
      box.append(span, el);
      const clone = box.cloneNode(true);
      const afterClone = w.__ctorCount;
      document.body.append(clone);
      const afterConnect = w.__ctorCount;
      w.__result = { afterCreate, afterShallow, shallowInstance, afterClone, afterConnect };
    </script></body>`,
  );
  expect(await page.evaluate("window.__result")).toEqual({
    afterCreate: 1,
    afterShallow: 2,
    shallowInstance: true,
    afterClone: 2,
    afterConnect: 3,
  });
});

test("cloning a mixed tree keeps control, dialog, comment, namespace, and handler state", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <div id="parsed"><!-- parsed --><span>p</span></div>
      <div id="mount"></div>
    </body>`,
  );
  const result = await page.evaluate(() => {
    const root = document.createElement("div");
    const ordinary = document.createElement("span");
    ordinary.textContent = "ordinary";
    root.append(ordinary, "text");
    root.append(document.getElementById("parsed")!.firstChild!);
    const createdComment = document.createComment("created");
    const editedComment = document.createComment("before");
    editedComment.data = "edited";
    root.append(createdComment, editedComment);

    const single = document.createElement("select");
    single.id = "sel1";
    const a = document.createElement("option");
    a.value = "a";
    a.textContent = "a";
    const b = document.createElement("option");
    b.value = "b";
    b.textContent = "b";
    single.append(a, b);
    const secondOption = single.options[1];
    if (!secondOption) throw new Error("missing option");
    secondOption.selected = true;

    const multiple = document.createElement("select");
    multiple.id = "sel2";
    multiple.multiple = true;
    const x = document.createElement("option");
    x.value = "x";
    const y = document.createElement("option");
    y.value = "y";
    y.setAttribute("selected", "");
    multiple.append(x, y);
    x.selected = true;
    y.selected = false;

    const checkbox = document.createElement("input");
    checkbox.id = "cb";
    checkbox.type = "checkbox";
    checkbox.checked = true;
    checkbox.indeterminate = true;
    const textInput = document.createElement("input");
    textInput.id = "txt";
    textInput.value = "typed";
    const area = document.createElement("textarea");
    area.id = "area";
    area.value = "edited-area";

    const dialog = document.createElement("dialog");
    dialog.id = "dlg";
    dialog.showModal();
    dialog.returnValue = "yes";
    const details = document.createElement("details");
    details.id = "det";
    details.open = true;
    details.name = "grp";

    const svg = document.createElementNS("http://www.w3.org/2000/svg", "linearGradient");
    svg.id = "svg";
    const math = document.createElementNS("http://www.w3.org/1998/Math/MathML", "math");
    math.id = "math";

    const button = document.createElement("button");
    button.id = "btn";
    let calls = 0;
    button.addEventListener("click", () => calls++);
    Reflect.set(button, "onclick", () => calls++);
    Reflect.set(button, "pageTag", 42);
    const sibling = document.createElement("button");
    sibling.id = "sib";
    sibling.setAttribute("onclick", "mark()");

    root.append(
      single,
      multiple,
      checkbox,
      textInput,
      area,
      dialog,
      details,
      svg,
      math,
      button,
      sibling,
    );
    const clone = root.cloneNode(true) as HTMLElement;
    const singleClone = clone.querySelector("#sel1") as HTMLSelectElement;
    const multipleClone = clone.querySelector("#sel2") as HTMLSelectElement;
    const checkboxClone = clone.querySelector("#cb") as HTMLInputElement;
    const inputClone = clone.querySelector("#txt") as HTMLInputElement;
    const areaClone = clone.querySelector("#area") as HTMLTextAreaElement;
    const dialogClone = clone.querySelector("#dlg") as HTMLDialogElement;
    const detailsClone = clone.querySelector("#det") as HTMLDetailsElement;
    const svgClone = clone.querySelector("#svg") as Element;
    const mathClone = clone.querySelector("#math") as Element;
    const buttonClone = clone.querySelector("#btn") as HTMLElement;
    const siblingClone = clone.querySelector("#sib") as HTMLElement;
    let dialogShowThrew = false;
    try {
      dialogClone.show();
    } catch {
      dialogShowThrew = true;
    }
    buttonClone.dispatchEvent(new Event("click"));
    return {
      selectedSingle: [singleClone.selectedIndex, singleClone.value],
      selectedMultiple: Array.from(multipleClone.options, (option) => option.selected),
      checkbox: [checkboxClone.checked, checkboxClone.indeterminate],
      values: [inputClone.value, areaClone.value],
      dialog: [dialogClone.open, dialogClone.returnValue, dialogShowThrew],
      details: [detailsClone.open, detailsClone.name],
      comments: Array.from(clone.childNodes)
        .filter((node) => node.nodeType === 8)
        .map((node) => node.nodeValue),
      svg: [svgClone.namespaceURI, svgClone.localName],
      math: [mathClone.namespaceURI, mathClone.localName],
      clickCalls: calls,
      expandoGone: Reflect.get(buttonClone, "pageTag") === undefined,
      siblingOnclick: siblingClone.getAttribute("onclick"),
    };
  });
  expect(result).toEqual({
    selectedSingle: [0, "a"],
    selectedMultiple: [false, true],
    checkbox: [true, true],
    values: ["typed", "edited-area"],
    dialog: [true, "", false],
    details: [true, "grp"],
    comments: [" parsed ", "created", "edited"],
    svg: ["http://www.w3.org/2000/svg", "linearGradient"],
    math: ["http://www.w3.org/1998/Math/MathML", "math"],
    clickCalls: 0,
    expandoGone: true,
    siblingOnclick: "mark()",
  });
});
