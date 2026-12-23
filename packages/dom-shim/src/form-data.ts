// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements FormData storage and builds entries from a form's successful controls.

import { KsEvent } from "./events/event.js";
import { attachElementInternals } from "./internals.js";
import { fileInputFiles } from "./file-input.js";
import {
  HTMLFormElement,
  HTMLButtonElement,
  HTMLInputElement,
  HTMLTextAreaElement,
  HTMLSelectElement,
  HTMLFieldSetElement,
  HTMLObjectElement,
  HTMLElement,
  inputTypeOf,
  isDisabledInFormContext,
  selectOptions,
} from "./element/index.js";
import type { Element } from "./element/index.js";
import {
  beginFormDataConstruction,
  dirnameEntry,
  dispatchFormDataEventTo,
  endFormDataConstruction,
  formAssociatedControlsFor,
  formAssociatedEntriesFor,
  imageSubmitterEntryPairs,
  setFormAssociatedValue,
  setFormDataFactory,
  submissionControlsFor,
  submitButtonOf,
  toUsvString,
  type FormAssociatedValue,
  type SubmitButton,
} from "./element/forms/submission.js";
import { compareTreeOrder } from "./element/forms/listed.js";
import { isOptionEffectivelyDisabled } from "./element/forms/select-options.js";
import { ksGlobal } from "./state.js";
import { formBehindProxy } from "./registries.js";
import type * as Idl from "./idl/types.generated.js";

type FormDataEntry = { name: string; value: string | File };

const BlobCtor: typeof Blob = ksGlobal.Blob;
const FileCtor: typeof File = ksGlobal.File;

function entryValue(value: unknown, filename: string | undefined): string | File {
  if (!(value instanceof BlobCtor)) return toUsvString(String(value));
  const isFile = value instanceof FileCtor;
  if (isFile && filename === undefined) return value;
  const name = filename !== undefined ? filename : isFile ? value.name : "blob";
  return new FileCtor([value], name, {
    type: value.type,
    lastModified: isFile ? value.lastModified : undefined,
  });
}

// The two-argument append and set take a USVString; with a filename, the
// value must be a Blob. Anything with a numeric size and a string type
// counts.
function requireBlobWithFilename(value: unknown, method: string): void {
  const isBlobLike =
    value !== null &&
    typeof value === "object" &&
    typeof Reflect.get(value, "size") === "number" &&
    typeof Reflect.get(value, "type") === "string";
  if (!isBlobLike) {
    throw new TypeError("FormData." + method + ": value must be a Blob when filename is provided");
  }
}

function appendFileEntries(entries: FormDataEntry[], name: string, files: File[]) {
  if (files.length === 0) {
    // HTML §4.10.21.4 step 5.8: an empty file input still contributes an empty File.
    entries.push({ name, value: new FileCtor([], "", { type: "application/octet-stream" }) });
    return;
  }
  for (const file of files) entries.push({ name, value: file });
}

function pushDirnameEntry(entries: FormDataEntry[], control: Element): void {
  const entry = dirnameEntry(control);
  if (entry) entries.push({ name: toUsvString(entry[0]), value: entry[1] });
}

function pushFormAssociatedEntries(entries: FormDataEntry[], control: Element): void {
  for (const [entryName, associatedValue] of formAssociatedEntriesFor(control)) {
    entries.push({
      name: toUsvString(entryName),
      value: associatedValue instanceof FileCtor ? associatedValue : toUsvString(associatedValue),
    });
  }
}

function pushInputEntries(
  entries: FormDataEntry[],
  input: HTMLInputElement,
  name: string,
  submitter: SubmitButton | null,
): void {
  const type = inputTypeOf(input);
  if (type === "checkbox" || type === "radio") {
    if (input.checked) entries.push({ name, value: toUsvString(input.value) });
    return;
  }
  if (type === "image") {
    if (input !== submitter) return;
    for (const [entryName, entryValue] of imageSubmitterEntryPairs(input)) {
      entries.push({ name: entryName, value: entryValue });
    }
    return;
  }
  if (type === "submit" || type === "reset" || type === "button") {
    if (input !== submitter) return;
    entries.push({ name, value: toUsvString(input.value) });
    if (type === "submit") pushDirnameEntry(entries, input);
    return;
  }
  if (type === "hidden" && name.toLowerCase() === "_charset_") {
    entries.push({ name, value: "UTF-8" });
    pushDirnameEntry(entries, input);
    return;
  }
  if (type === "file") {
    appendFileEntries(entries, name, fileInputFiles.get(input._id) || []);
    return;
  }
  entries.push({ name, value: toUsvString(input.value) });
  pushDirnameEntry(entries, input);
}

// One successful control's entries. Fieldset and object are listed but never submit a value.
function pushControlEntries(
  entries: FormDataEntry[],
  control: Element,
  name: string,
  submitter: SubmitButton | null,
): void {
  if (isDisabledInFormContext(control)) return;
  if (control instanceof HTMLFieldSetElement || control instanceof HTMLObjectElement) return;
  if (control instanceof HTMLInputElement) {
    pushInputEntries(entries, control, name, submitter);
    return;
  }
  if (control instanceof HTMLTextAreaElement) {
    entries.push({ name, value: toUsvString(control.value) });
    pushDirnameEntry(entries, control);
    return;
  }
  if (control instanceof HTMLSelectElement) {
    for (const option of selectOptions(control)) {
      // The same <optgroup disabled> rule submission.ts applies.
      if (option.selected && !isOptionEffectivelyDisabled(option)) {
        entries.push({ name, value: toUsvString(option.value) });
      }
    }
    return;
  }
  if (control instanceof HTMLButtonElement && control === submitter) {
    entries.push({ name, value: toUsvString(control.value) });
  }
}

class FormData implements Idl.FormData {
  #entries: FormDataEntry[] = [];
  /**
   * Dispatches `formdata` before collecting fields. A non-form argument or a non-submitter throws
   * a TypeError; a submitter owned by another form throws a DOMException named `NotFoundError`.
   */
  constructor(form?: Idl.HTMLFormElement, submitter?: Idl.HTMLElement | null) {
    if (form == null) return;
    if (!(form instanceof HTMLFormElement)) {
      throw new TypeError("Failed to construct 'FormData': argument must be an HTMLFormElement.");
    }
    let submitterEl: SubmitButton | null = null;
    if (submitter !== undefined && submitter !== null) {
      const button = submitButtonOf(submitter);
      if (!button) {
        throw new TypeError(
          "Failed to construct 'FormData': The specified element is not a submit button.",
        );
      }
      const owner = button.form;
      if (!owner || formBehindProxy(owner) !== formBehindProxy(form)) {
        throw new DOMException(
          "Failed to construct 'FormData': The specified element is not owned by this form element.",
          "NotFoundError",
        );
      }
      submitterEl = button;
    }
    const behind = formBehindProxy(form);
    // HTML §4.10.21.4 step 1: the guard is held for the whole construction, event included.
    if (!beginFormDataConstruction(behind)) {
      throw new DOMException(
        "Failed to construct 'FormData': the form is already constructing an entry list",
        "InvalidStateError",
      );
    }
    try {
      const controls = submissionControlsFor(form, submitterEl);
      const associated = formAssociatedControlsFor(form);
      let nextAssociated = 0;
      // Emit each form-associated control before the next native control in tree order.
      const appendAssociatedBefore = (control: Element) => {
        while (nextAssociated < associated.length) {
          const candidate = associated[nextAssociated];
          if (compareTreeOrder(candidate, control) >= 0) return;
          pushFormAssociatedEntries(this.#entries, candidate);
          nextAssociated++;
        }
      };
      for (const control of controls) {
        appendAssociatedBefore(control);
        // HTML §4.10.22.4: an image submitter emits x/y even when nameless.
        if (
          control instanceof HTMLInputElement &&
          control === submitterEl &&
          inputTypeOf(control) === "image"
        ) {
          pushControlEntries(this.#entries, control, "", submitterEl);
          continue;
        }
        const rawName = control.getAttribute("name");
        if (!rawName) continue;
        pushControlEntries(this.#entries, control, toUsvString(rawName), submitterEl);
      }
      while (nextAssociated < associated.length) {
        pushFormAssociatedEntries(this.#entries, associated[nextAssociated]);
        nextAssociated++;
      }
      // Fire after collecting so handlers see the user-agent entries, and keep anything they
      // append to event.formData. A listener that constructs another FormData for the same form
      // re-enters a running construction, which HTML reports as InvalidStateError.
      // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html
      dispatchFormDataEventTo(form, this);
    } finally {
      endFormDataConstruction(behind);
    }
  }
  append(name: string, value: string | Idl.Blob, filename?: string) {
    if (arguments.length >= 3) requireBlobWithFilename(value, "append");
    // WebIDL DOMString conversion: null and undefined become "null" and
    // "undefined".
    const fname = filename !== undefined ? toUsvString(String(filename)) : undefined;
    this.#entries.push({ name: toUsvString(String(name)), value: entryValue(value, fname) });
  }
  delete(name: string) {
    const n = toUsvString(String(name));
    this.#entries = this.#entries.filter((e) => e.name !== n);
  }
  get(name: string) {
    const n = toUsvString(String(name));
    for (const e of this.#entries) {
      if (e.name === n) return e.value;
    }
    return null;
  }
  getAll(name: string) {
    const n = toUsvString(String(name));
    return this.#entries.filter((e) => e.name === n).map((e) => e.value);
  }
  has(name: string) {
    const n = toUsvString(String(name));
    return this.#entries.some((e) => e.name === n);
  }
  set(name: string, value: string | Idl.Blob, filename?: string) {
    if (arguments.length >= 3) requireBlobWithFilename(value, "set");
    const n = toUsvString(String(name));
    const fname = filename !== undefined ? toUsvString(String(filename)) : undefined;
    const e: FormDataEntry = { name: n, value: entryValue(value, fname) };
    const out: FormDataEntry[] = [];
    let replaced = false;
    for (const cur of this.#entries) {
      if (cur.name === n) {
        if (!replaced) {
          out.push(e);
          replaced = true;
        }
      } else {
        out.push(cur);
      }
    }
    if (!replaced) out.push(e);
    this.#entries = out;
  }
  *keys(): IterableIterator<string> {
    for (const e of this.#entries) yield e.name;
  }
  *values(): IterableIterator<string | File> {
    for (const e of this.#entries) yield e.value;
  }
  *entries(): IterableIterator<[string, string | File]> {
    for (const e of this.#entries) {
      const entry: [string, string | File] = [e.name, e.value];
      yield entry;
    }
  }
  forEach(
    callback: (value: string | File, key: string, parent: FormData) => void,
    thisArg?: unknown,
  ): void {
    for (const e of this.#entries) {
      callback.call(thisArg, e.value, e.name, this);
    }
  }
  [Symbol.iterator](): IterableIterator<[string, string | File]> {
    return this.entries();
  }
  get [Symbol.toStringTag](): "FormData" {
    return "FormData";
  }
}

function toFormAssociatedValue(value: unknown): FormAssociatedValue | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return { kind: "string", value };
  if (value instanceof FileCtor) return { kind: "file", value };
  if (value instanceof FormData) {
    return { kind: "entries", entries: Array.from(value.entries()) };
  }
  throw new (ksGlobal.DOMException || Error)(
    "ElementInternals.setFormValue: value must be a string, File, FormData, or null",
    "TypeError",
  );
}

// Attach real ElementInternals on HTMLElement.prototype and hook its form value
// callback into form collection.
HTMLElement.prototype.attachInternals = function (this: HTMLElement): object {
  return attachElementInternals(this, {
    setFormValue: (host, value) => {
      if (host instanceof HTMLElement) {
        setFormAssociatedValue(host, toFormAssociatedValue(value));
      }
    },
    getShadowRoot: (host) => {
      const sr: unknown = Reflect.get(host, "shadowRoot");
      return sr && typeof sr === "object" ? sr : null;
    },
    getForm: (host) => {
      if (!(host instanceof HTMLElement)) return null;
      let cur: unknown = host.parentNode;
      while (cur && typeof cur === "object") {
        if (cur instanceof HTMLFormElement) return cur;
        cur = Reflect.get(cur, "parentNode");
      }
      return null;
    },
    dispatchInvalidEvent: (host) => {
      const dispatch: unknown = Reflect.get(host, "dispatchEvent");
      if (typeof dispatch === "function") {
        Reflect.apply(dispatch, host, [new KsEvent("invalid", { cancelable: true })]);
      }
    },
  });
};

// The submission path dispatches formdata through an empty FormData.
setFormDataFactory(() => new FormData());

export { FormData };
