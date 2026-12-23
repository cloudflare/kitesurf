// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Collects successful form controls and encodes URL-encoded or multipart submissions.

import { elementDocument, ksGlobal } from "../../state.js";
import {
  encodeHtmlBytes,
  urlencodedSerialize,
  encodingForLabel,
  outputEncoding,
  characterSetOf,
} from "../../text-encoding.js";
import { fileInputFiles, binaryString } from "../../file-input.js";
import { inputTypeOf } from "./input-state.js";
import { isDisabledInFormContext } from "./listed.js";
import { selectedOptionsOf, isOptionEffectivelyDisabled } from "./select-options.js";
import { Element, elementAttributes } from "../element.js";
import { formBehindProxy } from "../../registries.js";
import { KsEvent } from "../../events/event.js";
import type { HTMLFormElement } from "./form.js";
import type { HTMLInputElement } from "./input.js";
import { htmlTagOf, isHtmlTag } from "../html-tag.js";
import { compareTreeOrder, resolveFormOwner } from "./listed.js";
import type { HTMLButtonElement } from "./button.js";
import type * as Idl from "../../idl/types.generated.js";

type SubmissionFile = File & { __ksBits?: string };
type SubmissionEntry = [name: string, value: string | SubmissionFile];

export interface SubmissionFormData {
  append(name: string, value: string | Blob, filename?: string): void;
  entries(): IterableIterator<[string, string | File]>;
}

type FormDataFactory = () => SubmissionFormData;
let formDataFactory: FormDataFactory | null = null;
function setFormDataFactory(factory: FormDataFactory | null): void {
  formDataFactory = factory;
}

// The realm registers the shim's FormDataEvent; this module only sets the members the event
// carries, and its FormData is the same instance the event constructor validates.
type FormDataEventInitLike = Idl.EventInit & { readonly formData: SubmissionFormData };
type FormDataEventCtor = new (type: string, init: FormDataEventInitLike) => KsEvent;

// FormDataEvent lives in events/web-events.ts, which imports form-data.ts: taking it through a
// registration seam (or the installed global) keeps submission.ts out of that cycle.
let formDataEventCtor: FormDataEventCtor | null = null;
function setFormDataEventConstructor(ctor: FormDataEventCtor | null): void {
  formDataEventCtor = ctor;
}

function formDataEventConstructor(): FormDataEventCtor | null {
  if (formDataEventCtor) return formDataEventCtor;
  const installed: unknown = Reflect.get(ksGlobal, "FormDataEvent");
  if (typeof installed !== "function") return null;
  formDataEventCtor = installed as FormDataEventCtor;
  return formDataEventCtor;
}

function createFormDataEvent(formData: SubmissionFormData): KsEvent {
  const ctor = formDataEventConstructor();
  if (ctor) return new ctor("formdata", { bubbles: true, cancelable: false, formData });
  // Before the interface is installed, keep the event shape a listener reads.
  const event = new KsEvent("formdata", { bubbles: true, cancelable: false }) as KsEvent & {
    formData: SubmissionFormData;
  };
  event.formData = formData;
  return event;
}

const SURROGATE_RE = /[\uD800-\uDFFF]/;
// UTF-8 cannot encode an unpaired surrogate, so the round trip replaces it with U+FFFD, which is
// exactly WebIDL's USVString conversion. ignoreBOM keeps a leading U+FEFF in the text.
const usvEncoder = new TextEncoder();
const usvDecoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: true });

// https://webidl.spec.whatwg.org/#idl-USVString
function toUsvString(value: string): string {
  if (!SURROGATE_RE.test(value)) return value;
  return usvDecoder.decode(usvEncoder.encode(value));
}

// Entry-list construction keeps newlines as they are; encoding normalizes them.
function normalizeLineBreaksCrlf(value: string): string {
  if (value.indexOf("\r") === -1 && value.indexOf("\n") === -1) return value;
  return value.replace(/\r\n|\r|\n/g, "\r\n");
}

type SubmitButton = HTMLButtonElement | HTMLInputElement;

// HTML §4.10.3: a submitter is a button with the submit state or an input with the submit or
// image state. Reading the tag keeps this independent of the page-patchable constructors.
function submitButtonOf(value: unknown): SubmitButton | null {
  const tag = htmlTagOf(value);
  if (tag === "button") {
    const button = value as HTMLButtonElement;
    return Reflect.get(button, "type") === "submit" ? button : null;
  }
  if (tag === "input") {
    const input = value as HTMLInputElement;
    const type = inputTypeOf(input);
    return type === "submit" || type === "image" ? input : null;
  }
  return null;
}

type FormAssociatedValue =
  | { readonly kind: "string"; readonly value: string }
  | { readonly kind: "file"; readonly value: File }
  | { readonly kind: "entries"; readonly entries: ReadonlyArray<[string, string | File]> };
const formAssociatedValues = new WeakMap<object, FormAssociatedValue>();

function setFormAssociatedValue(element: object, value: FormAssociatedValue | null): void {
  if (value === null) formAssociatedValues.delete(element);
  else formAssociatedValues.set(element, value);
}

// The dirname entry's value is the control's directionality. Only these input
// types submit it; the rest still have a directionality but no dirname entry.
// https://html.spec.whatwg.org/#submitting-element-directionality:-the-dirname-attribute
const DIRNAME_INPUT_TYPES = new Set([
  "hidden",
  "text",
  "search",
  "tel",
  "url",
  "email",
  "password",
  "submit",
]);

const RTL_STRONG_RE = /[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]/;
const LTR_STRONG_RE =
  /[A-Za-z\u00C0-\u02AF\u0370-\u058F\u0900-\u1FFF\u2C00-\uD7FF\uF900-\uFAFF\uFF21-\uFF3A\uFF41-\uFF5A]/;

function firstStrongDirection(text: string): "ltr" | "rtl" {
  for (const character of text) {
    if (RTL_STRONG_RE.test(character)) return "rtl";
    if (LTR_STRONG_RE.test(character)) return "ltr";
  }
  return "ltr";
}

function explicitDirectionality(element: Element): "ltr" | "rtl" | "auto" | null {
  const raw = element.getAttribute("dir");
  if (raw === null) return null;
  const direction = raw.toLowerCase();
  if (direction === "ltr" || direction === "rtl" || direction === "auto") return direction;
  return null;
}

function controlText(control: Element): string {
  if (isHtmlTag(control, "input") || isHtmlTag(control, "textarea")) return control.value;
  return control.textContent ?? "";
}

function directionalityOf(control: Element): "ltr" | "rtl" {
  // Telephone inputs are ltr when dir is undefined, regardless of ancestors.
  if (
    isHtmlTag(control, "input") &&
    inputTypeOf(control) === "tel" &&
    explicitDirectionality(control) === null
  ) {
    return "ltr";
  }
  let element: Element | null = control;
  let hops = 0;
  while (element && hops++ < 64) {
    const direction = explicitDirectionality(element);
    if (direction === "ltr" || direction === "rtl") return direction;
    if (direction === "auto") {
      const text = element === control ? controlText(control) : controlText(element);
      return firstStrongDirection(text);
    }
    element = element.parentElement;
  }
  return "ltr";
}

function dirnameEntry(control: Element): [string, string] | null {
  const dirname = control.getAttribute("dirname");
  if (!dirname) return null;
  if (isHtmlTag(control, "input")) {
    if (!DIRNAME_INPUT_TYPES.has(inputTypeOf(control))) return null;
  } else if (!isHtmlTag(control, "textarea")) {
    return null;
  }
  return [dirname, directionalityOf(control)];
}

// One entry of the entry list under construction: FormData stores objects, submissions tuples.
type EntrySink = (name: string, value: string | File) => void;

function pushDirnameEntry(push: EntrySink, control: Element): void {
  const entry = dirnameEntry(control);
  if (entry) push(toUsvString(entry[0]), entry[1]);
}

function imageSubmitterOf(submitter: unknown): Element | null {
  if (!isHtmlTag(submitter, "input") || inputTypeOf(submitter) !== "image") return null;
  return submitter;
}

// The value a hidden _charset_ control submits: "UTF-8" for a FormData, the form's encoding
// when the entry list is encoded for submission.
function pushInputEntries(
  push: EntrySink,
  input: HTMLInputElement,
  name: string,
  submitter: unknown,
  charset: string,
): void {
  const type = inputTypeOf(input);
  if (type === "checkbox" || type === "radio") {
    if (input.checked) push(name, toUsvString(input.value));
    return;
  }
  if (type === "submit" || type === "reset" || type === "button") {
    if (input !== submitter) return;
    push(name, toUsvString(input.value));
    if (type === "submit") pushDirnameEntry(push, input);
    return;
  }
  if (type === "hidden" && name.toLowerCase() === "_charset_") {
    push(name, charset);
    pushDirnameEntry(push, input);
    return;
  }
  if (type === "file") {
    const files = fileInputFiles.get(input._id) || [];
    // HTML §4.10.21.4 step 5.8: an empty file input still contributes an empty File.
    if (files.length === 0) {
      push(name, new ksGlobal.File([], "", { type: "application/octet-stream" }));
    } else for (const file of files) push(name, file);
    return;
  }
  push(name, toUsvString(input.value));
  pushDirnameEntry(push, input);
}

// One successful control's entries. Fieldset, object and output are listed but submit nothing.
function pushControlEntries(
  push: EntrySink,
  control: Element,
  name: string,
  submitter: unknown,
  charset: string,
): void {
  if (isDisabledInFormContext(control)) return;
  if (isHtmlTag(control, "input")) {
    pushInputEntries(push, control, name, submitter, charset);
    return;
  }
  if (isHtmlTag(control, "textarea")) {
    push(name, toUsvString(control.value));
    pushDirnameEntry(push, control);
    return;
  }
  if (isHtmlTag(control, "select")) {
    for (const option of selectedOptionsOf(control)) {
      if (!isOptionEffectivelyDisabled(option)) push(name, toUsvString(option.value));
    }
    return;
  }
  if (isHtmlTag(control, "button") && control === submitter) {
    push(name, toUsvString(control.value));
  }
}

// Guards the formdata event against re-entry when a listener constructs another
// FormData for the same form.
const constructingEntryList = new WeakSet<object>();

function beginFormDataConstruction(form: object): boolean {
  if (constructingEntryList.has(form)) return false;
  constructingEntryList.add(form);
  return true;
}

function endFormDataConstruction(form: object): void {
  constructingEntryList.delete(form);
}

// The event sees the user-agent entries and any entry a listener appends to
// event.formData becomes part of the submission.
// https://html.spec.whatwg.org/#constructing-form-data-set
function dispatchFormDataEvent(
  form: HTMLFormElement,
  initial: SubmissionEntry[],
): SubmissionEntry[] | null {
  // HTML §4.10.21.4 step 1: a running construction aborts the new one instead of nesting it.
  const key = formBehindProxy(form);
  if (!beginFormDataConstruction(key)) return null;
  try {
    const factory = formDataFactory;
    if (!factory) return initial;
    const formData = factory();
    for (const [name, value] of initial) formData.append(name, value);
    dispatchFormDataEventTo(key, formData);
    const entries: SubmissionEntry[] = [];
    for (const [name, value] of formData.entries()) entries.push([name, value]);
    return entries;
  } finally {
    endFormDataConstruction(key);
  }
}

// Shared with FormData's constructor, which supplies its own storage as event.formData.
function dispatchFormDataEventTo(form: object, formData: SubmissionFormData): void {
  try {
    const target = formBehindProxy(form);
    const dispatch: unknown = Reflect.get(target, "dispatchEvent");
    // `this` stays the page-visible form, as it was for the old KsEvent dispatch.
    if (typeof dispatch === "function")
      Reflect.apply(dispatch, form, [createFormDataEvent(formData)]);
  } catch {}
}

interface QuerySelectorTree {
  querySelectorAll(selector: string): Iterable<unknown>;
}

// A document, detached document or shadow root queries only its own tree.
function isQuerySelectorTree(root: object): root is QuerySelectorTree {
  return typeof Reflect.get(root, "querySelectorAll") === "function";
}

// Form-associated custom elements contribute the value set through
// ElementInternals.setFormValue. They are not in form.elements, so collect the ones this
// form owns: its descendants plus the controls that associate through its ID, as
// form.elements does. They merge into the entry list in tree order.
function formAssociatedControlsFor(form: HTMLFormElement): Element[] {
  const behind = formBehindProxy(form);
  const controls: Element[] = [];
  const seen = new Set<Element>();
  const collect = (candidate: unknown) => {
    if (!(candidate instanceof Element) || seen.has(candidate)) return;
    seen.add(candidate);
    if (!formAssociatedValues.has(candidate)) return;
    const owner = resolveFormOwner(candidate);
    if (owner === null || formBehindProxy(owner) !== behind) return;
    controls.push(candidate);
  };
  try {
    for (const candidate of behind.querySelectorAll("*")) collect(candidate);
  } catch {}
  try {
    const root = behind.getRootNode();
    if (isQuerySelectorTree(root)) {
      for (const candidate of root.querySelectorAll("[form]")) collect(candidate);
    }
  } catch {}
  controls.sort(compareTreeOrder);
  return controls;
}

// One control's submission entries. A form-associated custom element whose form owner is
// another form, or that is disabled, contributes nothing.
function formAssociatedEntriesFor(control: Element): SubmissionEntry[] {
  const entries: SubmissionEntry[] = [];
  const value = formAssociatedValues.get(control);
  if (!value) return entries;
  if (isDisabledInFormContext(control)) return entries;
  if (value.kind === "entries") {
    for (const [name, entryValue] of value.entries) {
      entries.push([
        toUsvString(name),
        typeof entryValue === "string" ? toUsvString(entryValue) : entryValue,
      ]);
    }
    return entries;
  }
  const name = control.getAttribute("name");
  if (!name) return entries;
  entries.push([
    toUsvString(name),
    value.kind === "string" ? toUsvString(value.value) : value.value,
  ]);
  return entries;
}

// form.elements excludes <input type=image>, but a submission still needs the image submitter's
// coordinates in tree order, so put it back among the controls here.
function submissionControlsFor(form: HTMLFormElement, submitter: unknown): Element[] {
  const els = formBehindProxy(form).elements;
  const image = imageSubmitterOf(submitter);
  const controls: Element[] = [];
  let placed = image === null;
  for (let i = 0; i < els.length; i++) {
    const el: unknown = els[i];
    if (!(el instanceof Element)) continue;
    if (!placed && image !== null && compareTreeOrder(image, el) < 0) {
      controls.push(image);
      placed = true;
    }
    controls.push(el);
  }
  if (!placed && image !== null) controls.push(image);
  return controls;
}

// HTML "Constructing the entry list": the form's successful controls in tree order, with
// form-associated custom elements merged in where they sit. FormData's constructor collects the
// same list with its own storage, so the entries go through the caller's sink.
function pushFormEntries(
  form: HTMLFormElement,
  submitter: unknown,
  charset: string,
  push: EntrySink,
): void {
  const associated = formAssociatedControlsFor(form);
  let nextAssociated = 0;
  // Emit each form-associated control before the next native control in tree order.
  const appendAssociatedBefore = (control: Element) => {
    while (nextAssociated < associated.length) {
      const candidate = associated[nextAssociated];
      if (!candidate) return;
      if (compareTreeOrder(candidate, control) >= 0) return;
      for (const [name, value] of formAssociatedEntriesFor(candidate)) push(name, value);
      nextAssociated++;
    }
  };
  // The form behind the proxy: a control named "elements" must not hide the controls.
  for (const control of submissionControlsFor(form, submitter)) {
    appendAssociatedBefore(control);
    if (isDisabledInFormContext(control)) continue;
    const rawName = control.getAttribute("name");
    // HTML §4.10.22.4: an image submitter emits x/y coordinates even when its name is empty. It
    // contributes no value and is not in form.elements, so its entries go in tree order here.
    if (isHtmlTag(control, "input") && control === submitter && inputTypeOf(control) === "image") {
      const prefix = rawName ? rawName + "." : "";
      push(toUsvString(prefix + "x"), "0");
      push(toUsvString(prefix + "y"), "0");
      continue;
    }
    if (!rawName) continue;
    pushControlEntries(push, control, toUsvString(rawName), submitter, charset);
  }
  while (nextAssociated < associated.length) {
    const candidate = associated[nextAssociated];
    if (!candidate) break;
    for (const [name, value] of formAssociatedEntriesFor(candidate)) {
      push(name, value);
    }
    nextAssociated++;
  }
}

function collectFormEntries(
  form: HTMLFormElement,
  submitter: unknown,
  encoding: string,
): SubmissionEntry[] | null {
  const entries: SubmissionEntry[] = [];
  pushFormEntries(form, submitter, encoding, (name, value) => entries.push([name, value]));
  return dispatchFormDataEvent(form, entries);
}

const isFileEntry = (v: unknown): v is SubmissionFile =>
  typeof v === "object" &&
  v !== null &&
  "name" in v &&
  typeof v.name === "string" &&
  "size" in v &&
  typeof v.size === "number" &&
  "arrayBuffer" in v &&
  typeof v.arrayBuffer === "function";
function multipartEscape(s: unknown) {
  return String(s).replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
}
function sanitizeMimeType(t: unknown) {
  const s = String(t || "").replace(
    /[^\x21\x23-\x27\x2A\x2B\x2D-\x2E\x30-\x39\x41-\x5A\x5E-\x7E\/=; \t]/g,
    "",
  );
  return s || "application/octet-stream";
}
const _KsGetRandomValues = (() => {
  // Capture the page-mutable crypto method before page code can replace it.
  const c = ksGlobal.crypto;
  const fn = c && c.getRandomValues;
  return fn ? fn.bind(c) : null;
})();
function generateMultipartBoundary() {
  const bytes = new Uint8Array(18);
  if (_KsGetRandomValues) _KsGetRandomValues(bytes);
  let hex = "";
  for (const byte of bytes) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return "----kitesurfFormBoundary" + hex;
}
// Capture TextEncoder before page code can replace the global constructor.
const _MPEncoder = new ksGlobal.TextEncoder();
function encodeFormBody(
  enctype: string,
  entries: readonly SubmissionEntry[],
  encoding: string,
): { body: string; contentType: string } {
  // The parent decodes this JSON string one code unit at a time to recover request bytes.
  const toLatin1Wire = (s: string): string =>
    binaryString(encodeHtmlBytes(encoding, s) ?? _MPEncoder.encode(s));
  if (enctype === "text/plain") {
    let body = "";
    for (const [n, v] of entries) {
      const value = normalizeLineBreaksCrlf(isFileEntry(v) ? v.name : v);
      body += toLatin1Wire(`${normalizeLineBreaksCrlf(n)}=${value}\r\n`);
    }
    return { body, contentType: "text/plain" };
  }
  if (enctype === "multipart/form-data") {
    const boundary = generateMultipartBoundary();
    let body = "";
    for (const [n, v] of entries) {
      const name = multipartEscape(normalizeLineBreaksCrlf(n));
      if (isFileEntry(v)) {
        const bits = typeof v.__ksBits === "string" ? v.__ksBits : "";
        // A filename is escaped as-is: its newlines are not normalized to CRLF.
        body += toLatin1Wire(
          `--${boundary}\r\n` +
            `Content-Disposition: form-data; name="${name}"; filename="${multipartEscape(v.name)}"\r\n` +
            `Content-Type: ${sanitizeMimeType(v.type)}\r\n\r\n`,
        );
        body += bits;
        body += toLatin1Wire("\r\n");
      } else {
        body += toLatin1Wire(
          `--${boundary}\r\n` +
            `Content-Disposition: form-data; name="${name}"\r\n\r\n` +
            `${normalizeLineBreaksCrlf(v)}\r\n`,
        );
      }
    }
    body += toLatin1Wire(`--${boundary}--\r\n`);
    return { body, contentType: `multipart/form-data; boundary=${boundary}` };
  }
  return {
    body: urlencodedSerialize(formStringEntries(entries), encoding),
    contentType: "application/x-www-form-urlencoded",
  };
}

// The urlencoded serializer normalizes newlines in names and values, including a File's name.
function formStringEntries(entries: readonly SubmissionEntry[]): Array<[string, string]> {
  return entries.map(([n, v]) => [
    normalizeLineBreaksCrlf(n),
    normalizeLineBreaksCrlf(isFileEntry(v) ? v.name : v),
  ]);
}

function formEncoding(form: HTMLFormElement): string {
  const accept = elementAttributes.get.call(form, "accept-charset");
  if (accept) {
    for (const token of accept.split(/[\t\n\f\r ]+/)) {
      if (!token) continue;
      const encoding = encodingForLabel(token);
      if (encoding) return outputEncoding(encoding);
    }
  }
  return outputEncoding(characterSetOf(form));
}

function namedTargetIframe(form: HTMLFormElement, name: string): Element | null {
  const doc = elementDocument(form);
  if (typeof doc.getElementsByTagName !== "function") return null;
  const frames = doc.getElementsByTagName("iframe");
  for (let i = 0; i < frames.length; i++) {
    const frame = frames[i];
    if (frame && frame.getAttribute("name") === name) return frame;
  }
  return null;
}

export {
  beginFormDataConstruction,
  collectFormEntries,
  dirnameEntry,
  directionalityOf,
  dispatchFormDataEventTo,
  encodeFormBody,
  endFormDataConstruction,
  formEncoding,
  formStringEntries,
  namedTargetIframe,
  normalizeLineBreaksCrlf,
  pushFormEntries,
  setFormAssociatedValue,
  setFormDataEventConstructor,
  setFormDataFactory,
  submitButtonOf,
  toUsvString,
};
export type { FormAssociatedValue, SubmissionEntry, SubmitButton };
