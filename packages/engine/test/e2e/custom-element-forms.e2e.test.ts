// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// A page with one form-associated class, x-control, which logs its callbacks.
// https://html.spec.whatwg.org/multipage/custom-elements.html#form-associated-custom-elements
const PAGE = `<!doctype html><body>
<form id="a">
  <input name="first" value="1">
  <label id="wrap"><x-control id="in" name="field"></x-control></label>
  <fieldset id="set"><x-control id="nested" name="nested"></x-control></fieldset>
  <button id="go" name="go" value="yes">go</button>
</form>
<form id="b"></form>
<x-control id="out" name="outside" form="a"></x-control>
<label id="for" for="out">outside</label>
<script>
  globalThis.__log = [];
  customElements.define("x-control", class extends HTMLElement {
    static formAssociated = true;
    constructor() {
      super();
      this.internals = this.attachInternals();
      this.internals.setFormValue(7);
    }
    formAssociatedCallback(form) { __log.push(this.id + ":form:" + (form ? form.id : "none")); }
    formDisabledCallback(disabled) { __log.push(this.id + ":disabled:" + disabled); }
    formResetCallback() { __log.push(this.id + ":reset:" + document.querySelector("input").value); }
  });
</script></body>`;

test("a form-associated custom element is a control of its form", async ({ page }) => {
  await setContent(page, PAGE);
  const result = await page.evaluate(() => {
    type Control = HTMLElement & { internals: ElementInternals };
    const byId = (id: string) => document.getElementById(id) as Control;
    const form = document.getElementById("a") as HTMLFormElement;
    const ids = (nodes: Iterable<Node>) => Array.from(nodes, (node) => (node as Element).id);
    const label = document.getElementById("wrap") as HTMLLabelElement;
    let clicks = 0;
    byId("out").addEventListener("click", () => clicks++);
    byId("for").click();
    const before = {
      elements: ids(form.elements),
      inFieldset: ids((document.getElementById("set") as HTMLFieldSetElement).elements),
      named: (form.elements.namedItem("field") as Element).id,
      property: (Reflect.get(form, "field") as Element).id,
      owner: byId("out").internals.form === form,
      control: label.control!.id,
      labels: ids(byId("in").internals.labels),
      clicks,
      isInternals: byId("in").internals instanceof ElementInternals,
      entries: Array.from(new FormData(form).entries()),
    };
    byId("nested").setAttribute("disabled", "");
    return { ...before, withoutDisabled: Array.from(new FormData(form).keys()) };
  });

  expect(result).toEqual({
    elements: ["", "in", "set", "nested", "go", "out"],
    inFieldset: ["nested"],
    named: "in",
    property: "in",
    owner: true,
    control: "in",
    labels: ["wrap"],
    clicks: 1,
    isInternals: true,
    entries: [
      ["first", "1"],
      ["field", "7"],
      ["nested", "7"],
      ["outside", "7"],
    ],
    withoutDisabled: ["first", "field", "outside"],
  });
});

test("form callbacks tell a control about its form, its state and a reset", async ({ page }) => {
  await setContent(page, PAGE);
  const result = await page.evaluate(() => {
    const log = Reflect.get(globalThis, "__log") as string[];
    const byId = (id: string) => document.getElementById(id)!;
    const heard = (operate: () => void) => {
      log.length = 0;
      operate();
      return log.join(" ");
    };
    return {
      upgraded: log.join(" "),
      attribute: heard(() => byId("out").setAttribute("form", "b")),
      noForm: heard(() => byId("out").setAttribute("form", "missing")),
      fieldset: heard(() => ((byId("set") as HTMLFieldSetElement).disabled = true)),
      already: heard(() => byId("nested").setAttribute("disabled", "")),
      reset: heard(() => {
        document.querySelector("input")!.value = "2";
        (byId("a") as HTMLFormElement).reset();
      }),
      removed: heard(() => byId("in").remove()),
    };
  });

  expect(result).toEqual({
    upgraded: "in:form:a nested:form:a out:form:a",
    attribute: "out:form:b",
    noForm: "out:form:none",
    fieldset: "nested:disabled:true",
    already: "",
    reset: "in:reset:1 nested:reset:1",
    removed: "in:form:none",
  });
});

test("a control hears its callbacks in the order of what happened to it", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><form id="f"></form><fieldset id="set" disabled></fieldset>
    <script>
      const log = [];
      const controlClass = () => class extends HTMLElement {
        static formAssociated = true;
        static observedAttributes = ["title"];
        constructor() { super(); log.push("ctor"); }
        connectedCallback() { log.push("connected"); }
        disconnectedCallback() { log.push("disconnected"); }
        attributeChangedCallback() { log.push("attr"); }
        formAssociatedCallback(form) { log.push("form:" + (form && form.id)); }
        formDisabledCallback(disabled) { log.push("disabled:" + disabled); }
        formResetCallback() { log.push("reset"); }
      };
      customElements.define("x-f", controlClass());
      const heard = (operate) => { log.length = 0; operate(); return log.join(" "); };
      const form = document.getElementById("f");
      const fieldset = document.getElementById("set");
      const control = document.createElement("x-f");
      const outside = document.createElement("x-f");
      globalThis.__result = {
        appended: heard(() => form.append(control)),
        removed: heard(() => control.remove()),
        parsed: heard(() => { form.innerHTML = '<x-f title="t"></x-f>'; }),
        moved: heard(() => fieldset.append(form.firstElementChild)),
        enabled: heard(() => { fieldset.disabled = false; }),
        named: heard(() => { document.body.append(outside); outside.setAttribute("form", "f"); }),
        reset: heard(() => form.reset()),
        disabled: heard(() => outside.toggleAttribute("disabled", true)),
        defined: heard(() => {
          form.append(document.createElement("x-late"));
          customElements.define("x-late", controlClass());
        }),
      };
    </script></body>`,
  );
  expect(await page.evaluate("globalThis.__result")).toEqual({
    appended: "connected form:f",
    removed: "disconnected form:null",
    parsed: "ctor attr connected form:f",
    moved: "disconnected form:null connected disabled:true",
    enabled: "disabled:false",
    named: "connected form:f",
    reset: "reset",
    disabled: "disabled:true",
    defined: "ctor connected form:f",
  });
});

test("a control's own validity counts for its form", async ({ page }) => {
  await setContent(page, PAGE);
  const result = await page.evaluate(() => {
    const form = document.getElementById("a") as HTMLFormElement;
    const control = document.getElementById("in") as HTMLElement & { internals: ElementInternals };
    const { internals } = control;
    let invalid = 0;
    control.addEventListener("invalid", () => invalid++);
    const read = () => [form.checkValidity(), internals.checkValidity(), internals.validity.valid];
    const valid = read();
    internals.setValidity({ valueMissing: true }, "needed");
    const missing = read();
    control.setAttribute("disabled", "");
    return { valid, missing, disabled: form.checkValidity(), invalid };
  });

  expect(result).toEqual({
    valid: [true, true, true],
    missing: [false, false, false],
    disabled: true,
    invalid: 2,
  });
});

// A custom button sends its form itself: it finds the form through its internals.
test("a custom element submits the form that its internals name", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><form id="f"><input name="q" value="1"><x-send>send</x-send></form>
    <script>
      customElements.define("x-send", class extends HTMLElement {
        static formAssociated = true;
        #internals = this.attachInternals();
        connectedCallback() {
          this.addEventListener("click", () => this.#internals.form.requestSubmit());
        }
      });
      document.getElementById("f").addEventListener("submit", (event) => {
        event.preventDefault();
        globalThis.__sent = new URLSearchParams(new FormData(event.target)).toString();
      });
    </script></body>`,
  );
  await page.click("x-send");
  expect(await page.evaluate("globalThis.__sent")).toBe("q=1");
});
