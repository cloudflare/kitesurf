// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, expect, it } from "vitest";
import { Element, HTML_ELEMENT_INTERFACES, HTMLElement } from "../src/element/index.js";
import { FormData } from "../src/form-data.js";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import { nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

const URL_OF_PAGE = "https://example.test/dir/page";
let parsed: ParsedDocument;

// The page's controls have the ids of the first nodes that a parsed document makes. State that goes
// by the id would show on them.
beforeAll(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom("<input></input><option></option><p></p>") as unknown as Parameters<
    typeof buildDocument
  >[0];
  buildDocument(handle, { pageUrl: URL_OF_PAGE, initialCookieString: "" });
});

beforeEach(() => {
  parsed = new DOMParser().parseFromString("", "text/html");
});

function make(tag: string, attributes: Record<string, string> = {}, text = ""): ParsedElement {
  const element = parsed.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  if (text !== "") element.textContent = text;
  return element;
}

const get = (target: object, name: string): unknown => Reflect.get(target, name);

function pageNode(id: number): object {
  const found = nodeFor(id);
  if (!found) throw new Error(`no page node ${id}`);
  return found;
}

const move = (node: ParsedElement): unknown =>
  Reflect.apply(Reflect.get(pageNode(BODY_ID), "appendChild"), pageNode(BODY_ID), [node]);

const reads: Array<[tag: string, Record<string, string>, name: string, value: unknown]> = [
  ["a", { href: "/x?q#h" }, "href", "https://example.test/x?q#h"],
  ["a", { href: "/x?q#h" }, "pathname", "/x"],
  ["a", { href: "http://[" }, "href", "http://["],
  ["a", {}, "href", ""],
  ["area", { href: "y" }, "href", "https://example.test/dir/y"],
  ["link", { href: "y", rel: "icon" }, "rel", "icon"],
  ["link", { href: "y" }, "href", "https://example.test/dir/y"],
  ["img", { src: "i.png" }, "src", "https://example.test/dir/i.png"],
  ["img", { width: "30px" }, "width", 30],
  ["img", {}, "alt", ""],
  ["video", { src: "v" }, "src", "https://example.test/dir/v"],
  ["video", { controls: "" }, "controls", true],
  ["script", { type: "module" }, "type", "module"],
  ["script", { async: "" }, "async", true],
  ["iframe", { srcdoc: "<p>" }, "srcdoc", "<p>"],
  ["meta", { content: "c" }, "content", "c"],
  ["meta", { "http-equiv": "refresh" }, "httpEquiv", "refresh"],
  ["input", { type: "CheckBox" }, "type", "checkbox"],
  ["input", { type: "checkbox" }, "value", "on"],
  ["input", { value: "a\nb" }, "value", "ab"],
  ["input", { checked: "" }, "checked", true],
  ["input", { maxlength: "5" }, "maxLength", 5],
  ["button", {}, "type", "submit"],
  ["label", { for: "a" }, "htmlFor", "a"],
  ["td", { colspan: "3" }, "colSpan", 3],
  ["form", { method: "POST" }, "method", "post"],
  ["form", {}, "action", URL_OF_PAGE],
  ["form", { action: "/go" }, "action", "https://example.test/go"],
  ["form", { name: "f" }, "name", "f"],
  ["div", { title: "t" }, "title", "t"],
  ["div", { lang: "en" }, "lang", "en"],
  ["div", { dir: "RTL" }, "dir", "rtl"],
  ["div", { hidden: "" }, "hidden", true],
  ["div", { tabindex: "2" }, "tabIndex", 2],
  ["div", { href: "/x" }, "href", undefined],
];

it.each(reads)("<%s %o> has a %s", (tag, attributes, name, value) => {
  expect(get(make(tag, attributes), name)).toBe(value);
});

const writes: Array<[tag: string, name: string, value: unknown, attribute: string]> = [
  ["a", "href", "/x", "href=/x"],
  ["a", "rel", "nofollow", "rel=nofollow"],
  ["img", "width", 20, "width=20"],
  ["script", "async", true, "async="],
  ["div", "hidden", true, "hidden="],
  ["div", "title", 1, "title=1"],
  ["input", "disabled", true, "disabled="],
  ["input", "defaultValue", "v", "value=v"],
  ["input", "value", "v", ""],
];

it.each(writes)("<%s> takes %s = %s", (tag, name, value, attribute) => {
  const element = make(tag);
  Reflect.set(element, name, value);
  expect(Array.from(element.attributes, (attr) => `${attr.name}=${attr.value}`).join()).toBe(
    attribute,
  );
});

type InterfaceName = keyof typeof HTML_ELEMENT_INTERFACES;
const interfaces: Array<[tag: string, name: InterfaceName, other: InterfaceName]> = [
  ["a", "HTMLAnchorElement", "HTMLAreaElement"],
  ["video", "HTMLVideoElement", "HTMLAudioElement"],
  ["video", "HTMLMediaElement", "HTMLSourceElement"],
  ["th", "HTMLTableCellElement", "HTMLTableRowElement"],
  ["bogus", "HTMLUnknownElement", "HTMLSpanElement"],
];

it.each(interfaces)("<%s> is an %s and no %s", (tag, name, other) => {
  const element = make(tag);
  expect(element).toBeInstanceOf(HTML_ELEMENT_INTERFACES[name]);
  expect(element).toBeInstanceOf(HTMLElement);
  expect(element).toBeInstanceOf(Element);
  expect(element instanceof HTML_ELEMENT_INTERFACES[other]).toBe(false);
});

it("an element shows its interface, and a text has none", () => {
  expect(parsed.createTextNode("t") instanceof HTMLElement).toBe(false);
  expect(Object.prototype.toString.call(make("a"))).toBe("[object HTMLAnchorElement]");
  expect(make("a").constructor).toBe(HTML_ELEMENT_INTERFACES.HTMLAnchorElement);
});

it("what a script sets on a control stays with it and shows on no other", () => {
  const input = make("input", { type: "checkbox" });
  const text = make("input");
  const pageInput = pageNode(FIRST_ID);
  expect(input._id).toBe(FIRST_ID);
  Reflect.set(input, "checked", true);
  Reflect.set(text, "value", "typed");
  expect([get(input, "checked"), get(text, "value")]).toEqual([true, "typed"]);
  expect([get(pageInput, "checked"), get(pageInput, "value")]).toEqual([false, ""]);
  move(input);
  move(text);
  expect([get(input, "checked"), get(text, "value")]).toEqual([true, "typed"]);
  expect([get(pageInput, "checked"), get(pageInput, "value")]).toEqual([false, ""]);
});

it("one radio button of a group is checked", () => {
  const form = make("form");
  const radio = () => make("input", { type: "radio", name: "r" });
  const [first, second] = [radio(), radio()];
  form.append(first, second);
  // The shim finds the group by its name attribute.
  // The fixture has selectors for tag names only.
  Reflect.set(form, "querySelectorAll", () => [first, second]);
  Reflect.set(first, "checked", true);
  Reflect.set(second, "checked", true);
  expect([get(first, "checked"), get(second, "checked")]).toEqual([false, true]);
});

const option = (value: string): ParsedElement => make("option", { value }, value.toUpperCase());

it("a select knows its options and keeps its choice in the page", () => {
  const select = make("select");
  const [a, b, c] = [option("a"), option("b"), option("c")];
  select.append(a, b, c);
  const options = Object(get(select, "options"));
  expect([get(select, "value"), options.length, get(b, "text")]).toEqual(["a", 3, "B"]);
  Reflect.set(select, "value", "c");
  a.remove();
  expect([get(select, "selectedIndex"), options.length, options[1]]).toEqual([1, 2, c]);
  expect(get(select, "options")).toBe(options);
  move(select);
  expect([get(select, "value"), get(c, "selected"), get(b, "selected")]).toEqual([
    "c",
    true,
    false,
  ]);
});

it("a form lists its controls and gives its entries", () => {
  const form = make("form");
  const text = make("input", { name: "t", value: "1" });
  const select = make("select", { name: "s" });
  select.append(option("a"), option("b"));
  Reflect.set(select, "selectedIndex", 1);
  const box = make("p");
  form.append(box, select, make("input", { name: "c", type: "checkbox" }));
  box.append(text);
  const controls = Array.from<object>(Object(get(form, "elements")));
  expect(controls.map((control) => get(control, "name"))).toEqual(["t", "s", "c"]);
  expect(get(text, "form")).toBe(form);
  const data: FormData = Reflect.construct(FormData, [form]);
  expect(Array.from(data.entries())).toEqual([
    ["t", "1"],
    ["s", "b"],
  ]);
});

it("a table counts its rows and cells", () => {
  const table = make("table");
  const row = Object(Reflect.apply(Object(get(table, "insertRow")), table, []));
  row.append(make("th"), make("td"));
  const { rows } = Object(table);
  expect([rows.length, rows[0].cells.length, row.cells[1].cellIndex]).toEqual([1, 2, 1]);
  Reflect.apply(Object(get(table, "insertRow")), table, []);
  expect([rows.length, rows[1].rowIndex, table.children.length]).toEqual([2, 1, 1]);
});
