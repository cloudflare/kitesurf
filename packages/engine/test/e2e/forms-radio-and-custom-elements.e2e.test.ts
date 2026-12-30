// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Radio button groups share required/valueMissing, and form-associated custom
// elements contribute their values to FormData.

// https://html.spec.whatwg.org/#radio-button-group
// https://html.spec.whatwg.org/#form-associated-custom-elements
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("radio valueMissing follows the whole radio button group", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <form id="f1">
      <input id="a" type="radio" name="g">
      <input id="b" type="radio" name="g" required>
      <input id="c" type="radio" name="g2">
      <input id="d" type="radio" name="g2">
    </form>
    <form id="f2">
      <input id="e" type="radio" name="g" required>
      <input id="f" type="radio" name="g" checked>
    </form>
    <input id="u1" type="radio" required>
    <input id="u2" type="radio">
    <input id="n1" type="radio" name="n" required>
    <input id="n2" type="radio" name="n">
    <input id="cb" type="checkbox" required>`,
  );

  const result = await page.evaluate(() => {
    const byId = (id: string) => document.getElementById(id) as HTMLInputElement;
    const missing = () => ({
      a: byId("a").validity.valueMissing,
      b: byId("b").validity.valueMissing,
      c: byId("c").validity.valueMissing,
      d: byId("d").validity.valueMissing,
      e: byId("e").validity.valueMissing,
      f: byId("f").validity.valueMissing,
      u1: byId("u1").validity.valueMissing,
      u2: byId("u2").validity.valueMissing,
      n1: byId("n1").validity.valueMissing,
      n2: byId("n2").validity.valueMissing,
      cb: byId("cb").validity.valueMissing,
    });

    const initial = missing();
    byId("a").checked = true;
    const checked = missing();
    byId("a").checked = false;
    byId("b").required = false;
    const noRequired = missing();

    // Removing n2 from the tree breaks the unowned named group. Hold the
    // reference: a detached element is no longer reachable by getElementById.
    const n2 = byId("n2");
    n2.remove();
    const orphan = {
      n1: byId("n1").validity.valueMissing,
      n2: n2.validity.valueMissing,
    };

    byId("cb").checked = true;
    return {
      initial,
      checked,
      noRequired,
      orphan,
      checkedCheckbox: byId("cb").validity.valueMissing,
    };
  });

  expect(result).toEqual({
    initial: {
      a: true,
      b: true,
      c: false,
      d: false,
      e: false,
      f: false,
      u1: true,
      u2: false,
      n1: true,
      n2: true,
      cb: true,
    },
    checked: {
      a: false,
      b: false,
      c: false,
      d: false,
      e: false,
      f: false,
      u1: true,
      u2: false,
      n1: true,
      n2: true,
      cb: true,
    },
    noRequired: {
      a: false,
      b: false,
      c: false,
      d: false,
      e: false,
      f: false,
      u1: true,
      u2: false,
      n1: true,
      n2: true,
      cb: true,
    },
    orphan: { n1: true, n2: false },
    checkedCheckbox: false,
  });
}, 60_000);

test("form-associated custom element values join FormData entries", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <form id="faceForm">
      <x-field name="field"></x-field>
      <x-field name="multi"></x-field>
      <input name="plain" value="p">
    </form>
    <script>
      class XField extends HTMLElement {
        static get formAssociated() { return true; }
        constructor() {
          super();
          this.internals = this.attachInternals();
        }
      }
      customElements.define("x-field", XField);
      const fields = document.querySelectorAll("x-field");
      fields[0].internals.setFormValue("hello");
      const nested = new FormData();
      nested.append("a", "1");
      nested.append("b", "2");
      fields[1].internals.setFormValue(nested);
      globalThis.__faceEntries = Array.from(
        new FormData(document.getElementById("faceForm")).entries(),
      );
      fields[0].internals.setFormValue(null);
      globalThis.__faceAfterNull = Array.from(
        new FormData(document.getElementById("faceForm")).entries(),
      );
    </script>`,
  );

  const result = await page.evaluate(() => {
    const entries = Reflect.get(globalThis, "__faceEntries") as Array<[string, FormDataEntryValue]>;
    const afterNull = Reflect.get(globalThis, "__faceAfterNull") as Array<
      [string, FormDataEntryValue]
    >;
    return { entries, afterNull };
  });

  expect(Object.fromEntries(result.entries)).toEqual({
    plain: "p",
    field: "hello",
    a: "1",
    b: "2",
  });
  expect(Object.fromEntries(result.afterNull)).toEqual({ plain: "p", a: "1", b: "2" });
}, 60_000);

test("form-associated custom elements merge in tree order and respect their form owner", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><title>t</title>
    <form id="f">
      <x-field id="first" name="first"></x-field>
      <input name="middle" value="m">
      <x-field id="last" name="last"></x-field>
      <x-plain id="notface" name="notface"></x-plain>
    </form>
    <form id="other"><x-field id="elsewhere" name="elsewhere"></x-field></form>
    <x-field id="external" name="external" form="f"></x-field>
    <x-field id="unowned" name="unowned"></x-field>
    <script>
      class XField extends HTMLElement {
        static get formAssociated() { return true; }
        constructor() {
          super();
          this.internals = this.attachInternals();
        }
      }
      customElements.define("x-field", XField);
      const byId = (id) => document.getElementById(id);
      byId("first").internals.setFormValue("1");
      byId("last").internals.setFormValue("3");
      byId("elsewhere").internals.setFormValue("other");
      byId("external").internals.setFormValue("4");
      byId("unowned").internals.setFormValue("none");
      // An element whose class is not form-associated never submits a value.
      // Its internals refuse one.
      customElements.define("x-plain", class extends HTMLElement {});
      try {
        byId("notface").attachInternals().setFormValue("ignored");
      } catch (error) {
        globalThis.__faceRefused = error.name;
      }
      globalThis.__faceOrder = Array.from(new FormData(byId("f")).entries());
      globalThis.__faceOther = Array.from(new FormData(byId("other")).entries());
    </script>`,
  );

  const result = await page.evaluate(() => {
    const order = Reflect.get(globalThis, "__faceOrder") as Array<[string, FormDataEntryValue]>;
    const other = Reflect.get(globalThis, "__faceOther") as Array<[string, FormDataEntryValue]>;
    return { order, other, refused: Reflect.get(globalThis, "__faceRefused") };
  });

  expect(result.order).toEqual([
    ["first", "1"],
    ["middle", "m"],
    ["last", "3"],
    ["external", "4"],
  ]);
  expect(result.other).toEqual([["elsewhere", "other"]]);
  expect(result.refused).toBe("NotSupportedError");
}, 60_000);
