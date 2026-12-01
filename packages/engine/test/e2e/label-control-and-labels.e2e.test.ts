// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// https://html.spec.whatwg.org/multipage/forms.html#the-label-element and
// https://html.spec.whatwg.org/multipage/forms.html#dom-lfe-labels: a label's control comes from
// the label's own tree, and control.labels is every label in the control's tree whose control is
// that control, in tree order.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("label.control follows for and labelability", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html>
    <label id="empty-for" for=""><input id="" type="checkbox"></label>
    <label id="for-other" for="other"><input id="a"></label>
    <input id="other">
    <label id="two-inputs"><input id="first"><input id="second"></label>
    <b id="dup"></b><input id="dup"><label id="dup-label" for="dup"></label>`,
  );

  const result = await page.evaluate(() => {
    const label = (id: string) => {
      const el = document.querySelector<HTMLLabelElement>(`#${id}`);
      if (!el) throw new Error(`missing label #${id}`);
      return el;
    };
    const input = (selector: string) => {
      const el = document.querySelector<HTMLInputElement>(selector);
      if (!el) throw new Error(`missing input ${selector}`);
      return el;
    };
    const labelIds = (control: HTMLInputElement) => Array.from(control.labels ?? [], (l) => l.id);

    return {
      // An empty `for` names no element and must not fall back to the descendants.
      emptyForControl: label("empty-for").control === null,
      emptyForLabels: labelIds(input("#empty-for input")),
      // A label for another control does not label the control it wraps.
      forOtherControl: label("for-other").control === input("#other"),
      aLabels: labelIds(input("#a")),
      otherLabels: labelIds(input("#other")),
      // Only the first labelable descendant is the wrapped label's control.
      twoInputsControl: label("two-inputs").control === input("#first"),
      firstLabels: labelIds(input("#first")),
      secondLabels: labelIds(input("#second")),
      // #dup is the <b>, so the label has no labelable control and the input has no labels.
      dupControl: label("dup-label").control === null,
      dupInputLabels: labelIds(input('input[id="dup"]')),
    };
  });

  expect(result).toEqual({
    emptyForControl: true,
    emptyForLabels: [],
    forOtherControl: true,
    aLabels: [],
    otherLabels: ["for-other"],
    twoInputsControl: true,
    firstLabels: ["two-inputs"],
    secondLabels: [],
    dupControl: true,
    dupInputLabels: [],
  });
});

test("control.labels lists labels in tree order", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html>
    <label id="outer"><label id="inner" for="t"></label><input id="t"></label>
    <label id="after" for="t"></label>
    <label id="n-outer"><label id="n-inner"><input id="nested"></label></label>`,
  );

  const result = await page.evaluate(() => {
    const label = (id: string) => {
      const el = document.querySelector<HTMLLabelElement>(`#${id}`);
      if (!el) throw new Error(`missing label #${id}`);
      return el;
    };
    const input = (id: string) => {
      const el = document.querySelector<HTMLInputElement>(`#${id}`);
      if (!el) throw new Error(`missing input #${id}`);
      return el;
    };

    return {
      outerControls: label("outer").control === input("t"),
      innerControls: label("inner").control === input("t"),
      afterControls: label("after").control === input("t"),
      labels: Array.from(input("t").labels ?? [], (l) => l.id),
      // Both ancestor labels control the nested input; the outermost comes first.
      nestedLabels: Array.from(input("nested").labels ?? [], (l) => l.id),
    };
  });

  expect(result).toEqual({
    outerControls: true,
    innerControls: true,
    afterControls: true,
    labels: ["outer", "inner", "after"],
    nestedLabels: ["n-outer", "n-inner"],
  });
});

test("a detached label resolves for in its own tree, never in the document", async ({ page }) => {
  await setContent(page, `<!doctype html><input id="inDoc">`);

  const result = await page.evaluate(() => {
    const detached = document.createElement("label");
    detached.htmlFor = "inDoc";

    const container = document.createElement("div");
    const nestedLabel = document.createElement("label");
    nestedLabel.htmlFor = "det";
    const nestedInput = document.createElement("input");
    nestedInput.id = "det";
    container.appendChild(nestedLabel);
    container.appendChild(nestedInput);

    return {
      standaloneControl: detached.control === null,
      nestedControl: nestedLabel.control === nestedInput,
      nestedLabels: Array.from(nestedInput.labels ?? [], (l) => l === nestedLabel),
    };
  });

  expect(result).toEqual({ standaloneControl: true, nestedControl: true, nestedLabels: [true] });
});

test("a label associates with a control in its shadow tree, not the light DOM", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><div id="host"></div><input id="s">`);

  const result = await page.evaluate(() => {
    const host = document.querySelector("#host");
    if (!host) throw new Error("missing #host");
    const root = host.attachShadow({ mode: "open" });
    const shadowLabel = document.createElement("label");
    shadowLabel.htmlFor = "s";
    const shadowInput = document.createElement("input");
    shadowInput.id = "s";
    root.appendChild(shadowLabel);
    root.appendChild(shadowInput);

    const lightInput = document.querySelector<HTMLInputElement>("body > input");
    if (!lightInput) throw new Error("missing light #s");

    return {
      labelControl: shadowLabel.control === shadowInput,
      shadowLabels: Array.from(shadowInput.labels ?? [], (l) => l === shadowLabel),
      lightLabels: lightInput.labels?.length ?? 0,
    };
  });

  expect(result).toEqual({ labelControl: true, shadowLabels: [true], lightLabels: 0 });
});

test("wrapped and for labels keep labelling and activating their control", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html>
    <form id="f">
      <label id="wrapped"><span id="wrapped-text">Wrapped</span><input type="checkbox" id="wrapped-box"></label>
      <label id="explicit" for="explicit-box"><span id="explicit-text">Explicit</span></label>
      <input type="checkbox" id="explicit-box">
    </form>`,
  );

  const result = await page.evaluate(() => {
    const label = (id: string) => {
      const el = document.querySelector<HTMLLabelElement>(`#${id}`);
      if (!el) throw new Error(`missing label #${id}`);
      return el;
    };
    const input = (id: string) => {
      const el = document.querySelector<HTMLInputElement>(`#${id}`);
      if (!el) throw new Error(`missing input #${id}`);
      return el;
    };
    const form = document.querySelector("#f");

    return {
      wrappedControl: label("wrapped").control === input("wrapped-box"),
      wrappedForm: label("wrapped").form === form,
      wrappedLabels: Array.from(input("wrapped-box").labels ?? [], (l) => l.id),
      explicitControl: label("explicit").control === input("explicit-box"),
      explicitForm: label("explicit").form === form,
      explicitLabels: Array.from(input("explicit-box").labels ?? [], (l) => l.id),
    };
  });

  expect(result).toEqual({
    wrappedControl: true,
    wrappedForm: true,
    wrappedLabels: ["wrapped"],
    explicitControl: true,
    explicitForm: true,
    explicitLabels: ["explicit"],
  });

  await page.click("#wrapped-text");
  await page.click("#explicit-text");
  const checked = await page.evaluate(() => ({
    wrapped: document.querySelector<HTMLInputElement>("#wrapped-box")?.checked,
    explicit: document.querySelector<HTMLInputElement>("#explicit-box")?.checked,
  }));
  expect(checked).toEqual({ wrapped: true, explicit: true });
});

test("a hidden input is not labelable", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><input type="hidden" id="h"><label id="h-label" for="h"></label>`,
  );

  const result = await page.evaluate(() => {
    const control = document.querySelector<HTMLLabelElement>("#h-label");
    const hidden = document.querySelector<HTMLInputElement>("#h");
    if (!control || !hidden) throw new Error("missing hidden input or label");

    // HTML 4.10.4: input[type=hidden] is not labelable, so .labels is null.
    const hiddenControl = control.control === null;
    const initialNull = hidden.labels === null;

    hidden.type = "text";
    const labels = hidden.labels;
    if (labels === null) throw new Error("HTMLInputElement.labels answered null for type=text");
    const textLabels = Array.from(labels, (l) => l.id);

    // Switching back to hidden makes .labels null while any retained list empties live.
    hidden.type = "hidden";
    const hiddenAgainNull = hidden.labels === null;
    const retainedLengthWhenHidden = labels.length;

    // Switching back to a labelable type returns the [SameObject] NodeList.
    hidden.type = "checkbox";
    const sameObject = hidden.labels === labels;
    const checkboxLabels = Array.from(labels, (l) => l.id);

    return {
      control: hiddenControl,
      initialNull,
      textLabels,
      hiddenAgainNull,
      retainedLengthWhenHidden,
      sameObject,
      checkboxLabels,
    };
  });

  expect(result).toEqual({
    control: true,
    initialNull: true,
    textLabels: ["h-label"],
    hiddenAgainNull: true,
    retainedLengthWhenHidden: 0,
    sameObject: true,
    checkboxLabels: ["h-label"],
  });
});
