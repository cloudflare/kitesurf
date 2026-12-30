// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Gives the elements of parsed documents the members of the page's HTML interfaces, from the
// reflections and accessors that page elements have.

import { HTML_NS } from "./constants.js";
import { ksInternals } from "./internals.js";
import { Element } from "./element/element.js";
import {
  htmlParseInteger,
  booleanReflection,
  reflectionsOf,
  stringReflection,
  urlReflection,
  type AttributeMethods,
  type Reflection,
} from "./element/reflect.js";
import {
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLBaseElement,
  HTMLFrameElement,
  HTMLLinkElement,
  HTMLScriptElement,
  HTMLSourceElement,
  HTMLTitleElement,
  HTMLTrackElement,
} from "./element/html-classes.js";
import { HTMLElement } from "./element/html-element.js";
import { HTMLEmbedElement, HTMLIFrameElement } from "./element/embedded.js";
import { HTMLButtonElement } from "./element/forms/button.js";
import { HTMLFieldSetElement, HTMLLegendElement } from "./element/forms/fieldset.js";
import { HTMLFormElement } from "./element/forms/form.js";
import { HTMLInputElement } from "./element/forms/input.js";
import { HTMLLabelElement } from "./element/forms/label.js";
import { HTMLMeterElement, HTMLProgressElement } from "./element/forms/meter.js";
import { HTMLOutputElement } from "./element/forms/output.js";
import {
  HTMLOptGroupElement,
  HTMLOptionElement,
  HTMLSelectElement,
} from "./element/forms/select.js";
import { HTMLTextAreaElement } from "./element/forms/textarea.js";
import { HTMLImageElement } from "./element/image.js";
import { HTMLAudioElement, HTMLMediaElement, HTMLVideoElement } from "./element/media.js";
import { resolveElementClass } from "./element/resolve.js";
import {
  HTMLTableCellElement,
  HTMLTableElement,
  HTMLTableRowElement,
  HTMLTableSectionElement,
} from "./element/table.js";
import { customShapes, formBehindProxy, parsedClasses } from "./registries.js";
import { shareMember } from "./webidl.js";
import type { ParsedElement } from "./parser.js";

type ParsedClass = typeof ParsedElement;
type ElementNames = Pick<ParsedElement, "localName" | "namespaceURI">;
interface PageInterface<P extends object = object> {
  readonly prototype: P;
}

// A form without an action submits to its document's URL.
// https://html.spec.whatwg.org/#dom-fs-action
const actionReflection: Reflection = (attributes) => {
  const url = urlReflection("action")(attributes);
  return {
    get(this: Element) {
      return attributes.get.call(this, "action") ? url.get?.call(this) : this.ownerDocument?.URL;
    },
    set: url.set,
  };
};

// Nothing lays a parsed image out or loads it, which leaves its attribute.
// The page's accessor asks the layout of the node with that id.
const dimensionReflection =
  (name: string): Reflection =>
  (attributes) => ({
    get(this: Element) {
      return Math.max(htmlParseInteger(attributes.get.call(this, name) ?? "") ?? 0, 0);
    },
    set(this: Element, value) {
      attributes.set.call(this, name, String(value >>> 0));
    },
  });

// What a member says of an image that nobody loads.
// The page asks the layout for these too.
const fixedValue =
  (value: unknown): Reflection =>
  () => ({ get: () => value });

// The page reflects these by hand, through the methods of page elements.
// Its other reflections are in the table that reflect.ts keeps.
const BY_HAND: ReadonlyArray<[page: PageInterface, name: string, reflection: Reflection]> = [
  [HTMLElement, "hidden", booleanReflection("hidden")],
  [HTMLFormElement, "action", actionReflection],
  [HTMLFormElement, "name", stringReflection("name")],
  [HTMLFormElement, "target", stringReflection("target")],
  [HTMLIFrameElement, "srcdoc", stringReflection("srcdoc")],
  [HTMLImageElement, "complete", fixedValue(true)],
  [HTMLImageElement, "currentSrc", fixedValue("")],
  [HTMLImageElement, "naturalHeight", fixedValue(0)],
  [HTMLImageElement, "naturalWidth", fixedValue(0)],
  [HTMLImageElement, "height", dimensionReflection("height")],
  [HTMLImageElement, "width", dimensionReflection("width")],
  [HTMLScriptElement, "async", booleanReflection("async")],
  [HTMLScriptElement, "type", stringReflection("type")],
  [HTMLAnchorElement, "href", urlReflection("href")],
  [HTMLAreaElement, "href", urlReflection("href")],
  [HTMLBaseElement, "href", urlReflection("href")],
  [HTMLLinkElement, "href", urlReflection("href")],
  [HTMLEmbedElement, "src", urlReflection("src")],
  [HTMLFrameElement, "src", urlReflection("src")],
  [HTMLIFrameElement, "src", urlReflection("src")],
  [HTMLImageElement, "src", urlReflection("src")],
  [HTMLMediaElement, "src", urlReflection("src")],
  [HTMLScriptElement, "src", urlReflection("src")],
  [HTMLSourceElement, "src", urlReflection("src")],
  [HTMLTrackElement, "src", urlReflection("src")],
];

const URL_PARTS = [
  "protocol",
  "username",
  "password",
  "host",
  "hostname",
  "port",
  "pathname",
  "search",
  "hash",
  "origin",
] as const;

interface Shared {
  page: PageInterface;
  source: object;
  names: readonly string[];
}

const share = <P extends object>(
  page: PageInterface<P>,
  ...names: ReadonlyArray<keyof P & string>
): Shared => ({ page, source: page.prototype, names });

const shareOfElement = (page: PageInterface, name: keyof Element & string): Shared => ({
  page,
  source: Element.prototype,
  names: [name],
});

// Members that need nothing of the page: they use other members of the element, or state that a
// parsed node is its own key for. One that reads the page by an id must not be here.
const SHARED: readonly Shared[] = [
  share(
    HTMLElement,
    "accessKey",
    "accessKeyLabel",
    "contentEditable",
    "isContentEditable",
    "nonce",
    "writingSuggestions",
  ),
  share(HTMLAnchorElement, ...URL_PARTS),
  share(HTMLAreaElement, ...URL_PARTS),
  shareOfElement(HTMLAnchorElement, "relList"),
  shareOfElement(HTMLAreaElement, "relList"),
  shareOfElement(HTMLLinkElement, "relList"),
  shareOfElement(HTMLLinkElement, "sizes"),
  shareOfElement(HTMLIFrameElement, "sandbox"),
  shareOfElement(HTMLOutputElement, "htmlFor"),
  share(HTMLScriptElement, "text"),
  share(HTMLTitleElement, "text"),
  share(
    HTMLButtonElement,
    "autofocus",
    "disabled",
    "form",
    "formAction",
    "labels",
    "name",
    "type",
    "value",
  ),
  share(HTMLFieldSetElement, "disabled", "elements", "form", "name", "type"),
  share(HTMLFormElement, "elements", "encoding", "length", "namedItem"),
  share(
    HTMLInputElement,
    "autocomplete",
    "autofocus",
    "checked",
    "defaultChecked",
    "defaultValue",
    "disabled",
    "form",
    "formAction",
    "indeterminate",
    "labels",
    "list",
    "max",
    "min",
    "multiple",
    "name",
    "pattern",
    "placeholder",
    "readOnly",
    "required",
    "step",
    "type",
    "value",
    "valueAsDate",
    "valueAsNumber",
  ),
  share(HTMLLabelElement, "control", "form", "htmlFor"),
  share(HTMLLegendElement, "form"),
  share(HTMLMeterElement, "high", "labels", "low", "max", "min", "optimum", "value"),
  share(HTMLOptGroupElement, "disabled", "label"),
  share(
    HTMLOptionElement,
    "defaultSelected",
    "disabled",
    "form",
    "index",
    "label",
    "selected",
    "text",
    "value",
  ),
  share(HTMLOutputElement, "defaultValue", "form", "labels", "name", "type", "value"),
  share(HTMLProgressElement, "labels", "max", "position", "value"),
  share(
    HTMLSelectElement,
    "add",
    "autocomplete",
    "disabled",
    "form",
    "item",
    "labels",
    "length",
    "multiple",
    "name",
    "namedItem",
    "options",
    "remove",
    "required",
    "selectedIndex",
    "selectedOptions",
    "type",
    "value",
  ),
  share(
    HTMLTextAreaElement,
    "autocomplete",
    "autofocus",
    "defaultValue",
    "disabled",
    "form",
    "labels",
    "name",
    "placeholder",
    "readOnly",
    "required",
    "textLength",
    "type",
    "value",
    "wrap",
  ),
  share(
    HTMLTableElement,
    "caption",
    "createCaption",
    "createTBody",
    "createTFoot",
    "createTHead",
    "deleteCaption",
    "deleteRow",
    "deleteTFoot",
    "deleteTHead",
    "insertRow",
    "rows",
    "tBodies",
    "tFoot",
    "tHead",
  ),
  share(HTMLTableSectionElement, "deleteRow", "insertRow", "rows"),
  share(HTMLTableRowElement, "cells", "deleteCell", "insertCell", "rowIndex", "sectionRowIndex"),
  share(HTMLTableCellElement, "cellIndex"),
];

const attributeMethodsOf = ({ prototype }: ParsedClass): AttributeMethods => ({
  get: prototype.getAttribute,
  set: prototype.setAttribute,
  has: prototype.hasAttribute,
  remove: prototype.removeAttribute,
});

// What a page can read off a node to learn its interface.
// Both say the page's, as the parsed class is nothing that it knows.
function showInterface(target: object, page: object): void {
  for (const key of ["constructor", Symbol.toStringTag]) {
    const shown = Object.getOwnPropertyDescriptor(page, key);
    if (shown) Object.defineProperty(target, key, shown);
  }
}

const classes = new Map<object, ParsedClass>();

// The page's audio and video copy the members of a media element, where the standard has them
// inherit those.
function parentInterface(page: PageInterface): PageInterface {
  if (page === HTMLAudioElement || page === HTMLVideoElement) return HTMLMediaElement;
  return Object.getPrototypeOf(page);
}

// A class is made when a document first has such an element. Its members come from the page's
// prototype, and it extends the class for the interface that the page's extends.
function classFor(base: ParsedClass, page: PageInterface): ParsedClass {
  if (page === Element) return base;
  const known = classes.get(page);
  if (known) return known;
  const made = class extends classFor(base, parentInterface(page)) {};
  const { prototype } = made;
  const attributes = attributeMethodsOf(base);
  const define = (name: PropertyKey, reflection: Reflection): void => {
    const accessor = reflection(attributes);
    Object.defineProperty(prototype, name, { configurable: true, enumerable: true, ...accessor });
  };
  for (const { source, names } of SHARED.filter((shared) => shared.page === page)) {
    for (const name of names) shareMember(source, name, prototype);
  }
  for (const [name, reflection] of reflectionsOf(page.prototype)) define(name, reflection);
  for (const [owner, name, reflection] of BY_HAND) if (owner === page) define(name, reflection);
  showInterface(prototype, page.prototype);
  classes.set(page, made);
  parsedClasses.set(page, made);
  return made;
}

// The class for a parsed element with this name. Elements outside HTML share the base.
// Its methods are all that they have.
export function parsedClassFor(
  base: ParsedClass,
  localName: string,
  namespaceURI: string | null,
): ParsedClass {
  if (namespaceURI !== HTML_NS) return base;
  return classFor(base, resolveElementClass(localName, namespaceURI));
}

const classPrototypes = new Map<object, object>();

// A custom element that a script moves here keeps the members of its class, before those of a
// parsed element. The prototype of the class itself leads to the page's members.
function withClassMembers(own: object | null, page: object, members: object): object {
  // Scripts know HTMLElement as a class over the shim's, which adds nothing for a parsed element.
  // The interfaces extend that one.
  const { prototype: publicBase } = Object.getPrototypeOf(HTMLAnchorElement);
  if (own === null || own === page || own === publicBase) return members;
  const known = classPrototypes.get(own);
  if (known) return known;
  const base = withClassMembers(Object.getPrototypeOf(own), page, members);
  const made: object = Object.create(base, Object.getOwnPropertyDescriptors(own));
  classPrototypes.set(own, made);
  parsedClasses.set(own.constructor, { prototype: made });
  return made;
}

// The prototype for the wrapper of a page node that a script moves into a parsed document. Only a
// custom element needs more than the parsed class.
export function movedPrototype(
  wrapper: object,
  { prototype: members }: ParsedClass,
  { localName, namespaceURI }: ElementNames,
): object {
  if (!ksInternals.releaseUpgraded?.(wrapper)) return members;
  const page: object = Object.getPrototypeOf(wrapper);
  customShapes.set(formBehindProxy(wrapper), { page, members });
  return withClassMembers(page, resolveElementClass(localName, namespaceURI).prototype, members);
}
