// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterAll, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import type { ElementInternalsImpl } from "../src/element-internals.js";
import type { Element } from "../src/element/index.js";
import { make, openPage, pageElement, UpgradeTarget } from "./custom-element-page.js";
import { FIRST_ID } from "./fake-dom.js";

let registry: CustomElementRegistry;
let body: Element;
let log: string[];

class Control extends UpgradeTarget {
  static formAssociated = true;
  formAssociatedCallback(form: Element | null): void {
    log.push(`form:${form?.getAttribute("title") ?? "none"}`);
  }
  formDisabledCallback(disabled: boolean): void {
    log.push(`disabled:${disabled}`);
  }
}

// Also logs the callbacks that every custom element can have. A move has to tell the element about
// the place it left before the place it came to.
class Heard extends Control {
  constructor() {
    super();
    log.push("ctor");
  }
  connectedCallback(): void {
    log.push("connected");
  }
  disconnectedCallback(): void {
    log.push("disconnected");
  }
}

const titled = (name: string, title: string, ...children: Element[]): Element => {
  const element = make(name, ...children);
  element.setAttribute("title", title);
  return element;
};

const internalsOf = (element: Element): ElementInternalsImpl =>
  Reflect.apply(Reflect.get(element, "attachInternals"), element, []);

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

// The shim binds the attribute writes of its first document, so the file has one page.
// Each test empties the body.
beforeAll(() => {
  ({ registry } = openPage("<div></div>"));
  registry.define("x-control", Control);
  registry.define("x-heard", Heard);
  registry.define("x-plain", class extends UpgradeTarget {});
});

beforeEach(() => {
  body = pageElement(FIRST_ID);
  body.replaceChildren();
  log = [];
});

afterAll(() => {
  vi.unstubAllGlobals();
});

// Each row builds its tree and returns the operation, whose callbacks alone are compared.
// A form is named by its title.
const rows: Array<[string, () => () => void, string]> = [
  [
    "an insertion into a form",
    () => {
      const form = titled("form", "a");
      body.append(form);
      return () => form.append(make("x-control"));
    },
    "form:a",
  ],
  [
    "a removal from a form",
    () => {
      const control = make("x-control");
      body.append(titled("form", "a", control));
      return () => control.remove();
    },
    "form:none",
  ],
  [
    "the removal of the form",
    () => {
      const form = titled("form", "a", make("x-control"));
      body.append(form);
      return () => form.remove();
    },
    "",
  ],
  [
    "a disabled attribute that comes and goes",
    () => {
      const control = make("x-control");
      body.append(control);
      return () => {
        control.setAttribute("disabled", "");
        control.setAttribute("disabled", "disabled");
        control.removeAttribute("disabled");
      };
    },
    "disabled:true disabled:false",
  ],
  [
    "a fieldset that becomes disabled",
    () => {
      const fieldset = make("fieldset", make("div", make("x-control")));
      body.append(fieldset);
      return () => fieldset.setAttribute("disabled", "");
    },
    "disabled:true",
  ],
  [
    "a disabled attribute inside a disabled fieldset",
    () => {
      const control = make("x-control");
      const fieldset = make("fieldset", control);
      fieldset.setAttribute("disabled", "");
      body.append(fieldset);
      return () => {
        control.setAttribute("disabled", "");
        control.removeAttribute("disabled");
      };
    },
    "",
  ],
  [
    "an upgrade in a form and a disabled fieldset",
    () => {
      const fieldset = make("fieldset", make("x-late"));
      fieldset.setAttribute("disabled", "");
      body.append(titled("form", "a", fieldset));
      return () => registry.define("x-late", class extends Control {});
    },
    "form:a disabled:true",
  ],
  [
    "an insertion, after connectedCallback",
    () => {
      const form = titled("form", "a");
      body.append(form);
      return () => form.append(make("div", make("x-heard")));
    },
    "ctor connected form:a",
  ],
  [
    "a removal, after disconnectedCallback",
    () => {
      const control = make("x-heard");
      body.append(titled("form", "a", control));
      return () => control.remove();
    },
    "disconnected form:none",
  ],
  [
    "a form that loses its children",
    () => {
      const form = titled("form", "a", make("x-heard"));
      body.append(form);
      return () => form.replaceChildren();
    },
    "disconnected form:none",
  ],
  [
    "a move from a form into a disabled fieldset",
    () => {
      const control = make("x-heard");
      const fieldset = make("fieldset");
      fieldset.setAttribute("disabled", "");
      body.append(titled("form", "a", control), fieldset);
      return () => fieldset.append(control);
    },
    "disconnected form:none connected disabled:true",
  ],
  [
    "the removal of a disabled fieldset, which leaves with its control",
    () => {
      const fieldset = make("fieldset", make("x-heard"));
      fieldset.setAttribute("disabled", "");
      body.append(titled("form", "a", fieldset));
      return () => fieldset.remove();
    },
    "disconnected form:none",
  ],
  [
    "a definition after the insertion",
    () => {
      body.append(titled("form", "a", make("x-later")));
      return () => registry.define("x-later", class extends Heard {});
    },
    "ctor connected form:a",
  ],
];

it.each(rows)("form callbacks for %s", (_, build, expected) => {
  const operate = build();
  log = [];
  operate();
  expect(log.join(" ")).toBe(expected);
});

it("attachInternals serves a custom element once, unless its class disables it", () => {
  registry.define(
    "x-disabled",
    class extends UpgradeTarget {
      static disabledFeatures = ["internals", "shadow"];
    },
  );
  const plain = make("x-plain");
  const attach = [make("div"), make("x-unknown"), make("x-disabled"), plain, plain].map((element) =>
    errorName(() => internalsOf(element)),
  );
  const [no, yes] = ["NotSupportedError", "no error"];
  expect(attach).toEqual([no, no, no, yes, no]);
  const shadow = [make("x-disabled"), make("x-plain")].map((element) =>
    errorName(() => element.attachShadow({ mode: "open" })),
  );
  expect(shadow).toEqual([no, yes]);
});

it("the internals of an element that is no control refuse the form members", () => {
  const internals = internalsOf(make("x-plain"));
  const uses: Array<() => unknown> = [
    () => internals.form,
    () => internals.labels,
    () => internals.validity,
    () => internals.willValidate,
    () => internals.validationMessage,
    () => internals.checkValidity(),
    () => internals.reportValidity(),
    () => internals.setValidity({}),
    () => internals.setFormValue("a"),
  ];
  expect(new Set(uses.map(errorName))).toEqual(new Set(["NotSupportedError"]));
  expect(internals.states).toBe(internals.states);
});

it("a control has the validity that it gives itself", () => {
  const control = make("x-control");
  body.append(control);
  const internals = internalsOf(control);
  const { validity } = internals;
  const read = () => [validity.valid, validity.valueMissing, internals.validationMessage];
  expect(read()).toEqual([true, false, ""]);
  internals.setValidity({ valueMissing: true }, "needed");
  expect(read()).toEqual([false, true, "needed"]);
  expect(errorName(() => internals.setValidity({ tooLong: true }))).toBe("TypeError");
  internals.setValidity({}, "unused");
  expect(read()).toEqual([true, false, ""]);

  expect(internals.willValidate).toBe(true);
  control.setAttribute("readonly", "");
  expect(internals.willValidate).toBe(false);
});

it("internals reach the form and a closed shadow root", () => {
  const control = make("x-control");
  const form = make("form", control);
  body.append(form);
  const internals = internalsOf(control);
  expect(internals.form).toBe(form);
  expect(internals.shadowRoot).toBeNull();
  const root = control.attachShadow({ mode: "closed" });
  expect(internals.shadowRoot).toBe(root);
});
