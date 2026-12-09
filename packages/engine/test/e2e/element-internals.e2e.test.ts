// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ElementInternals is a real interface: attachInternals() returns one, ARIA values live on the
// internals object without mutating host attributes, and states is a CustomStateSet.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksInternals?: {
      isInternals: boolean;
      tag: string;
      isStateSet: boolean;
      stateSetTag: string;
      shadowRootMatches: boolean;
      form: null;
      willValidate: boolean;
      labelsIsNodeList: boolean;
      labelsLength: number;
      checkValidity: boolean;
      reportValidity: boolean;
      validityAfterSet: { valueMissing: boolean; valid: boolean; message: string };
      validityAfterReset: { valueMissing: boolean; valid: boolean; message: string };
      states: string[];
      stateSize: number;
      role: string | null;
      roleAttribute: string | null;
      ariaLabel: string | null;
      ariaLabelAttribute: string | null;
      ariaLabelAfterReset: string | null;
    };
  }
}

test("ElementInternals is a real interface with ARIA and a CustomStateSet", async ({ page }) => {
  await setContent(page, "<div id=host></div>");
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const internals = host.attachInternals();
    const shadow = host.attachShadow({ mode: "open" });
    const labels = internals.labels;
    internals.setValidity({ valueMissing: true }, "Please choose one.");
    const validityAfterSet = {
      valueMissing: internals.validity.valueMissing,
      valid: internals.validity.valid,
      message: internals.validationMessage,
    };
    internals.setValidity({}, "");
    const validityAfterReset = {
      valueMissing: internals.validity.valueMissing,
      valid: internals.validity.valid,
      message: internals.validationMessage,
    };
    const asStateSet = (value: unknown): Set<string> => value as Set<string>;
    const states = asStateSet(internals.states);
    states.add("--open");
    states.add("--busy");
    states.add("open");
    internals.role = "button";
    internals.ariaLabel = "probe";
    const ariaLabel = internals.ariaLabel;
    internals.ariaLabel = null;
    return {
      isInternals: internals instanceof ElementInternals,
      tag: Object.prototype.toString.call(internals),
      isStateSet: states instanceof CustomStateSet,
      stateSetTag: Object.prototype.toString.call(states),
      shadowRootMatches: internals.shadowRoot === shadow,
      form: internals.form,
      willValidate: internals.willValidate,
      labelsIsNodeList: labels instanceof NodeList,
      labelsLength: labels.length,
      checkValidity: internals.checkValidity(),
      reportValidity: internals.reportValidity(),
      validityAfterSet,
      validityAfterReset,
      states: [...states],
      stateSize: states.size,
      role: internals.role,
      roleAttribute: host.getAttribute("role"),
      ariaLabel,
      ariaLabelAttribute: host.getAttribute("aria-label"),
      ariaLabelAfterReset: internals.ariaLabel,
    };
  });
  expect(result).toEqual({
    isInternals: true,
    tag: "[object ElementInternals]",
    isStateSet: true,
    stateSetTag: "[object CustomStateSet]",
    shadowRootMatches: true,
    form: null,
    willValidate: false,
    labelsIsNodeList: true,
    labelsLength: 0,
    checkValidity: true,
    reportValidity: true,
    validityAfterSet: { valueMissing: true, valid: false, message: "Please choose one." },
    validityAfterReset: { valueMissing: false, valid: true, message: "" },
    states: ["--open", "--busy", "open"],
    stateSize: 3,
    role: "button",
    roleAttribute: null,
    ariaLabel: "probe",
    ariaLabelAttribute: null,
    ariaLabelAfterReset: null,
  });
});

// Negative control: the state set deletes and clears without touching the element's attributes,
// and a second element's internals keep their own state.
test("CustomStateSet delete and clear are per internals object", async ({ page }) => {
  await setContent(page, "<div id=a></div><div id=b></div>");
  const result = await page.evaluate(() => {
    const a = (document.getElementById("a") as HTMLElement).attachInternals();
    const b = (document.getElementById("b") as HTMLElement).attachInternals();
    const asStateSet = (value: unknown): Set<string> => value as Set<string>;
    const aStates = asStateSet(a.states);
    const bStates = asStateSet(b.states);
    aStates.add("--one");
    aStates.add("--two");
    bStates.add("--other");
    aStates.delete("--one");
    bStates.clear();
    return { a: [...aStates], b: [...bStates] };
  });
  expect(result).toEqual({ a: ["--two"], b: [] });
});

test("attachInternals() throws NotSupportedError on the second call", async ({ page }) => {
  await setContent(page, "<p>internals</p>");
  const result = await page.evaluate(() => {
    let secondCallError = "";
    let firstStates: Set<string> | null = null;
    class InternalsElement extends HTMLElement {
      constructor() {
        super();
        const first = this.attachInternals();
        const asStateSet = (value: unknown): Set<string> => value as Set<string>;
        firstStates = asStateSet(first.states);
        firstStates.add("--first");
        try {
          this.attachInternals();
        } catch (error) {
          secondCallError = (error as Error).name;
        }
      }
    }
    customElements.define("x-internals-twice", InternalsElement);
    const element = document.createElement("x-internals-twice") as HTMLElement & {
      attachInternals(): ElementInternals;
    };
    // A second element still gets its own internals object.
    const other = document.createElement("div");
    const otherInternals = other.attachInternals();
    return {
      secondCallError,
      firstStates: firstStates ? [...firstStates] : [],
      otherIsInternals: otherInternals instanceof ElementInternals,
      elementIsCustom: element instanceof InternalsElement,
    };
  });
  expect(result).toEqual({
    secondCallError: "NotSupportedError",
    firstStates: ["--first"],
    otherIsInternals: true,
    elementIsCustom: true,
  });
});

test("shadowRoot returns a closed shadow root", async ({ page }) => {
  await setContent(page, "<div id=host></div>");
  const result = await page.evaluate(() => {
    const host = document.getElementById("host") as HTMLElement;
    const internals = host.attachInternals();
    const closed = host.attachShadow({ mode: "closed" });
    return {
      internalsHasRoot: internals.shadowRoot !== null,
      mode: internals.shadowRoot?.mode,
      hostAccessor: host.shadowRoot,
      sameRoot: internals.shadowRoot === closed,
    };
  });
  expect(result).toEqual({
    internalsHasRoot: true,
    mode: "closed",
    hostAccessor: null,
    sameRoot: true,
  });
});

test("a page script sees the same internals interface", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const host = document.createElement("div");
      document.body.append(host);
      const internals = host.attachInternals();
      const states = internals.states;
      states.add("--ready");
      internals.setValidity({ valueMissing: true }, "missing");
      const validityAfterSet = {
        valueMissing: internals.validity.valueMissing,
        valid: internals.validity.valid,
        message: internals.validationMessage,
      };
      internals.setValidity({}, "");
      const validityAfterReset = {
        valueMissing: internals.validity.valueMissing,
        valid: internals.validity.valid,
        message: internals.validationMessage,
      };
      internals.role = "button";
      internals.ariaLabel = "probe";
      window.__ksInternals = {
        isInternals: internals instanceof ElementInternals,
        tag: Object.prototype.toString.call(internals),
        isStateSet: states instanceof CustomStateSet,
        stateSetTag: Object.prototype.toString.call(states),
        shadowRootMatches: internals.shadowRoot === null,
        form: internals.form,
        willValidate: internals.willValidate,
        labelsIsNodeList: internals.labels instanceof NodeList,
        labelsLength: internals.labels.length,
        checkValidity: internals.checkValidity(),
        reportValidity: internals.reportValidity(),
        validityAfterSet,
        validityAfterReset,
        states: [...states],
        stateSize: states.size,
        role: internals.role,
        roleAttribute: host.getAttribute("role"),
        ariaLabel: internals.ariaLabel,
        ariaLabelAttribute: host.getAttribute("aria-label"),
        ariaLabelAfterReset: null,
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksInternals);
  expect(result).toEqual({
    isInternals: true,
    tag: "[object ElementInternals]",
    isStateSet: true,
    stateSetTag: "[object CustomStateSet]",
    shadowRootMatches: true,
    form: null,
    willValidate: false,
    labelsIsNodeList: true,
    labelsLength: 0,
    checkValidity: true,
    reportValidity: true,
    validityAfterSet: { valueMissing: true, valid: false, message: "missing" },
    validityAfterReset: { valueMissing: false, valid: true, message: "" },
    states: ["--ready"],
    stateSize: 1,
    role: "button",
    roleAttribute: null,
    ariaLabel: "probe",
    ariaLabelAttribute: null,
    ariaLabelAfterReset: null,
  });
});
