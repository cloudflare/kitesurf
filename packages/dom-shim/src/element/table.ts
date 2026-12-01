// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements table-related HTML element classes and their row, cell, and caption helpers.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import type { Element } from "./element.js";
import { makeHtmlCollection, elementDocument } from "../state.js";
import { HTML_NS } from "../constants.js";
import { getInternalState } from "../internal-state.js";
import {
  defineReflectedStringNullEmpty,
  defineReflectedString,
  defineReflectedEnum,
  defineClampedLong,
  defineReflectedBoolean,
} from "./reflect.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";
import { HTMLTableCaptionElement, HTMLTableColElement } from "./html-classes.js";

type TableCaptionElement = InstanceType<typeof HTMLTableCaptionElement>;

// The reflections below the classes install these. align is installed by
// tag-attributes.ts.
interface HTMLTableElement extends Pick<
  Idl.HTMLTableElement,
  | "align"
  | "bgColor"
  | "border"
  | "cellPadding"
  | "cellSpacing"
  | "frame"
  | "rules"
  | "summary"
  | "width"
> {}
interface HTMLTableSectionElement extends Pick<
  Idl.HTMLTableSectionElement,
  "align" | "ch" | "chOff" | "vAlign"
> {}
interface HTMLTableRowElement extends Pick<
  Idl.HTMLTableRowElement,
  "align" | "bgColor" | "ch" | "chOff" | "vAlign"
> {}
interface HTMLTableCellElement extends Pick<
  Idl.HTMLTableCellElement,
  | "abbr"
  | "align"
  | "axis"
  | "bgColor"
  | "ch"
  | "chOff"
  | "colSpan"
  | "headers"
  | "height"
  | "noWrap"
  | "rowSpan"
  | "scope"
  | "vAlign"
  | "width"
> {}

// The owner document's createElement makes the new section, row or cell: the
// page document or a DetachedDocument, which wrap the HTML element with these
// classes. Only a page that replaced createElement can fail the check.
function created<T extends object>(cls: { prototype: T }, el: object, tag: string): T {
  if (!cls.prototype.isPrototypeOf(el)) {
    throw new TypeError(`createElement("${tag}") did not return a ${tag} element`);
  }
  return el as T;
}
function rangeError(method: string, index: number): DOMException {
  return new DOMException(method + ": index " + index + " out of range", "IndexSizeError");
}
// WebIDL long: ToInt32, with an omitted argument as the given default. `|` throws a
// TypeError for a BigInt where Number() would convert it.
function toLong(index: number | undefined, dflt: number): number {
  return index === undefined ? dflt : (index as number) | 0;
}

const ROW = ["tr"] as const;
const CELLS = ["td", "th"] as const;
const SECTIONS = ["thead", "tbody", "tfoot"] as const;

// The table model counts only HTML elements: a foreign tr or caption is not one.
function isHtml(el: Element, localName: string): boolean {
  return el.localName === localName && el.namespaceURI === HTML_NS;
}
function htmlChildren(parent: Element, names: readonly string[]): Element[] {
  const out: Element[] = [];
  for (const kid of Array.from<Element>(parent.children)) {
    if (kid.namespaceURI === HTML_NS && names.includes(kid.localName)) out.push(kid);
  }
  return out;
}
function firstHtmlChild(parent: Element, localName: string): Element | null {
  for (const kid of Array.from<Element>(parent.children)) {
    if (isHtml(kid, localName)) return kid;
  }
  return null;
}
// The table's rows: thead rows, then rows that are children of the table or a
// tbody, then tfoot rows. https://html.spec.whatwg.org/#dom-table-rows
function buildTableRows(table: Element): Element[] {
  const head: Element[] = [];
  const body: Element[] = [];
  const foot: Element[] = [];
  // No push(...rows): a spread call fails above about 120,000 arguments.
  const append = (out: Element[], section: Element) => {
    for (const r of htmlChildren(section, ROW)) out.push(r);
  };
  for (const kid of Array.from<Element>(table.children)) {
    if (kid.namespaceURI !== HTML_NS) continue;
    const name = kid.localName;
    if (name === "tr") body.push(kid);
    else if (name === "thead") append(head, kid);
    else if (name === "tbody") append(body, kid);
    else if (name === "tfoot") append(foot, kid);
  }
  return [...head, ...body, ...foot];
}
// rowIndex and sectionRowIndex read these per row, so each list is kept for one mutation
// sequence. Callers must not modify the returned array.
type RowsMemo = WeakMap<object, { seq: number; list: Element[] }>;
const tableRowsMemo: RowsMemo = new WeakMap();
const sectionRowsMemo: RowsMemo = new WeakMap();
function memoRows(memo: RowsMemo, owner: Element, build: (owner: Element) => Element[]) {
  const seq = getInternalState().mutationSeq | 0;
  const hit = memo.get(owner);
  if (hit && hit.seq === seq) return hit.list;
  const list = build(owner);
  memo.set(owner, { seq, list });
  return list;
}
function tableRows(table: Element): Element[] {
  return memoRows(tableRowsMemo, table, buildTableRows);
}
function sectionRows(section: Element): Element[] {
  return memoRows(sectionRowsMemo, section, (s) => htmlChildren(s, ROW));
}

// rows, tBodies and cells are [SameObject].
const rowsCollections = new WeakMap<object, Idl.HTMLCollection>();
const tBodiesCollections = new WeakMap<object, Idl.HTMLCollection>();
const cellsCollections = new WeakMap<object, Idl.HTMLCollection>();
function sameCollection(
  cache: WeakMap<object, Idl.HTMLCollection>,
  owner: object,
  getList: () => Element[],
): Idl.HTMLCollection {
  let coll = cache.get(owner);
  if (!coll) {
    coll = makeHtmlCollection(getList);
    cache.set(owner, coll);
  }
  return coll;
}

// deleteRow and deleteCell: -1 removes the last item, if any.
function deleteAt(method: string, items: Element[], index: number): void {
  if (index < -1 || index >= items.length) throw rangeError(method, index);
  const victim = index === -1 ? items[items.length - 1] : items[index];
  victim?.parentNode?.removeChild(victim);
}
// The section's and row's insertRow and insertCell.
function insertChildAt<T extends Element>(
  parent: Element,
  method: string,
  items: Element[],
  index: number,
  make: () => T,
): T {
  if (index < -1 || index > items.length) throw rangeError(method, index);
  const el = make();
  if (index === -1 || index === items.length) parent.appendChild(el);
  else parent.insertBefore(el, items[index]);
  return el;
}

// The caption, tHead and tFoot setters: null, or an element of the given interface.
function checkSetterValue<T extends object>(
  attr: string,
  cls: { prototype: T },
  value: unknown,
): T | null {
  if (value === null || value === undefined) return null;
  if (!cls.prototype.isPrototypeOf(value)) {
    throw new TypeError(
      `Failed to set the '${attr}' property on 'HTMLTableElement': the value is not of the right type.`,
    );
  }
  return value as T;
}
// A new thead goes before the first HTML child that is not a caption or colgroup.
// Skipping foreign children matches Blink. https://html.spec.whatwg.org/#dom-table-createthead
function theadSlot(table: Element): Element | null {
  for (const kid of Array.from<Element>(table.children)) {
    if (kid.namespaceURI !== HTML_NS) continue;
    if (kid.localName !== "caption" && kid.localName !== "colgroup") return kid;
  }
  return null;
}

type Caption = InstanceType<typeof HTMLTableCaptionElement>;

class HTMLTableElement extends HTMLElement implements Idl.HTMLTableElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLTableElement");
  }
  get caption(): Caption | null {
    return firstHtmlChild(this, "caption") as Caption | null;
  }
  set caption(value: Caption | null) {
    const caption = checkSetterValue("caption", HTMLTableCaptionElement, value);
    this.deleteCaption();
    if (caption) this.insertBefore(caption, this.firstChild);
  }
  createCaption(): Caption {
    const existing = this.caption;
    if (existing) return existing;
    const doc = elementDocument(this);
    const caption = created(HTMLTableCaptionElement, doc.createElement("caption"), "caption");
    this.insertBefore(caption, this.firstChild);
    return caption;
  }
  deleteCaption(): void {
    const caption = this.caption;
    if (caption) this.removeChild(caption);
  }
  get tHead(): HTMLTableSectionElement | null {
    return firstHtmlChild(this, "thead") as HTMLTableSectionElement | null;
  }
  set tHead(value: HTMLTableSectionElement | null) {
    const thead = checkSetterValue("tHead", HTMLTableSectionElement, value);
    if (thead && !isHtml(thead, "thead")) {
      throw new DOMException(
        "tHead: the new value is not a thead element",
        "HierarchyRequestError",
      );
    }
    this.deleteTHead();
    if (thead) this.insertBefore(thead, theadSlot(this));
  }
  createTHead(): HTMLTableSectionElement {
    const existing = this.tHead;
    if (existing) return existing;
    const doc = elementDocument(this);
    const thead = created(HTMLTableSectionElement, doc.createElement("thead"), "thead");
    this.insertBefore(thead, theadSlot(this));
    return thead;
  }
  deleteTHead(): void {
    const thead = this.tHead;
    if (thead) this.removeChild(thead);
  }
  get tFoot(): HTMLTableSectionElement | null {
    return firstHtmlChild(this, "tfoot") as HTMLTableSectionElement | null;
  }
  set tFoot(value: HTMLTableSectionElement | null) {
    const tfoot = checkSetterValue("tFoot", HTMLTableSectionElement, value);
    if (tfoot && !isHtml(tfoot, "tfoot")) {
      throw new DOMException(
        "tFoot: the new value is not a tfoot element",
        "HierarchyRequestError",
      );
    }
    this.deleteTFoot();
    if (tfoot) this.appendChild(tfoot);
  }
  createTFoot(): HTMLTableSectionElement {
    const existing = this.tFoot;
    if (existing) return existing;
    const doc = elementDocument(this);
    const tfoot = created(HTMLTableSectionElement, doc.createElement("tfoot"), "tfoot");
    this.appendChild(tfoot);
    return tfoot;
  }
  deleteTFoot(): void {
    const tfoot = this.tFoot;
    if (tfoot) this.removeChild(tfoot);
  }
  get tBodies(): Idl.HTMLCollection {
    return sameCollection(tBodiesCollections, this, () => htmlChildren(this, ["tbody"]));
  }
  // The new tbody goes right after the last tbody child, or at the end.
  createTBody(): HTMLTableSectionElement {
    const doc = elementDocument(this);
    const tbody = created(HTMLTableSectionElement, doc.createElement("tbody"), "tbody");
    const bodies = htmlChildren(this, ["tbody"]);
    const last = bodies[bodies.length - 1];
    this.insertBefore(tbody, last ? last.nextSibling : null);
    return tbody;
  }
  get rows(): Idl.HTMLCollection {
    return sameCollection(rowsCollections, this, () => tableRows(this));
  }
  // https://html.spec.whatwg.org/#dom-table-insertrow
  insertRow(index?: number): HTMLTableRowElement {
    const idx = toLong(index, -1);
    const rows = tableRows(this);
    if (idx < -1 || idx > rows.length) throw rangeError("insertRow", idx);
    const doc = elementDocument(this);
    const tr = created(HTMLTableRowElement, doc.createElement("tr"), "tr");
    if (rows.length === 0) {
      const bodies = htmlChildren(this, ["tbody"]);
      const last = bodies[bodies.length - 1];
      if (last) {
        last.appendChild(tr);
      } else {
        const tbody = created(HTMLTableSectionElement, doc.createElement("tbody"), "tbody");
        tbody.appendChild(tr);
        this.appendChild(tbody);
      }
    } else if (idx === -1 || idx === rows.length) {
      rows[rows.length - 1].parentNode?.appendChild(tr);
    } else {
      rows[idx].parentNode?.insertBefore(tr, rows[idx]);
    }
    return tr;
  }
  deleteRow(index: number): void {
    deleteAt("deleteRow", tableRows(this), toLong(index, 0));
  }
  get caption(): TableCaptionElement | null {
    const el = tableChild(this, "caption");
    return el ? created(HTMLTableCaptionElement, el, "caption") : null;
  }
  set caption(value: TableCaptionElement | null) {
    const existing = tableChild(this, "caption");
    if (value === null) {
      if (existing) this.removeChild(existing);
      return;
    }
    // WebIDL rejects anything that is not an HTMLTableCaptionElement with a
    // TypeError, including a foreign-namespace caption.
    if (!isTableElement(value, "caption")) {
      throw new TypeError("caption: value is not a caption element");
    }
    // The setter removes the old caption and inserts the new one as the first
    // node, so leading whitespace never stays in front of it.
    if (existing) this.removeChild(existing);
    this.insertBefore(value, this.firstChild);
  }
  createCaption(): TableCaptionElement {
    const existing = tableChild(this, "caption");
    if (existing) return created(HTMLTableCaptionElement, existing, "caption");
    const caption = created(
      HTMLTableCaptionElement,
      elementDocument(this).createElement("caption"),
      "caption",
    );
    this.insertBefore(caption, this.firstChild);
    return caption;
  }
  deleteCaption(): void {
    const existing = tableChild(this, "caption");
    if (existing) this.removeChild(existing);
  }
  get tHead(): HTMLTableSectionElement | null {
    const el = tableChild(this, "thead");
    return el ? created(HTMLTableSectionElement, el, "thead") : null;
  }
  set tHead(value: HTMLTableSectionElement | null) {
    const existing = tableChild(this, "thead");
    if (value === null) {
      if (existing) this.removeChild(existing);
      return;
    }
    assertTableSection(value, "thead", "tHead");
    if (existing) this.removeChild(existing);
    insertTableHead(this, value);
  }
  createTHead(): HTMLTableSectionElement {
    const existing = tableChild(this, "thead");
    if (existing) return created(HTMLTableSectionElement, existing, "thead");
    const head = created(
      HTMLTableSectionElement,
      elementDocument(this).createElement("thead"),
      "thead",
    );
    insertTableHead(this, head);
    return head;
  }
  deleteTHead(): void {
    const existing = tableChild(this, "thead");
    if (existing) this.removeChild(existing);
  }
  get tFoot(): HTMLTableSectionElement | null {
    const el = tableChild(this, "tfoot");
    return el ? created(HTMLTableSectionElement, el, "tfoot") : null;
  }
  set tFoot(value: HTMLTableSectionElement | null) {
    const existing = tableChild(this, "tfoot");
    if (value === null) {
      if (existing) this.removeChild(existing);
      return;
    }
    assertTableSection(value, "tfoot", "tFoot");
    if (existing) this.removeChild(existing);
    this.appendChild(value);
  }
  createTFoot(): HTMLTableSectionElement {
    const existing = tableChild(this, "tfoot");
    if (existing) return created(HTMLTableSectionElement, existing, "tfoot");
    const foot = created(
      HTMLTableSectionElement,
      elementDocument(this).createElement("tfoot"),
      "tfoot",
    );
    this.appendChild(foot);
    return foot;
  }
  deleteTFoot(): void {
    const existing = tableChild(this, "tfoot");
    if (existing) this.removeChild(existing);
  }
  get tBodies(): Idl.HTMLCollection {
    return makeHtmlCollection(() => {
      const out: Element[] = [];
      const kids = this.children;
      for (let i = 0; i < kids.length; i++) {
        if (isTableElement(kids[i], "tbody")) out.push(kids[i]);
      }
      return out;
    });
  }
  createTBody(): HTMLTableSectionElement {
    const body = created(
      HTMLTableSectionElement,
      elementDocument(this).createElement("tbody"),
      "tbody",
    );
    insertTableBody(this, body);
    return body;
  }
}

class HTMLTableSectionElement extends HTMLElement implements Idl.HTMLTableSectionElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLTableSectionElement");
  }
  get rows(): Idl.HTMLCollection {
    return sameCollection(rowsCollections, this, () => sectionRows(this));
  }
  insertRow(index?: number): HTMLTableRowElement {
    const doc = elementDocument(this);
    return insertChildAt(this, "insertRow", sectionRows(this), toLong(index, -1), () =>
      created(HTMLTableRowElement, doc.createElement("tr"), "tr"),
    );
  }
  deleteRow(index: number): void {
    deleteAt("deleteRow", sectionRows(this), toLong(index, 0));
  }
}

class HTMLTableRowElement extends HTMLElement implements Idl.HTMLTableRowElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLTableRowElement");
  }
  // The row's index in its table's rows, when the parent is the table or one
  // of its sections. https://html.spec.whatwg.org/#dom-tr-rowindex
  get rowIndex(): number {
    const parent = this.parentElement;
    if (!parent || parent.namespaceURI !== HTML_NS) return -1;
    let table: Element | null = null;
    if (parent.localName === "table") table = parent;
    else if ((SECTIONS as readonly string[]).includes(parent.localName)) {
      const grand = parent.parentElement;
      if (grand && isHtml(grand, "table")) table = grand;
    }
    return table ? tableRows(table).indexOf(this) : -1;
  }
  // https://html.spec.whatwg.org/#dom-tr-sectionrowindex
  get sectionRowIndex(): number {
    const parent = this.parentElement;
    if (!parent || parent.namespaceURI !== HTML_NS) return -1;
    if (parent.localName === "table") return tableRows(parent).indexOf(this);
    if ((SECTIONS as readonly string[]).includes(parent.localName)) {
      return sectionRows(parent).indexOf(this);
    }
    return -1;
  }
  get cells(): Idl.HTMLCollection {
    return sameCollection(cellsCollections, this, () => htmlChildren(this, CELLS));
  }
  insertCell(index?: number): HTMLTableCellElement {
    const doc = elementDocument(this);
    return insertChildAt(this, "insertCell", htmlChildren(this, CELLS), toLong(index, -1), () =>
      created(HTMLTableCellElement, doc.createElement("td"), "td"),
    );
  }
  deleteCell(index: number): void {
    deleteAt("deleteCell", htmlChildren(this, CELLS), toLong(index, 0));
  }
  get rowIndex(): number {
    // Only a row directly under a table or section has a table row index.
    // https://html.spec.whatwg.org/#dom-tr-rowindex
    const parent = this.parentElement;
    if (!parent || parent.namespaceURI !== HTML_NS) return -1;
    const tag = parent.localName;
    if (tag !== "table" && tag !== "thead" && tag !== "tbody" && tag !== "tfoot") return -1;
    const table = tag === "table" ? parent : parent.closest("table");
    if (!table) return -1;
    const rows = (table as HTMLTableElement).rows;
    for (let i = 0; i < rows.length; i++) if (rows[i] === this) return i;
    return -1;
  }
  get sectionRowIndex(): number {
    // sectionRowIndex counts rows in the parent section, and is -1 otherwise.
    // https://html.spec.whatwg.org/#dom-tr-sectionrowindex
    const parent = this.parentElement;
    if (!parent || parent.namespaceURI !== HTML_NS) return -1;
    const tag = parent.localName;
    if (tag !== "thead" && tag !== "tbody" && tag !== "tfoot") return -1;
    const rows = (parent as HTMLTableSectionElement).rows;
    for (let i = 0; i < rows.length; i++) if (rows[i] === this) return i;
    return -1;
  }
}

class HTMLTableCellElement extends HTMLElement implements Idl.HTMLTableCellElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLTableCellElement");
  }
  get cellIndex(): number {
    // Only cells directly owned by an HTML tr have a cell index.
    // https://html.spec.whatwg.org/#dom-tdth-cellindex
    const parent = this.parentElement;
    if (!parent) return -1;
    if (parent.tagName !== "TR") return -1;
    if (parent.namespaceURI !== HTML_NS) return -1;
    const kids = parent.children;
    let idx = 0;
    for (let i = 0; i < kids.length; i++) {
      const c = kids[i];
      if (c === this) return idx;
      const t = c.tagName;
      if (t === "TD" || t === "TH") idx++;
    }
    return -1;
  }
}

const MAX_COL_SPAN = 1000;
const MAX_ROW_SPAN = 65534;

defineReflectedStringNullEmpty(HTMLTableElement.prototype, "bgColor", "bgcolor");
defineReflectedString(HTMLTableElement.prototype, "border", "border");
defineReflectedStringNullEmpty(HTMLTableElement.prototype, "cellPadding", "cellpadding");
defineReflectedStringNullEmpty(HTMLTableElement.prototype, "cellSpacing", "cellspacing");
defineReflectedString(HTMLTableElement.prototype, "frame", "frame");
defineReflectedString(HTMLTableElement.prototype, "rules", "rules");
defineReflectedString(HTMLTableElement.prototype, "summary", "summary");
defineReflectedString(HTMLTableElement.prototype, "width", "width");
defineReflectedString(HTMLTableSectionElement.prototype, "ch", "char");
defineReflectedString(HTMLTableSectionElement.prototype, "chOff", "charoff");
defineReflectedString(HTMLTableSectionElement.prototype, "vAlign", "valign");
defineReflectedStringNullEmpty(HTMLTableRowElement.prototype, "bgColor", "bgcolor");
defineReflectedString(HTMLTableRowElement.prototype, "ch", "char");
defineReflectedString(HTMLTableRowElement.prototype, "chOff", "charoff");
defineReflectedString(HTMLTableRowElement.prototype, "vAlign", "valign");
defineReflectedString(HTMLTableCellElement.prototype, "abbr", "abbr");
defineReflectedString(HTMLTableCellElement.prototype, "axis", "axis");
defineReflectedStringNullEmpty(HTMLTableCellElement.prototype, "bgColor", "bgcolor");
defineReflectedString(HTMLTableCellElement.prototype, "ch", "char");
defineReflectedString(HTMLTableCellElement.prototype, "chOff", "charoff");
defineReflectedString(HTMLTableCellElement.prototype, "headers", "headers");
defineReflectedString(HTMLTableCellElement.prototype, "height", "height");
defineReflectedEnum(HTMLTableCellElement.prototype, "scope", "scope", [
  "row",
  "col",
  "rowgroup",
  "colgroup",
]);
defineReflectedString(HTMLTableCellElement.prototype, "vAlign", "valign");
defineReflectedString(HTMLTableCellElement.prototype, "width", "width");
// HTML clamps colSpan to 1..1000 and rowSpan to 0..65534.
// https://html.spec.whatwg.org/#dom-tdth-colspan
defineClampedLong(HTMLTableCellElement.prototype, "colSpan", "colspan", 1, MAX_COL_SPAN, 1);
defineClampedLong(HTMLTableCellElement.prototype, "rowSpan", "rowspan", 0, MAX_ROW_SPAN, 1);
defineReflectedBoolean(HTMLTableCellElement.prototype, "noWrap", "nowrap");
defineReflectedString(HTMLTableCaptionElement.prototype, "align", "align");
defineReflectedString(HTMLTableColElement.prototype, "ch", "char");
defineReflectedString(HTMLTableColElement.prototype, "chOff", "charoff");
defineReflectedString(HTMLTableColElement.prototype, "vAlign", "valign");
defineReflectedString(HTMLTableColElement.prototype, "width", "width");
defineClampedLong(HTMLTableColElement.prototype, "span", "span", 1, MAX_COL_SPAN, 1);

export { HTMLTableCellElement, HTMLTableElement, HTMLTableRowElement, HTMLTableSectionElement };
