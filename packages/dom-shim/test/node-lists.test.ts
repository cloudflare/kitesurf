// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DOMImplementationCls } from "../src/document.js";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { getInternals, getInternalState } from "../src/internal-state.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { liveWrapper, optionSelected } from "../src/registries.js";
import { elementFor, liveDocument } from "../src/state.js";
import type { HTMLFormElement } from "../src/element/forms/form.js";
import type { HTMLFieldSetElement } from "../src/element/forms/fieldset.js";
import type { HTMLInputElement } from "../src/element/forms/input.js";
import type { HTMLLabelElement } from "../src/element/forms/label.js";
import type { HTMLOptionElement, HTMLSelectElement } from "../src/element/forms/select.js";
import { selectClearedWith } from "../src/element/forms/select-options.js";
import { FakeDom, FIRST_ID } from "./fake-dom.js";

const LIST_ID = FIRST_ID;
const [A, B, C] = [FIRST_ID + 1, FIRST_ID + 2, FIRST_ID + 3];

let page: PageDom;
let list: Element;

class PageDom extends FakeDom {
  dropped: number[] = [];
  // The shim binds the attribute calls to the first document of the process, so they go on from
  // there to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(page, id, name, value);
  }
  override removeAttribute(id: number, name: string): boolean {
    return FakeDom.prototype.removeAttribute.call(page, id, name);
  }
  override dropNode(id: number): boolean {
    this.dropped.push(id);
    return super.dropNode(id);
  }
}

function pageElement(id: number): Element {
  const element = elementFor(id);
  if (!element) throw new Error(`no page element ${id}`);
  return element;
}

const make = (name: string): Element => liveDocument().createElement(name);
const label = (node: NodeBase | null | undefined): string => node?.nodeName.toLowerCase() ?? "none";
const labels = (nodes: Iterable<NodeBase>): string => Array.from(nodes, label).join(" ");
const labelElements = (control: HTMLInputElement): unknown[] => Array.from(control.labels ?? []);

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

beforeEach(() => {
  page = new PageDom("<ul><a></a><b></b><i></i></ul>");
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  list = pageElement(LIST_ID);
});

afterEach(() => {
  getInternals().notifyConnected = undefined;
  getInternalState().afterIframeInsert = null;
  getInternalState().afterIframeRemove = null;
  vi.unstubAllGlobals();
});

it("the lists of children answer the first reads after a change like the later ones", () => {
  const { childNodes, children } = list;
  list.insertBefore(liveDocument().createTextNode("t"), list.firstChild);
  for (let read = 0; read < 8; read++) {
    expect(childNodes[0].nodeName).toBe("#text");
    expect(children[0]).toBe(pageElement(A));
    expect(children.item(2)).toBe(pageElement(C));
    expect([childNodes.length, children.length]).toEqual([4, 3]);
  }
  list.appendChild(make("u"));
  expect(label(childNodes[4])).toBe("u");
  expect(label(children[3])).toBe("u");
  list.append(make("s"));
  expect(labels(childNodes)).toBe("#text a b i u s");
  expect(labels(children)).toBe("a b i u s");
});

it.each([4, 2 ** 32 - 1, 2 ** 32, 2 ** 32 + 1])("no list of children has an item %i", (index) => {
  const { childNodes, children } = list;
  list.appendChild(make("u"));
  expect(childNodes[index]).toBeUndefined();
  expect(children[index]).toBeUndefined();
});

it("an attribute write leaves the children alone but not their names", () => {
  const { children } = list;
  expect(labels(children)).toBe("a b i");
  expect(Reflect.get(children, "second")).toBeUndefined();
  children[1].setAttribute("id", "second");
  expect(children[1]).toBe(pageElement(B));
  expect(Reflect.get(children, "second")).toBe(pageElement(B));
});

it("siblings follow every move and removal", () => {
  const [a, b, c] = [A, B, C].map(pageElement);
  list.insertBefore(c, a);
  expect([c.previousSibling, c.nextSibling, b.nextSibling]).toEqual([null, a, null]);
  list.removeChild(a);
  expect([a.nextSibling, a.previousSibling, c.nextSibling]).toEqual([null, null, b]);
  expect([list.firstChild, list.lastChild]).toEqual([c, b]);
  list.append("t");
  expect(b.nextSibling?.nodeName).toBe("#text");
  expect([list.hasChildNodes(), b.hasChildNodes()]).toEqual([true, false]);
});

it("afterend is the place before the next sibling, or the end", () => {
  pageElement(A).insertAdjacentElement("afterend", make("u"));
  pageElement(C).insertAdjacentElement("afterend", make("s"));
  pageElement(B).insertAdjacentText("afterend", "t");
  expect(labels(list.childNodes)).toBe("a u b #text i s");
});

it("a move makes no wrapper for a sibling unless a record names it", () => {
  list.appendChild(pageElement(A));
  expect([B, C].map(liveWrapper)).toEqual([undefined, undefined]);
  const observer = new MutationObserverImpl(() => {});
  observer.observe(list, { childList: true });
  list.removeChild(pageElement(C));
  const [record] = observer.takeRecords();
  observer.disconnect();
  expect([label(record.previousSibling), label(record.nextSibling)]).toEqual(["b", "a"]);
});

it("replaceChildren frees the children that no script has seen and detaches the others", () => {
  const b = pageElement(B);
  list.replaceChildren(make("u"), "t");
  expect(page.dropped).toEqual([A, C]);
  expect(labels(list.childNodes)).toBe("u #text");
  expect(b.parentNode).toBeNull();
});

it("replaceChildren reports every child to an observer", () => {
  const observer = new MutationObserverImpl(() => {});
  observer.observe(list, { childList: true });
  list.replaceChildren(make("u"));
  const records = observer.takeRecords();
  observer.disconnect();
  expect(records.map((record) => labels(record.removedNodes))).toEqual(["a b i"]);
  expect(records.map((record) => labels(record.addedNodes))).toEqual(["u"]);
  expect(page.dropped).toEqual([]);
});

it("replaceChildren takes a node that is given twice at its last place", () => {
  const [a, b] = [A, B].map(pageElement);
  list.replaceChildren(a, b, a);
  expect(labels(list.childNodes)).toBe("b a");
});

it("a range counts the siblings before a removed child", () => {
  const range = liveDocument().createRange();
  range.setStart(list, 1);
  range.setEnd(list, 3);
  list.removeChild(pageElement(B));
  expect([range.startOffset, range.endOffset]).toEqual([1, 2]);
  list.insertBefore(make("u"), list.firstChild);
  expect([range.startOffset, range.endOffset]).toEqual([2, 3]);
});

it("an observer hears of its own kinds of change only, and from below only if it asks", () => {
  const observers = [
    { attributes: true, subtree: true },
    { childList: true, subtree: true },
    { childList: true },
  ].map((options) => {
    const observer = new MutationObserverImpl(() => {});
    observer.observe(liveDocument(), options);
    return observer;
  });
  list.appendChild(make("u"));
  pageElement(A).setAttribute("title", "x");
  const seen = observers.map((observer) => observer.takeRecords().map(({ type }) => type));
  for (const observer of observers) observer.disconnect();
  expect(seen).toEqual([["attributes"], ["childList"], []]);
});

it("frames load after all children of a fragment are connected, and hear when they go", () => {
  const seen: string[] = [];
  const note = (kind: string) => (node: unknown) => {
    seen.push(`${kind} ${String(Reflect.get(Object(node), "nodeName"))}`);
  };
  getInternals().notifyConnected = note("connected");
  getInternalState().afterIframeInsert = note("frame");
  getInternalState().afterIframeRemove = note("gone");
  const fragment = liveDocument().createDocumentFragment();
  const frame = make("iframe");
  fragment.append(frame);
  fragment.append(make("p"));
  seen.length = 0;
  list.append(fragment);
  frame.remove();
  expect(seen).toEqual(["connected IFRAME", "connected P", "frame IFRAME", "gone IFRAME"]);
});

it("no node goes into itself or below itself", () => {
  const [a, b] = [A, B].map(pageElement);
  a.append(b);
  const attempts = [() => b.append(a), () => b.append(b), () => b.insertBefore(list, null)];
  expect(attempts.map(errorName)).toEqual(attempts.map(() => "HierarchyRequestError"));
  expect(b.parentNode).toBe(a);
});

it("isConnected knows shadow trees, created documents and detached trees", () => {
  const host = make("div");
  const inShadow = make("p");
  list.append(host);
  host.attachShadow({ mode: "open" }).append(inShadow);
  const created = new DOMImplementationCls(liveDocument()).createHTMLDocument("");
  const parts = [list, inShadow, created.body, make("p")];
  expect(parts.map((node) => node?.isConnected)).toEqual([true, true, true, false]);
  host.remove();
  expect(inShadow.isConnected).toBe(false);
});

it("elements of one name share what wasm told about it and nothing else", () => {
  const [first, second] = [make("em"), make("em")];
  first.setAttribute("title", "x");
  first.append("t");
  expect(second.getAttribute("title")).toBeNull();
  expect([second.localName, second.tagName, second.nodeType]).toEqual(["em", "EM", 1]);
  expect(second.childNodes.length).toBe(0);
  expect(second.isSameNode(first)).toBe(false);
});

it("each dataset stands for its own element", () => {
  const names = (id: number) =>
    pageElement(id).dataset as Record<string, string | undefined> | undefined;
  const [a, b] = [A, B].map(names);
  if (!a || !b) throw new Error("no dataset");
  a.rowIndex = "1";
  b.rowIndex = "2";
  b.name = "n";
  delete a.rowIndex;
  expect(pageElement(B).getAttribute("data-row-index")).toBe("2");
  expect([a.rowIndex, Object.keys(a), { ...b }]).toEqual([
    undefined,
    [],
    { rowIndex: "2", name: "n" },
  ]);
  expect(() => Reflect.set(b, "a-b", "x")).toThrow(DOMException);
  expect(["rowIndex" in b, "rowIndex" in a]).toEqual([true, false]);
});

it("getElementsByClassName refreshes on class and tree changes only", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const div = make("div");
  body.append(div);
  const rows = body.getElementsByClassName("row");
  expect(rows.length).toBe(0);
  div.setAttribute("class", "row");
  expect(Array.from(rows)).toEqual([div]);
  div.setAttribute("title", "x");
  div.setAttribute("data-x", "y");
  expect(Array.from(rows)).toEqual([div]);
  div.className = "row alt";
  expect(rows.length).toBe(1);
  div.classList.add("extra");
  expect(rows.length).toBe(1);
  const classAttr = div.getAttributeNode("class");
  if (!classAttr) throw new Error("no class attribute");
  classAttr.value = "other";
  expect(rows.length).toBe(0);
  div.className = "row";
  expect(rows.length).toBe(1);
  const removed = div.getAttributeNode("class");
  if (!removed) throw new Error("no class attribute");
  div.removeAttributeNode(removed);
  expect(rows.length).toBe(0);
  const another = make("div");
  another.className = "row";
  body.append(another);
  expect(rows.length).toBe(1);
  another.remove();
  expect(rows.length).toBe(0);
  div.className = "row";
  expect(rows.length).toBe(1);
  expect(Reflect.get(rows, "fresh")).toBeUndefined();
  div.id = "fresh";
  expect(Reflect.get(rows, "fresh")).toBe(div);
  div.id = "";
  div.setAttribute("name", "named");
  expect(Reflect.get(rows, "named")).toBe(div);
  div.setAttribute("title", "z");
  expect(Reflect.get(rows, "named")).toBe(div);
});

it("form.elements and fieldset.elements refresh on relevant changes", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const form = make("form") as HTMLFormElement;
  form.id = "f";
  body.append(form);
  const first = make("input");
  first.setAttribute("name", "a");
  const second = make("input");
  second.setAttribute("name", "b");
  form.append(first, second);
  const external = make("input");
  external.setAttribute("form", "f");
  external.setAttribute("name", "ext");
  body.append(external);
  const els = form.elements;
  expect(els.length).toBe(3);
  expect(Reflect.get(els, "a")).toBe(first);
  first.setAttribute("title", "x");
  expect(els.length).toBe(3);
  expect(Reflect.get(els, "a")).toBe(first);
  first.setAttribute("type", "checkbox");
  expect(els.length).toBe(3);
  first.setAttribute("name", "c");
  expect(Reflect.get(els, "a")).toBeUndefined();
  expect(Reflect.get(els, "c")).toBe(first);
  form.id = "g";
  expect(els.length).toBe(2);
  external.setAttribute("form", "g");
  expect(els.length).toBe(3);
  external.setAttribute("form", "other");
  expect(els.length).toBe(2);
  external.setAttribute("form", "g");
  expect(els.length).toBe(3);
  const added = make("button");
  form.append(added);
  expect(els.length).toBe(4);
  added.remove();
  expect(els.length).toBe(3);
  const radio1 = make("input");
  radio1.setAttribute("type", "radio");
  radio1.setAttribute("name", "r");
  radio1.setAttribute("value", "one");
  const radio2 = make("input");
  radio2.setAttribute("type", "radio");
  radio2.setAttribute("name", "r");
  radio2.setAttribute("value", "two");
  form.append(radio1, radio2);
  const radios = form.elements.namedItem("r");
  expect(radios).not.toBeNull();
  if (!radios || !("length" in radios)) throw new Error("no radio list");
  expect(radios.length).toBe(2);
  radio2.setAttribute("name", "other");
  const single = form.elements.namedItem("r");
  expect(single).toBe(radio1);
  radio2.setAttribute("name", "r");
  const again = form.elements.namedItem("r");
  if (!again || !("length" in again)) throw new Error("no radio list");
  expect(again.length).toBe(2);

  const fieldset = make("fieldset") as HTMLFieldSetElement;
  body.append(fieldset);
  const control = make("input");
  fieldset.append(control);
  const controls = fieldset.elements;
  expect(controls.length).toBe(1);
  control.setAttribute("title", "x");
  expect(controls.length).toBe(1);
  const extra = make("button");
  fieldset.append(extra);
  expect(controls.length).toBe(2);
  extra.remove();
  expect(controls.length).toBe(1);
});

it("select.options and selectedOptions refresh on relevant changes", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const makeSelect = (): { select: HTMLSelectElement; options: HTMLOptionElement[] } => {
    const select = make("select") as HTMLSelectElement;
    body.append(select);
    const options = ["a", "b", "c"].map((value) => {
      const option = make("option") as HTMLOptionElement;
      option.value = value;
      option.textContent = value.toUpperCase();
      select.append(option);
      return option;
    });
    return { select, options };
  };

  const one = makeSelect();
  const options = one.select.options;
  expect(options.length).toBe(3);
  one.options[0].setAttribute("title", "x");
  expect(options.length).toBe(3);
  expect(options[1]).toBe(one.options[1]);
  one.options[0].selected = true;
  expect(options.length).toBe(3);
  expect(options[1]).toBe(one.options[1]);
  const selected = one.select.selectedOptions;
  expect(selected.length).toBe(1);
  expect(selected[0]).toBe(one.options[0]);
  one.options[1].selected = true;
  expect(selected[0]).toBe(one.options[1]);
  one.options[2].setAttribute("selected", "");
  expect(selected[0]).toBe(one.options[2]);
  one.select.setAttribute("multiple", "");
  one.options[0].selected = true;
  expect(selected.length).toBe(2);
  expect(Array.from(selected)).toEqual([one.options[0], one.options[2]]);

  const two = makeSelect();
  const twoSelected = two.select.selectedOptions;
  expect(twoSelected[0]).toBe(two.options[0]);
  two.select.size = 2;
  expect(twoSelected.length).toBe(0);

  const three = makeSelect();
  const threeSelected = three.select.selectedOptions;
  expect(threeSelected[0]).toBe(three.options[0]);
  three.options[0].setAttribute("disabled", "");
  expect(threeSelected[0]).toBe(three.options[1]);
});

it("document element lists refresh on tree and name changes", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const doc = liveDocument();
  const forms = doc.forms;
  const images = doc.images;
  const scripts = doc.scripts;
  const embeds = doc.embeds;
  const applets = doc.applets;
  const anchors = doc.anchors;
  expect([
    forms.length,
    images.length,
    scripts.length,
    embeds.length,
    applets.length,
    anchors.length,
  ]).toEqual([0, 0, 0, 0, 0, 0]);
  const form = make("form");
  const img = make("img");
  const script = make("script");
  const embed = make("embed");
  body.append(form, img, script, embed);
  expect([forms.length, images.length, scripts.length, embeds.length, applets.length]).toEqual([
    1, 1, 1, 1, 0,
  ]);
  const anchor = make("a");
  body.append(anchor);
  expect(anchors.length).toBe(0);
  anchor.setAttribute("name", "top");
  expect(anchors.length).toBe(1);
  expect(anchors[0]).toBe(anchor);
  anchor.setAttribute("name", "other");
  expect(anchors.length).toBe(1);
  expect(anchors[0]).toBe(anchor);
  anchor.removeAttribute("name");
  expect(anchors.length).toBe(0);
  form.remove();
  img.remove();
  script.remove();
  embed.remove();
  expect([forms.length, images.length, scripts.length, embeds.length]).toEqual([0, 0, 0, 0]);
});

it("select.selectedIndex and value write selectedness in one pass", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const select = make("select") as HTMLSelectElement;
  body.append(select);
  const options = ["a", "b", "c"].map((value) => {
    const option = make("option") as HTMLOptionElement;
    option.value = value;
    option.textContent = value;
    select.append(option);
    return option;
  });
  const [a, b, c] = options;
  const state = (option: HTMLOptionElement) => optionSelected.get(option._id);

  select.selectedIndex = 1;
  expect(select.selectedIndex).toBe(1);
  expect(select.value).toBe("b");
  expect([state(a), state(b), state(c)]).toEqual([
    { selected: false, dirty: false },
    { selected: true, dirty: true },
    { selected: false, dirty: false },
  ]);
  expect(selectClearedWith.get(select)).toBeUndefined();

  select.selectedIndex = -1;
  expect(select.selectedIndex).toBe(-1);
  expect(select.value).toBe("");
  expect([state(a), state(b), state(c)]).toEqual([
    { selected: false, dirty: false },
    { selected: false, dirty: true },
    { selected: false, dirty: false },
  ]);
  const cleared = selectClearedWith.get(select);
  expect(cleared?.length).toBe(3);
  expect(cleared?.[0]).toBe(a);
  expect(cleared?.[2]).toBe(c);

  select.value = "c";
  expect(select.selectedIndex).toBe(2);
  expect(select.value).toBe("c");
  expect([state(a), state(b), state(c)]).toEqual([
    { selected: false, dirty: false },
    { selected: false, dirty: true },
    { selected: true, dirty: true },
  ]);
  expect(selectClearedWith.get(select)).toBeUndefined();

  select.value = "missing";
  expect(select.selectedIndex).toBe(-1);
  expect(select.value).toBe("");
  expect([state(a), state(b), state(c)]).toEqual([
    { selected: false, dirty: false },
    { selected: false, dirty: true },
    { selected: false, dirty: true },
  ]);
  const clearedAgain = selectClearedWith.get(select);
  expect(clearedAgain?.length).toBe(3);
  expect(clearedAgain?.[0]).toBe(a);

  a.setAttribute("selected", "");
  expect(select.selectedIndex).toBe(0);
  expect(select.value).toBe("a");
});

it("option.selected clears siblings and stops at optgroup children", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const select = make("select") as HTMLSelectElement;
  body.append(select);
  const first = make("option") as HTMLOptionElement;
  first.value = "a";
  first.textContent = "a";
  const second = make("option") as HTMLOptionElement;
  second.value = "b";
  second.textContent = "b";
  const third = make("option") as HTMLOptionElement;
  third.value = "c";
  third.textContent = "c";
  const group = make("optgroup");
  group.append(second);
  select.append(first, group, third);
  expect(second.index).toBe(1);
  expect(third.index).toBe(2);

  second.selected = true;
  expect(optionSelected.get(first._id)).toEqual({ selected: false, dirty: false });
  expect(optionSelected.get(second._id)).toEqual({ selected: true, dirty: true });
  expect(optionSelected.get(third._id)).toEqual({ selected: false, dirty: false });
  expect(select.selectedIndex).toBe(1);
  expect(selectClearedWith.get(select)).toBeUndefined();

  second.selected = false;
  expect(optionSelected.get(second._id)).toEqual({ selected: false, dirty: true });
  expect(select.selectedIndex).toBe(0);
  expect(select.value).toBe("a");
});

it("item, index, remove, add, and options writes stop at the target option", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const makeOption = (value: string): HTMLOptionElement => {
    const option = make("option") as HTMLOptionElement;
    option.value = value;
    option.textContent = value;
    return option;
  };
  const makeSelect = (): HTMLSelectElement => {
    const select = make("select") as HTMLSelectElement;
    body.append(select);
    return select;
  };

  const select = makeSelect();
  const first = makeOption("a");
  const second = makeOption("b");
  const third = makeOption("c");
  const fourth = makeOption("d");
  const group = make("optgroup");
  group.append(second, third);
  select.append(first, group, fourth);
  expect(select.item(0)).toBe(first);
  expect(select.item(1)).toBe(second);
  expect(select.item(2)).toBe(third);
  expect(select.item(3)).toBe(fourth);
  expect(select.item(4)).toBeNull();
  expect(select.item(-1)).toBeNull();
  expect(first.index).toBe(0);
  expect(second.index).toBe(1);
  expect(third.index).toBe(2);
  expect(fourth.index).toBe(3);

  select.remove(1);
  expect(second.parentNode).toBeNull();
  expect(group.parentNode).toBe(select);
  expect(select.item(0)).toBe(first);
  expect(select.item(1)).toBe(third);
  expect(select.item(2)).toBe(fourth);
  expect(select.item(3)).toBeNull();

  const removedByOptions = makeSelect();
  const oa = makeOption("a");
  const ob = makeOption("b");
  const oc = makeOption("c");
  const og = make("optgroup");
  og.append(ob);
  removedByOptions.append(oa, og, oc);
  removedByOptions.options.remove(1);
  expect(ob.parentNode).toBeNull();
  expect(removedByOptions.item(0)).toBe(oa);
  expect(removedByOptions.item(1)).toBe(oc);
  expect(removedByOptions.item(2)).toBeNull();

  const nulled = makeSelect();
  const na = makeOption("a");
  const nb = makeOption("b");
  const nc = makeOption("c");
  nulled.append(na, nb, nc);
  Reflect.set(nulled.options, "1", null);
  expect(nb.parentNode).toBeNull();
  expect(nulled.item(0)).toBe(na);
  expect(nulled.item(1)).toBe(nc);
  expect(nulled.item(2)).toBeNull();

  const added = makeSelect();
  const aa = makeOption("a");
  const ab = makeOption("b");
  const ac = makeOption("c");
  added.append(aa, ab, ac);
  const inserted = makeOption("x");
  added.add(inserted, 1);
  expect(added.item(0)).toBe(aa);
  expect(added.item(1)).toBe(inserted);
  expect(added.item(2)).toBe(ab);
  expect(added.item(3)).toBe(ac);
  expect(inserted.index).toBe(1);
  const insertedByOptions = makeOption("y");
  added.options.add(insertedByOptions, 2);
  expect(added.item(0)).toBe(aa);
  expect(added.item(1)).toBe(inserted);
  expect(added.item(2)).toBe(insertedByOptions);
  expect(added.item(3)).toBe(ab);
  expect(added.item(4)).toBe(ac);
  expect(insertedByOptions.index).toBe(2);
});

it("control.labels refreshes on relevant changes only", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const l1 = make("label") as HTMLLabelElement;
  l1.htmlFor = "c1";
  const input = make("input") as HTMLInputElement;
  input.id = "c1";
  body.append(l1, input);
  const list = input.labels;
  expect(list).not.toBeNull();
  expect(input.labels).toBe(list);
  expect(labelElements(input)).toEqual([l1]);
  for (const [name, value] of [
    ["title", "t"],
    ["data-v", "d"],
    ["name", "n"],
    ["class", "c"],
  ]) {
    input.setAttribute(name, value);
    l1.setAttribute(name, value);
    expect(input.labels).toBe(list);
    expect(labelElements(input)).toEqual([l1]);
  }
  l1.htmlFor = "other";
  expect(labelElements(input)).toEqual([]);
  l1.htmlFor = "c1";
  expect(labelElements(input)).toEqual([l1]);
  l1.htmlFor = "";
  expect(labelElements(input)).toEqual([]);
  l1.setAttribute("for", "c1");
  expect(labelElements(input)).toEqual([l1]);
  l1.getAttributeNode("for")!.value = "c2";
  expect(labelElements(input)).toEqual([]);
  input.id = "c2";
  expect(labelElements(input)).toEqual([l1]);
  const shadow = make("div");
  shadow.id = "c2";
  body.prepend(shadow);
  expect(labelElements(input)).toEqual([]);
  shadow.remove();
  expect(labelElements(input)).toEqual([l1]);
  l1.setAttribute("FOR", "c2");
  expect(labelElements(input)).toEqual([l1]);
  l1.removeAttribute("for");
  expect(labelElements(input)).toEqual([]);
  l1.setAttributeNS(null, "for", "c2");
  expect(labelElements(input)).toEqual([l1]);
  l1.removeAttributeNS(null, "for");
  expect(labelElements(input)).toEqual([]);
  l1.htmlFor = "c2";
  input.type = "text";
  const held = input.labels;
  expect(held).not.toBeNull();
  input.type = "hidden";
  expect(input.labels).toBeNull();
  expect(held?.length).toBe(0);
  input.type = "text";
  expect(input.labels).toBe(held);
  expect(held?.length).toBe(1);
});

it("control.labels handles nested labels and type changes", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const outer = make("label") as HTMLLabelElement;
  outer.id = "outer";
  const first = make("input") as HTMLInputElement;
  first.id = "first";
  first.type = "hidden";
  const inner = make("label") as HTMLLabelElement;
  inner.id = "inner";
  const second = make("input") as HTMLInputElement;
  second.id = "second";
  body.append(outer);
  outer.append(first, inner);
  inner.append(second);
  expect(labelElements(second)).toEqual([outer, inner]);
  first.type = "text";
  expect(labelElements(second)).toEqual([inner]);
  expect(labelElements(first)).toEqual([outer]);
  first.type = "hidden";
  expect(labelElements(second)).toEqual([outer, inner]);
  outer.htmlFor = "none";
  expect(labelElements(second)).toEqual([inner]);
  outer.removeAttribute("for");
  expect(labelElements(second)).toEqual([outer, inner]);
});

it("control.labels isolates shadow trees and follows moves and detached roots", () => {
  const body = liveDocument().body;
  if (!body) throw new Error("no body");
  const lightLabel = make("label") as HTMLLabelElement;
  lightLabel.htmlFor = "s";
  body.append(lightLabel);
  const host = make("div");
  body.append(host);
  const shadow = host.attachShadow({ mode: "open" });
  const shadowLabel = liveDocument().createElement("label") as HTMLLabelElement;
  shadowLabel.htmlFor = "s";
  const shadowInput = liveDocument().createElement("input") as HTMLInputElement;
  shadowInput.id = "s";
  shadow.append(shadowLabel, shadowInput);
  expect(labelElements(shadowInput)).toEqual([shadowLabel]);
  shadowLabel.htmlFor = "other";
  expect(labelElements(shadowInput)).toEqual([]);
  shadowLabel.htmlFor = "s";
  expect(labelElements(shadowInput)).toEqual([shadowLabel]);
  shadowInput.id = "other";
  expect(labelElements(shadowInput)).toEqual([]);
  shadowInput.id = "s";
  expect(labelElements(shadowInput)).toEqual([shadowLabel]);
  body.append(shadowInput);
  expect(labelElements(shadowInput)).toEqual([lightLabel]);
  const detachedLabel = liveDocument().createElement("label") as HTMLLabelElement;
  const detachedInput = liveDocument().createElement("input") as HTMLInputElement;
  detachedLabel.append(detachedInput);
  expect(labelElements(detachedInput)).toEqual([detachedLabel]);
  detachedInput.remove();
  expect(labelElements(detachedInput)).toEqual([]);
  detachedLabel.append(detachedInput);
  expect(labelElements(detachedInput)).toEqual([detachedLabel]);
});

it("a static NodeList hides its length from page symbols", () => {
  const nodes = list.querySelectorAll("a");
  const sym = Symbol.for("kitesurf.nodeListLength");
  expect([Object.getOwnPropertySymbols(nodes), Reflect.get(nodes, sym)]).toEqual([[], undefined]);
  Reflect.set(nodes, sym, 99);
  expect([nodes.length, nodes[0]]).toEqual([1, pageElement(A)]);
});
