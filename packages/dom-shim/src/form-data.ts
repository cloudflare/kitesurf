// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements FormData storage and builds entries from a form's successful controls.

import { KsEvent } from "./events/event.js";
import { attachElementInternals } from "./internals.js";
import { HTMLFormElement, HTMLElement } from "./element/index.js";
import {
  beginFormDataConstruction,
  dispatchFormDataEventTo,
  endFormDataConstruction,
  pushFormEntries,
  setFormAssociatedValue,
  setFormDataFactory,
  submitButtonOf,
  toUsvString,
  type FormAssociatedValue,
  type SubmissionFormData,
  type SubmitButton,
} from "./element/forms/submission.js";
import { ksGlobal } from "./state.js";
import { formBehindProxy } from "./registries.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";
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
      pushFormEntries(form, submitterEl, "UTF-8", (name, value) =>
        this.#entries.push({ name, value }),
      );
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

const REQUIRED_FORM_DATA =
  "Failed to construct 'FormDataEvent': Failed to read the 'formData' property from " +
  "'FormDataEventInit': Required member is undefined.";
const CONVERT_FORM_DATA =
  "Failed to construct 'FormDataEvent': Failed to read the 'formData' property from " +
  "'FormDataEventInit': Failed to convert value to 'FormData'.";

class KsFormDataEvent extends KsEvent implements Idl.FormDataEvent {
  readonly #formData: Idl.FormData;

  // FormDataEventInit and its formData member are both required (HTML §4.10.21.4). The form
  // submission path types its FormData structurally, so the seam accepts either shape.
  constructor(
    type: string,
    init: Idl.EventInit & { readonly formData: SubmissionFormData | Idl.FormData },
  ) {
    super(type, init);
    if (arguments.length < 2) {
      throw new TypeError(
        `Failed to construct 'FormDataEvent': 2 arguments required, but only ${arguments.length} present.`,
      );
    }
    if (init !== undefined && init !== null && typeof init !== "object") {
      throw new TypeError(
        "Failed to construct 'FormDataEvent': The provided value is not of type " +
          "'FormDataEventInit'.",
      );
    }
    const formData: unknown = init == null ? undefined : Reflect.get(init, "formData");
    if (formData === undefined || formData === null) throw new TypeError(REQUIRED_FORM_DATA);
    if (!(formData instanceof FormData)) throw new TypeError(CONVERT_FORM_DATA);
    this.#formData = formData;
  }

  get formData(): Idl.FormData {
    return this.#formData;
  }
}

finalizeInterface(
  KsFormDataEvent,
  idlInterfaceMeta("FormDataEvent", { parent: KsEvent, brandAttrs: true }),
);

export { FormData, KsFormDataEvent };
