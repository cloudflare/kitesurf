// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// form.elements lists every control owned by the form, in tree order, inside or outside it;
// the form attribute names an ID in the control's own tree, never the document.
// https://html.spec.whatwg.org/#dom-form-elements
// https://html.spec.whatwg.org/#reset-the-form-owner
import { expect, test } from "./harness";
import { setContent } from "./set-content";

const LISTED_TAGS = ["input", "button", "select", "textarea", "fieldset", "output", "object"];

function controlHtml(tag: string, id: string, formId?: string): string {
  const form = formId === undefined ? "" : ` form="${formId}"`;
  const content = tag === "button" ? "b" : "";
  return `<${tag} id="${id}"${form}>${content}</${tag}>`;
}

const ORDER_HTML = `<!doctype html><title>t</title>${[
  ...LISTED_TAGS.map((tag) => controlHtml(tag, `before-${tag}`, "f1")),
  `<form id="f1">${LISTED_TAGS.map((tag) => controlHtml(tag, `inside-${tag}`)).join("")}</form>`,
  ...LISTED_TAGS.map((tag) => controlHtml(tag, `after-${tag}`, "f1")),
].join("")}`;

const ORDER_IDS = [
  ...LISTED_TAGS.map((tag) => `before-${tag}`),
  ...LISTED_TAGS.map((tag) => `inside-${tag}`),
  ...LISTED_TAGS.map((tag) => `after-${tag}`),
];

test("form.elements merges inside and form-associated controls in tree order", async ({ page }) => {
  await setContent(page, ORDER_HTML, { waitUntil: "domcontentloaded" });
  const ids = await page.evaluate(() => {
    const form = document.getElementById("f1");
    if (!(form instanceof HTMLFormElement)) throw new Error("#f1 is not a form");
    return Array.from(form.elements, (e) => e.id);
  });
  expect(ids).toEqual(ORDER_IDS);
}, 60_000);

const SHADOW_HTML = `<!doctype html><title>t</title>
  <form id="f2"></form>
  <div id="host-light"></div>
  <div id="host-shadow"></div>
  <script>
    document.getElementById("host-light").attachShadow({ mode: "open" })
      .innerHTML = '<input id="s-in" form="f2">';
    document.getElementById("host-shadow").attachShadow({ mode: "open" })
      .innerHTML = '<input id="s-before" form="sf"><form id="sf"><input id="s-inside"></form>';
  </script>`;

test("form ownership and form.elements stay inside the control's tree", async ({ page }) => {
  await setContent(page, SHADOW_HTML, { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const lightHost = document.getElementById("host-light");
    const shadowHost = document.getElementById("host-shadow");
    const lightRoot = lightHost?.shadowRoot;
    const shadowRoot = shadowHost?.shadowRoot;
    const f2 = document.getElementById("f2");
    if (!lightRoot || !shadowRoot) throw new Error("missing shadow roots");
    if (!(f2 instanceof HTMLFormElement)) throw new Error("#f2 is not a form");
    const sIn = lightRoot.getElementById("s-in");
    const sBefore = shadowRoot.getElementById("s-before");
    const sf = shadowRoot.getElementById("sf");
    if (!(sIn instanceof HTMLInputElement)) throw new Error("missing #s-in");
    if (!(sBefore instanceof HTMLInputElement)) throw new Error("missing #s-before");
    if (!(sf instanceof HTMLFormElement)) throw new Error("missing #sf");
    return {
      sInConnected: sIn.isConnected,
      sInHasOwner: sIn.form !== null,
      f2Ids: Array.from(f2.elements, (e) => e.id),
      sBeforeOwnerIsSf: sBefore.form === sf,
      sfIds: Array.from(sf.elements, (e) => e.id),
    };
  });
  expect(result).toEqual({
    sInConnected: true,
    sInHasOwner: false,
    f2Ids: [],
    sBeforeOwnerIsSf: true,
    sfIds: ["s-before", "s-inside"],
  });
}, 60_000);

test("a form attribute that names nothing never falls back to an ancestor form", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <form id="f3"><input id="bad" form="nonexistent"><input id="empty" form=""><input id="ok"></form>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const f3 = document.getElementById("f3");
    const bad = document.getElementById("bad");
    const empty = document.getElementById("empty");
    if (!(f3 instanceof HTMLFormElement)) throw new Error("#f3 is not a form");
    if (!(bad instanceof HTMLInputElement)) throw new Error("missing #bad");
    if (!(empty instanceof HTMLInputElement)) throw new Error("missing #empty");
    const detached = document.createElement("input");
    detached.id = "detached";
    detached.setAttribute("form", "f3");
    return {
      badHasOwner: bad.form !== null,
      emptyHasOwner: empty.form !== null,
      f3Ids: Array.from(f3.elements, (e) => e.id),
      detachedHasOwner: detached.form !== null,
      detachedConnected: detached.isConnected,
    };
  });
  expect(result).toEqual({
    badHasOwner: false,
    emptyHasOwner: false,
    f3Ids: ["ok"],
    detachedHasOwner: false,
    detachedConnected: false,
  });
}, 60_000);

test("a form id with quotes and backslashes still associates external controls", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><title>t</title>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const form = document.createElement("form");
    form.setAttribute("id", 'a"b\\c');
    document.body.appendChild(form);
    const external = document.createElement("input");
    external.id = "external";
    external.setAttribute("form", 'a"b\\c');
    document.body.appendChild(external);
    const other = document.createElement("input");
    other.id = "other";
    other.setAttribute("form", 'a"b');
    document.body.appendChild(other);
    return {
      externalOwnerIsForm: external.form === form,
      ids: Array.from(form.elements, (e) => e.id),
      otherHasOwner: other.form !== null,
    };
  });
  expect(result).toEqual({
    externalOwnerIsForm: true,
    ids: ["external"],
    otherHasOwner: false,
  });
}, 60_000);

// Negative control: controls without a form attribute keep the ancestor form as their owner,
// including inside a detached tree, and the collection still feeds namedItem, length and
// FormData. An image button stays in form.elements (form.length excludes it) because
// submission and FormData find an image submitter through the collection.
test("plain and detached form controls keep their owner and collection", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <form id="nf"><input id="n1" name="a" value="1"><input id="n2" name="b" value="2"><input id="n3" type="image" name="pic"></form>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const form = document.getElementById("nf");
    if (!(form instanceof HTMLFormElement)) throw new Error("#nf is not a form");
    const detachedForm = document.createElement("form");
    const detachedInput = document.createElement("input");
    detachedInput.id = "detached-input";
    detachedInput.name = "d";
    detachedInput.value = "x";
    detachedForm.appendChild(detachedInput);
    return {
      ids: Array.from(form.elements, (e) => e.id),
      length: form.length,
      elementsLength: form.elements.length,
      namedItem: form.elements.namedItem("a") === document.getElementById("n1"),
      formNamedItem: form.namedItem("b") === document.getElementById("n2"),
      entries: [...new FormData(form).entries()].map(([k, v]) => `${k}=${String(v)}`),
      detachedOwner: detachedInput.form === detachedForm,
      detachedIds: Array.from(detachedForm.elements, (e) => e.id),
    };
  });
  expect(result).toEqual({
    ids: ["n1", "n2", "n3"],
    length: 2,
    elementsLength: 3,
    namedItem: true,
    formNamedItem: true,
    entries: ["a=1", "b=2"],
    detachedOwner: true,
    detachedIds: ["detached-input"],
  });
}, 60_000);
