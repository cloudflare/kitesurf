// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import {
  adoptedStyleSheets,
  CSSContainerRuleCls,
  CSSNestedDeclarationsCls,
  CSSRuleInterface,
  CSSStyleSheetCtor,
} from "../src/collections.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";
import { buildDocument } from "../src/index.js";
import { nodeFor, type RuleStyleDeclarationStore } from "../src/state.js";
import { CSSStyleDeclarationCls } from "../src/style-declaration.js";
import { FakeDom, FIRST_ID } from "./fake-dom.js";

const STYLE_ID = FIRST_ID;
const TEXT_ID = FIRST_ID + 1;

// The calls the CSSOM makes that FakeDom lacks. A style rule asks for its canonical selector when
// it is built and not before, so `built` lists the rules that something looked into.
class SheetDom extends FakeDom {
  built: string[] = [];
  // Every text that crossed to the engine, and the names of the attributes that were written.
  // The base constructor makes nodes before these exist, hence the optional call below.
  texts: string[] = [];
  attributeWrites: string[] = [];
  epoch = 0;
  styleTextEpoch(): number {
    return this.epoch;
  }
  rejectSelector?: (selector: string) => boolean;
  canonicalizeSelector(selector: string): string | undefined {
    if (this.rejectSelector?.(selector)) return undefined;
    this.built.push(selector);
    return selector.replace(/\s+/g, " ");
  }
  override createTextNode(text: string): number {
    this.texts?.push(text);
    return super.createTextNode(text);
  }
  override setNodeText(id: number, text: string): boolean {
    this.texts.push(text);
    this.nodes[id].nodeValue = text;
    this.epoch++;
    return true;
  }
  appendNodeText(id: number, text: string): boolean {
    this.texts.push(text);
    this.nodes[id].nodeValue += text;
    this.epoch++;
    return true;
  }
  dropNode(id: number): boolean {
    return this.removeNode(id);
  }
  // The shim binds these two once, to the first document of the process. Later documents would
  // write to that one, so both go to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    page.attributeWrites.push(name);
    const { attributes } = page.nodes[id];
    const at = attributes.indexOf(name);
    if (at < 0) attributes.push(name, value);
    else attributes[at + 1] = value;
    return true;
  }
  override removeAttribute(id: number, name: string): boolean {
    page.attributeWrites.push(name);
    const { attributes } = page.nodes[id];
    const at = attributes.indexOf(name);
    if (at >= 0) attributes.splice(at, 2);
    return at >= 0;
  }
}

// A page whose link, the first node of the markup, has a loaded sheet. `held` lists the rules that
// the engine keeps of it: none until an edit hands them over, and none after a new load.
class LinkDom extends SheetDom {
  load = 1;
  held: string[] | null = null;
  handovers = 0;
  disabled: boolean[] = [];
  sheetGenerations = new Map<number, number>();
  linkedSheetLoad(): number {
    return this.load;
  }
  styleSheetGeneration(id: number): number {
    return this.sheetGenerations.get(id) ?? 0;
  }
  private detachStyle(id: number): void {
    if (!this.sheetGenerations || this.nodes[id]?.localName !== "style") return;
    this.sheetGenerations.set(id, (this.sheetGenerations.get(id) ?? 0) + 1);
    this.held = null;
  }
  override removeNode(id: number): boolean {
    this.detachStyle(id);
    return super.removeNode(id);
  }
  override insertBeforeNode(parent: number, child: number, reference: number): boolean {
    if (this.parentId(child) >= 0) this.detachStyle(child);
    return super.insertBeforeNode(parent, child, reference);
  }
  linkedSheetLoad(): number {
    return this.load;
  }
  setLinkedRules(_id: number, rules: string[]): boolean {
    this.handovers++;
    this.held = rules;
    this.epoch++;
    return this.load > 0;
  }
  spliceLinkedRule(_id: number, index: number, removed: number, rule?: string): boolean {
    if (!this.held) return false;
    this.texts.push(rule ?? "");
    this.held.splice(index, removed, ...(rule === undefined ? [] : [rule]));
    this.epoch++;
    return true;
  }
  // Writing other text to a `<style>` replaces the rules that a script edited.
  override setNodeText(id: number, text: string): boolean {
    const same = this.nodes[id]?.nodeValue === text;
    const ok = super.setNodeText(id, text);
    if (ok && !same) this.held = null;
    return ok;
  }
  // Every state that was written. An element without a sheet has none, and takes none. What a
  // state does to the page is for the tests of the engine.
  hasSheet = true;
  styleSheetDisabled(): boolean | undefined {
    return this.hasSheet ? (this.disabled.at(-1) ?? false) : undefined;
  }
  setStyleSheetDisabled(_id: number, disabled: boolean): boolean {
    if (this.hasSheet) this.disabled.push(disabled);
    return this.hasSheet;
  }
}

type LinkedText = { state: "clean"; text: string } | { state: "denied" } | { state: "pending" };

let page: SheetDom;
let linked: LinkedText = { state: "pending" };
let stores = { made: 0, open: 0, bases: [] as string[], broken: false };

// A parsed declaration block. Its canonical text has ": " and a final semicolon, which the author
// texts below lack, so a test can tell the two apart. A value with a "[" counts as invalid.
function openStore(_context: string, cssText: string, baseUrl: string): RuleStyleDeclarationStore {
  if (stores.broken) throw new Error("the engine cannot parse");
  stores.made++;
  stores.open++;
  stores.bases.push(baseUrl);
  const values = new Map<string, string>();
  let cascade = "";
  const setCssText = (text: string): void => {
    values.clear();
    cascade = text;
    for (const declaration of text.split(";")) {
      const [name, value] = declaration.split(":");
      if (value && !value.includes("[")) values.set(name.trim(), value.trim());
    }
  };
  setCssText(cssText);
  const canonical = (): string =>
    Array.from(values, ([name, value]) => `${name}: ${value};`).join(" ");
  return {
    setCssText,
    cssText: canonical,
    cascadeText: () => cascade,
    getPropertyValue: (name) => values.get(name) ?? "",
    getPropertyPriority: () => "",
    setProperty(name, value) {
      values.set(name, value);
      cascade = canonical();
      return true;
    },
    hasProperty: (name) => values.has(name),
    removeProperty(name) {
      const old = values.get(name) ?? "";
      values.delete(name);
      cascade = canonical();
      return old;
    },
    length: () => values.size,
    item: (index) => Array.from(values.keys())[index] ?? "",
    free() {
      stores.open--;
    },
  };
}

function openSheet(css: string): CSSStyleSheetCtor {
  page = new SheetDom(`<style>${css}</style>`);
  return openPage();
}

function openLink(css: string): { sheet: CSSStyleSheetCtor; link: LinkDom } {
  const link = new LinkDom("<link></link>");
  link.nodes[FIRST_ID].attributes = ["rel", "stylesheet", "href", "a.css"];
  linked = { state: "clean", text: css };
  page = link;
  return { sheet: openPage(), link };
}

// The sheet of the first node in the markup, a style element or a link. The page is built for
// each test, so no rule or store of an earlier one is left.
function openPage(): CSSStyleSheetCtor {
  stores = { made: 0, open: 0, bases: [], broken: false };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
    createRuleStyleDeclaration: openStore,
    canonicalizePageSelectors: (prelude) => prelude,
    getExternalSheetRules: () => linked,
  });
  const { sheet } = firstElement();
  if (!(sheet instanceof CSSStyleSheetCtor)) throw new Error("the element has no sheet");
  return sheet;
}

function firstElement(): Element {
  const element = nodeFor(FIRST_ID);
  if (!(element instanceof Element)) throw new Error("the page has no element");
  return element;
}

const numbered = (count: number): string =>
  Array.from({ length: count }, (_, i) => `.c${i}{color:red}`).join("\n");

const styleText = (): string => page.textContent(STYLE_ID);
const read = (rule: object, name: string): unknown => Reflect.get(rule, name);
const selectors = (rules: Iterable<object>): unknown[] =>
  Array.from(rules, (rule) => read(rule, "selectorText"));

function childRules(rule: object): object[] {
  const rules = read(rule, "cssRules");
  if (!Array.isArray(rules)) throw new Error("the rule has no child rules");
  return rules;
}

function styleOf(rule: object): CSSStyleDeclarationCls {
  const style = read(rule, "style");
  if (!(style instanceof CSSStyleDeclarationCls)) throw new Error("the rule has no style");
  return style;
}

function call(target: object, method: string, ...args: unknown[]): unknown {
  const fn = read(target, method);
  if (typeof fn !== "function") throw new Error(`no method ${method}`);
  return Reflect.apply(fn, target, args);
}

// Adopts the sheet and returns a reader of its mirror, the style element that feeds the cascade.
// The mirror goes at the end of the body, behind the page's own style element.
function adopt(sheet: CSSStyleSheetCtor): () => string {
  adoptedStyleSheets.push(sheet);
  return () => {
    const [own, mirror, ...rest] = page.querySelectorAll("style");
    expect(own).toBe(STYLE_ID);
    expect(rest).toEqual([]);
    return page.textContent(mirror);
  };
}

afterEach(() => {
  adoptedStyleSheets.splice(0);
  vi.unstubAllGlobals();
});

it("reading the length and one rule builds only that rule", () => {
  const rules = openSheet(numbered(1000)).cssRules;
  expect(rules.length).toBe(1000);
  expect(rules[10].type).toBe(1);
  expect(page.built).toEqual([]);

  expect(read(rules[500], "selectorText")).toBe(".c500");
  expect(read(rules[500], "selectorText")).toBe(".c500");
  expect(page.built).toEqual([".c500"]);
  expect(stores.made).toBe(0);
});

it("a group rule leaves its children unbuilt until they are read", () => {
  const sheet = openSheet("@media print{.a{color:red}.b{color:red}}.c{color:red}");
  const children = childRules(sheet.cssRules[0]);
  expect(children.length).toBe(2);
  expect(page.built).toEqual([]);

  expect(read(children[1], "selectorText")).toBe(".b");
  expect(page.built).toEqual([".b"]);
});

it("the text of every rule leaves no parsed block behind", () => {
  const rules = openSheet(numbered(200)).cssRules;
  const texts = rules.map((rule) => rule.cssText);
  expect(texts[3]).toBe(".c3 { color: red; }");
  expect(stores).toMatchObject({ made: 200, open: 0 });
  expect(rules.map((rule) => rule.cssText)).toEqual(texts);
  expect(stores.open).toBe(0);

  const style = styleOf(rules[3]);
  expect(style.getPropertyValue("color")).toBe("red");
  expect(stores.open).toBe(1);
  const { made } = stores;
  expect(rules[3].cssText).toBe(texts[3]);
  expect(styleOf(rules[3])).toBe(style);
  expect(style.parentRule).toBe(rules[3]);
  expect(stores.made).toBe(made);
});

it("a rule stays the same object while others come and go", () => {
  const sheet = openSheet(numbered(3));
  const rules = sheet.cssRules;
  const [first, second, third] = rules;
  Reflect.set(third, "note", "kept");
  expect(rules[0]).toBe(first);

  sheet.insertRule(".new{color:red}", 1);
  expect(rules.length).toBe(4);
  sheet.deleteRule(0);
  expect(sheet.cssRules).toBe(rules);
  expect(rules.length).toBe(3);
  expect(selectors(rules)).toEqual([".new", ".c1", ".c2"]);
  expect(rules[1]).toBe(second);
  expect(rules.item(2)).toBe(third);
  expect(read(rules[2], "note")).toBe("kept");
  expect(rules[3]).toBeUndefined();
  expect(rules.item(3)).toBeNull();
  expect(read(first, "selectorText")).toBe(".c0");
});

it("edits write the rules in order, with the author's text for untouched ones", () => {
  const sheet = openSheet(".a  .b{color:red}.c{margin:0}");
  const rules = sheet.cssRules;
  // Reading must not change what a later edit writes: neither the text of a rule nor its style
  // makes the declarations canonical.
  expect(rules[0].cssText).toBe(".a .b { color: red; }");
  expect(styleOf(rules[1]).getPropertyValue("margin")).toBe("0");

  sheet.insertRule(".x{top:1px}", 1);
  expect(styleText()).toBe(".a .b { color:red }\n.x { top:1px }\n.c { margin:0 }");
  sheet.insertRule(".last{top:2px}", 3);
  expect(styleText()).toBe(
    ".a .b { color:red }\n.x { top:1px }\n.c { margin:0 }\n.last { top:2px }",
  );
  sheet.deleteRule(0);
  expect(styleText()).toBe(".x { top:1px }\n.c { margin:0 }\n.last { top:2px }");
  styleOf(rules[1]).setProperty("margin", "1px");
  expect(styleText()).toBe(".x { top:1px }\n.c { margin: 1px; }\n.last { top:2px }");
  expect(selectors(sheet.cssRules)).toEqual([".x", ".c", ".last"]);
});

it("the same list follows a rewritten style text", () => {
  const sheet = openSheet(numbered(3));
  const rules = sheet.cssRules;
  const [old] = rules;
  page.setNodeText(TEXT_ID, ".z{color:red}");
  expect(sheet.cssRules).toBe(rules);
  expect(selectors(rules)).toEqual([".z"]);
  expect(rules[0]).not.toBe(old);
  expect(old.cssText).toBe(".c0 { color: red; }");
});

it("nested groups keep identity, parents and order", () => {
  const sheet = openSheet(
    "@layer base{@media print{.a{color:red}}}" +
      "@supports (display:grid){.b{color:red}}" +
      "@container card (width > 1px){.c{color:red}}" +
      ".d{color:red;& .e{top:0}}",
  );
  const [layer, supports, container, nesting] = sheet.cssRules;
  expect(sheet.cssRules.map((rule) => rule.type)).toEqual([0, 12, 0, 1]);
  expect(read(layer, "name")).toBe("base");
  expect(read(supports, "conditionText")).toBe("(display:grid)");
  expect(read(container, "conditionText")).toBe("card (width > 1px)");
  expect(read(container, "containerName")).toBe("card");
  expect(read(container, "containerQuery")).toBe("(width > 1px)");

  const [media] = childRules(layer);
  const [first] = childRules(media);
  expect(read(media, "conditionText")).toBe("print");
  expect(read(media, "parentRule")).toBe(layer);
  expect(read(first, "parentRule")).toBe(media);
  expect(read(first, "parentStyleSheet")).toBe(sheet);

  expect(call(media, "insertRule", ".f{top:0}", 1)).toBe(1);
  call(media, "insertRule", ".g{top:0}", 0);
  call(media, "deleteRule", 2);
  expect(childRules(layer)[0]).toBe(media);
  expect(childRules(media)[1]).toBe(first);
  expect(selectors(childRules(media))).toEqual([".g", ".a"]);
  const nested = childRules(nesting);
  expect(nested).toHaveLength(1);
  expect(read(nested[0], "selectorText")).toBe("& .e");
  expect(read(nested[0], "parentRule")).toBe(nesting);
  expect(read(nested[0], "parentStyleSheet")).toBe(sheet);
  expect(childRules(nesting)).toBe(nested);
  expect(styleText()).toBe(
    "@layer base {\n  @media print {\n  .g { top:0 }\n  .a { color:red }\n}\n}\n" +
      "@supports (display:grid) {\n  .b { color:red }\n}\n" +
      "@container card (width > 1px) {\n  .c { color:red }\n}\n" +
      ".d { color:red;& .e{top:0} }",
  );
});

it("keyframes, font faces and page margins write their declarations", () => {
  const { cssRules: rules } = openSheet(
    "@keyframes k{from{top:0}to{top:1px}}" +
      "@font-face{font-family:F}" +
      "@page{margin:0;@top-left{color:red}}",
  );
  const frames = childRules(rules[0]);
  expect(read(rules[0], "0")).toBe(frames[0]);
  expect(frames.map((frame) => read(frame, "keyText"))).toEqual(["from", "to"]);
  expect(rules[1].cssText).toBe("@font-face { font-family: F; }");
  expect(rules[2].cssText).toBe("@page { margin: 0; @top-left { color: red; } }");
  expect(stores.open).toBe(0);

  styleOf(frames[1]).setProperty("top", "2px");
  expect(styleText()).toBe(
    "@keyframes k {\n  from { top:0 }\n  to { top: 2px; }\n}\n" +
      "@font-face { font-family:F }\n" +
      "@page { margin:0; @top-left { color:red } }",
  );
});

it("a font feature rule writes its new family", () => {
  const sheet = openSheet("@font-feature-values One{@styleset{a:1}}");
  const [rule] = sheet.cssRules;
  Reflect.set(rule, "fontFamily", "Two");
  expect(styleText()).toBe("@font-feature-values Two { @styleset { a: 1; } }");
  expect(sheet.cssRules[0]).toBe(rule);
});

it("a rule read late has the base URL its sheet was parsed with", () => {
  const sheet = openSheet(".a{color:red}@media print{.b{color:red}}");
  const parsedWith = "https://example.test/old/";
  vi.stubGlobal("document", { baseURI: parsedWith });
  const [style, media] = sheet.cssRules;
  vi.stubGlobal("document", { baseURI: "https://example.test/new/" });
  expect(style.cssText).toBe(".a { color: red; }");
  expect(media.cssText).toBe("@media print {\n  .b { color: red; }\n}");
  expect(stores.bases).toEqual([parsedWith, parsedWith]);
});

it("a long run of insertRule calls does constant work per rule", () => {
  const count = 5000;
  const sheet = openSheet("");
  const textReads = vi.spyOn(page, "textContent");
  for (let i = 0; i < count; i++) sheet.insertRule(`.c${i}{color:red}`, i);
  expect(sheet.cssRules.length).toBe(count);
  expect(textReads.mock.calls.length).toBeLessThanOrEqual(2);
  expect(page.built.length).toBeLessThanOrEqual(2 * count);
  expect(stores.made).toBe(0);
  expect(styleText().split("\n")).toHaveLength(count);
});

it("a large constructed sheet parses only the block that the page changed", () => {
  const count = 2000;
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  const mirror = adopt(sheet);
  sheet.replaceSync(numbered(count));
  const lines = mirror().split("\n");
  expect(lines).toHaveLength(count);
  expect(lines[count - 1]).toBe(`.c${count - 1} { color:red }`);
  expect(stores.made).toBe(0);

  styleOf(sheet.cssRules[7]).setProperty("color", "blue");
  sheet.insertRule(".last{top:0}", count);
  lines[7] = ".c7 { color: blue; }";
  lines.push(".last { top:0 }");
  expect(mirror()).toBe(lines.join("\n"));
  expect(stores).toMatchObject({ made: 1, open: 1 });
});

it("a mirror has groups, keyframes and nested rules as the author wrote them", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  const mirror = adopt(sheet);
  sheet.replaceSync(
    "@layer base{@media print{.a{color:red}}}" +
      "@keyframes k{from{top:0}}" +
      ".d{color:red;& .e{top:0}}",
  );
  expect(mirror()).toBe(
    "@layer base {\n  @media print {\n  .a { color:red }\n}\n}\n" +
      "@keyframes k {\n  from { top:0 }\n}\n" +
      ".d { color:red;& .e{top:0} }",
  );
  expect(stores.made).toBe(0);
});

it.each([
  ["bracket", "width:[1px"],
  ["comment", "width:1px /* no end"],
])("an open %s in a mirrored rule does not reach the next one", (_, open) => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  const mirror = adopt(sheet);
  sheet.insertRule(".b{color:red}", 0);
  sheet.insertRule(`.a{color:red;${open}}`, 0);
  expect(mirror().startsWith(".a { color: red;")).toBe(true);
  expect(mirror().endsWith("\n.b { color:red }")).toBe(true);
  expect(stores).toMatchObject({ made: 1, open: 0 });
});

it("a base URL parses only the rules that hide a URL", () => {
  openSheet("");
  const baseURL = "https://cdn.test/css/";
  const sheet = new CSSStyleSheetCtor({ baseURL });
  const mirror = adopt(sheet);
  sheet.replaceSync(
    ".a{background:url(a.png)}" +
      ".b{background:image-set('b.png' 1x)}" +
      ".c{background:url(c\\ c.png)}",
  );
  const [plain, imageSet, escaped] = mirror().split("\n");
  expect(plain).toBe(`.a { background:url("${baseURL}a.png") }`);
  expect(imageSet).toMatch(/^\.b \{ background: /);
  expect(escaped).toMatch(/^\.c \{ background: /);
  expect(stores).toMatchObject({ made: 2, open: 0, bases: [baseURL, baseURL] });
});

it("a tail insert into an adopted sheet sends only the new rule", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor({ media: "print" });
  const mirror = adopt(sheet);
  const count = 1000;
  for (let i = 0; i < count; i++) sheet.insertRule(`.c${i}{color:red}`, i);
  const lines = Array.from({ length: count }, (_, i) => `.c${i} { color:red }`);
  expect(page.texts).toEqual([lines[0], ...lines.slice(1).map((line) => "\n" + line)]);
  expect(mirror()).toBe(lines.join("\n"));
  expect(page.attributeWrites.filter((name) => name === "media")).toHaveLength(1);

  sheet.media.mediaText = "screen";
  sheet.media.mediaText = "";
  expect(page.attributeWrites.filter((name) => name === "media")).toHaveLength(3);
});

it("a sheet that nobody adopted does not join its rules", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  const join = vi.spyOn(Array.prototype, "join");
  for (let i = 0; i < 50; i++) sheet.insertRule(`.c${i}{color:red}`, i);
  sheet.deleteRule(3);
  const joins = join.mock.calls.filter(([separator]) => separator === "\n").length;
  join.mockRestore();
  expect(joins).toBe(0);
  expect(page.texts).toEqual([]);
  expect(adopt(sheet)().split("\n")).toHaveLength(49);
});

it("tail inserts mix with every other edit", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor({ baseURL: "https://cdn.test/css/" });
  const mirror = adopt(sheet);
  sheet.insertRule(".a{top:0}", 0);
  sheet.insertRule(".b{background:url(b.png)}", 1);
  const b = '.b { background:url("https://cdn.test/css/b.png") }';
  expect(mirror()).toBe(`.a { top:0 }\n${b}`);
  sheet.insertRule(".first{top:0}", 0);
  sheet.insertRule(".last{top:0}", 3);
  expect(mirror()).toBe(`.first { top:0 }\n.a { top:0 }\n${b}\n.last { top:0 }`);
  sheet.deleteRule(3);
  sheet.deleteRule(1);
  sheet.insertRule(".end{top:0}", 2);
  expect(mirror()).toBe(`.first { top:0 }\n${b}\n.end { top:0 }`);

  sheet.disabled = true;
  sheet.insertRule(".hidden{top:0}", 3);
  expect(mirror()).toBe("");
  sheet.disabled = false;
  expect(mirror()).toBe(`.first { top:0 }\n${b}\n.end { top:0 }\n.hidden { top:0 }`);
});

it("a mirror that the page holds or changed gets the whole text", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  const mirror = adopt(sheet);
  sheet.insertRule(".a{top:0}", 0);
  const mirrorId = page.querySelectorAll("style")[1];
  const held = nodeFor(page.childIds(mirrorId)[0]);
  sheet.insertRule(".b{top:0}", 1);
  expect(page.texts.at(-1)).toBe(".a { top:0 }\n.b { top:0 }");
  expect(held?.textContent).toBe(".a { top:0 }");

  page.appendChildNode(mirrorId, page.createTextNode("i{}"));
  sheet.insertRule(".c{top:0}", 2);
  expect(mirror()).toBe(".a { top:0 }\n.b { top:0 }\n.c { top:0 }");
});

it("a constructed sheet keeps its rules but no parsed block", () => {
  openSheet("");
  const sheet = new CSSStyleSheetCtor();
  sheet.replaceSync(".a{color:red}@media print{.b{top:0}}");
  const [first, media] = sheet.cssRules;
  sheet.insertRule(".c{top:0}", 0);
  expect(sheet.cssRules[1]).toBe(first);
  expect(sheet.cssRules[2]).toBe(media);
  expect(sheet.cssRules.map((rule) => rule.cssText)).toEqual([
    ".c { top: 0; }",
    ".a { color: red; }",
    "@media print {\n  .b { top: 0; }\n}",
  ]);
  expect(stores.open).toBe(0);
});

it("a linked sheet hands its rules over with the first edit, and then one rule per edit", () => {
  const { sheet, link } = openLink(numbered(1000));
  expect(Array.from(sheet.cssRules, (rule) => rule.cssText)).toHaveLength(1000);
  expect(link.handovers).toBe(0);

  sheet.insertRule(".x{top:1px}", 1);
  expect(link.handovers).toBe(1);
  expect(link.held).toHaveLength(1001);
  expect(link.held?.slice(0, 2)).toEqual([".c0 { color:red }", ".x { top:1px }"]);

  for (let i = 1000; i > 2; i--) sheet.deleteRule(i);
  styleOf(sheet.cssRules[2]).setProperty("color", "lime");
  sheet.insertRule(".y{top:2px}", 3);
  expect(link.handovers).toBe(1);
  expect(link.held).toEqual([
    ".c0 { color:red }",
    ".x { top:1px }",
    ".c1 { color: lime; }",
    ".y { top:2px }",
  ]);
  expect(link.texts.filter(Boolean)).toEqual([".c1 { color: lime; }", ".y { top:2px }"]);
});

it("an edit inside a rule of a linked sheet sends the rule of the sheet around it", () => {
  const { sheet, link } = openLink(
    ".a{color:red}@media print{.b{color:red}@supports (top:0){.c{top:0}}}.d{top:0}",
  );
  const [plain, media] = sheet.cssRules;
  const [inner, supports] = childRules(media);
  Reflect.set(plain, "selectorText", ".z");
  Reflect.set(media, "media", "screen");
  styleOf(inner).setProperty("color", "lime");
  call(supports, "insertRule", ".e{top:1px}", 1);
  expect(link.handovers).toBe(1);
  expect(link.held?.[0]).toBe(".z { color:red }");
  expect(link.held?.[1]).toContain("@media screen {");
  expect(link.held?.[1]).toContain(".b { color: lime; }");
  expect(link.held?.[1]).toContain(".e { top:1px }");
  expect(link.held?.[2]).toBe(".d { top:0 }");

  sheet.deleteRule(1);
  const sent = link.texts.length;
  styleOf(inner).setProperty("color", "blue");
  expect(link.texts).toHaveLength(sent);
  expect(link.held).toEqual([".z { color:red }", ".d { top:0 }"]);
});

it("each load of a link makes a new sheet, and the old one can no longer change the page", () => {
  const { sheet: old, link } = openLink(".a{color:red}");
  const [rule] = old.cssRules;
  old.insertRule(".x{top:1px}", 1);
  const owner = firstElement();
  link.held = null;
  link.load = 0;
  expect(owner.sheet).toBe(old);
  expect(old.ownerNode).toBe(owner);

  link.load = 2;
  linked = { state: "clean", text: ".b{color:red}" };
  const { sheet } = owner;
  expect(sheet).not.toBe(old);
  expect(owner.sheet).toBe(sheet);
  expect(old.ownerNode).toBeNull();
  expect(selectors(old.cssRules)).toEqual([".a", ".x"]);
  styleOf(rule).setProperty("color", "blue");
  old.insertRule(".y{top:2px}", 0);
  old.disabled = true;
  expect(old.disabled).toBe(true);
  expect(link.held).toBeNull();
  expect(link.disabled).toEqual([]);

  expect(sheet?.disabled).toBe(false);
  sheet?.insertRule(".y{top:2px}", 1);
  expect(link.held).toEqual([".b { color:red }", ".y { top:2px }"]);
});

it("a style element sends only the changed rule and keeps its text", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  page = link;
  const sheet = openPage();
  expect(selectors(sheet.cssRules)).toEqual([".a"]);
  sheet.insertRule(".b{top:0}", 1);
  sheet.insertRule(".c{top:0}", 1);
  sheet.deleteRule(0);
  expect(selectors(sheet.cssRules)).toEqual([".c", ".b"]);
  expect(link.handovers).toBe(1);
  expect(link.held).toEqual([".c { top:0 }", ".b { top:0 }"]);
  expect(link.texts.filter(Boolean)).toEqual([".c { top:0 }"]);
  expect(styleText()).toBe(".a{color:red}");
});

it("a hundred insertRule calls on a style send each rule once, not the whole sheet", () => {
  const link = new LinkDom("<style></style>");
  page = link;
  const sheet = openPage();
  const textReads = vi.spyOn(page, "textContent");
  const count = 100;
  for (let i = 0; i < count; i++) sheet.insertRule(`.c${i}{color:red}`, 0);
  expect(sheet.cssRules.length).toBe(count);
  expect(textReads.mock.calls.length).toBeLessThanOrEqual(2);
  expect(link.handovers).toBe(1);
  const sent = link.texts.filter(Boolean);
  expect(sent).toHaveLength(count - 1);
  expect(sent.every((text) => !text.includes("\n") && text.includes("{ color:red }"))).toBe(true);
  expect(styleText()).toBe("");
});

it("a style element sends the rule around a nested edit", () => {
  const link = new LinkDom("<style>.a{color:red}@media print{.b{color:red}}</style>");
  page = link;
  const sheet = openPage();
  const [plain, media] = sheet.cssRules;
  Reflect.set(plain, "selectorText", ".z");
  expect(link.handovers).toBe(1);
  expect(link.held?.[0]).toBe(".z { color:red }");
  const [nested] = childRules(media);
  Reflect.set(nested, "selectorText", ".q");
  Reflect.set(media, "media", "screen");
  expect(link.handovers).toBe(1);
  expect(link.held?.[1]).toContain("@media screen {");
  expect(link.held?.[1]).toContain(".q { color:red }");
  sheet.insertRule("@layer one { .c { top:0 } }", 2);
  expect(link.held).toHaveLength(3);
  expect(link.held?.[2]).toContain("@layer one {");
  expect(styleText()).toBe(".a{color:red}@media print{.b{color:red}}");
});

it("a style element keeps the @import and @namespace limits", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  page = link;
  const sheet = openPage();
  expect(() => sheet.insertRule("@import url(x.css);", 1)).toThrow(/precede/);
  expect(() => sheet.insertRule("@namespace svg url(x);", 1)).toThrow(/precede/);
  sheet.insertRule("@namespace svg url(x);", 0);
  sheet.insertRule("@import url(y.css);", 0);
  expect(link.held?.[0]).toMatch(/^@import/);
  expect(link.held?.[1]).toMatch(/^@namespace/);
  expect(link.held?.slice(2).map((rule) => rule.replace(/\s+/g, ""))).toEqual([".a{color:red}"]);
  expect(styleText()).toBe(".a{color:red}");
});

it("a style element takes new text after edits and keeps its rules when the text is the same", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  page = link;
  const sheet = openPage();
  sheet.insertRule(".b{top:0}", 1);
  expect(selectors(sheet.cssRules)).toEqual([".a", ".b"]);
  page.setNodeText(TEXT_ID, ".a{color:red}");
  expect(selectors(sheet.cssRules)).toEqual([".a", ".b"]);
  expect(link.handovers).toBe(1);
  page.setNodeText(TEXT_ID, ".z{top:1px}");
  expect(selectors(sheet.cssRules)).toEqual([".z"]);
  sheet.insertRule(".c{top:2px}", 1);
  expect(link.handovers).toBe(2);
  expect(link.held?.map((rule) => rule.replace(/\s+/g, ""))).toEqual([
    ".z{top:1px}",
    ".c{top:2px}",
  ]);
  expect(styleText()).toBe(".z{top:1px}");
});

it("a detached style element loses its edits and gets a new sheet, as in Chrome", () => {
  const link = new LinkDom("<style>.a{color:red}</style><div></div>");
  page = link;
  const sheet = openPage();
  sheet.insertRule(".b{top:0}", 1);
  expect(selectors(sheet.cssRules)).toEqual([".a", ".b"]);
  page.removeNode(STYLE_ID);
  expect(firstElement().sheet).toBeNull();
  page.appendChildNode(BODY_ID, STYLE_ID);
  const moved = firstElement().sheet;
  expect(moved).not.toBe(sheet);
  expect(selectors(moved.cssRules)).toEqual([".a"]);
  moved.insertRule(".b{top:0}", 1);
  page.insertBeforeNode(BODY_ID, STYLE_ID, FIRST_ID + 2);
  const again = firstElement().sheet;
  expect(again).not.toBe(moved);
  expect(selectors(again.cssRules)).toEqual([".a"]);
});

it("a sheet whose text has not arrived takes no edits", () => {
  const { sheet, link } = openLink("");
  linked = { state: "pending" };
  sheet.insertRule(".a{top:0}", 0);
  expect(link.handovers).toBe(0);
  linked = { state: "clean", text: ".b{top:0}" };
  expect(selectors(sheet.cssRules)).toEqual([".b"]);
});

it("a cross-origin sheet stays closed to edits but can be disabled", () => {
  const { sheet, link } = openLink("");
  linked = { state: "denied" };
  expect(sheet.cssRules).toHaveLength(0);
  expect(() => sheet.insertRule(".a{top:0}", 0)).toThrow(/cross-origin/);
  expect(() => sheet.deleteRule(0)).toThrow(/cross-origin/);
  expect(link.handovers).toBe(0);
  sheet.disabled = true;
  sheet.disabled = true;
  sheet.disabled = false;
  expect(link.disabled).toEqual([true, false]);
});

it("a disabled style element stays disabled through its edits", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  page = link;
  const sheet = openPage();
  sheet.disabled = true;
  sheet.insertRule(".b{top:0}", 0);
  sheet.insertRule(".c{top:0}", 2);
  sheet.deleteRule(0);
  expect(link.disabled).toEqual([true, true, true, true]);
  sheet.disabled = false;
  sheet.deleteRule(0);
  expect(link.disabled).toEqual([true, true, true, true, false]);
});

it("the disabled property of a style element is the state of its sheet", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  page = link;
  const sheet = openPage();
  const style = firstElement();
  style.disabled = true;
  expect([style.disabled, sheet.disabled]).toEqual([true, true]);
  sheet.disabled = false;
  expect(style.disabled).toBe(false);
  expect(link.disabled).toEqual([true, false]);
  expect(link.attributeWrites).toEqual([]);

  link.hasSheet = false;
  style.disabled = true;
  expect(style.disabled).toBe(false);
  expect(link.disabled).toEqual([true, false]);
});

it("the disabled property of a link is its attribute, and the link then has no sheet", () => {
  const { sheet, link } = openLink(".a{color:red}");
  const owner = firstElement();
  owner.disabled = true;
  expect(link.attributeWrites).toEqual(["disabled"]);
  expect(link.disabled).toEqual([]);
  expect([owner.disabled, owner.sheet, sheet.ownerNode]).toEqual([true, null, null]);
});

it("an edit keeps the state that a script gave to a sheet with a title", () => {
  const link = new LinkDom("<style>.a{color:red}</style>");
  link.nodes[FIRST_ID].attributes = ["title", "dark"];
  link.disabled.push(true);
  page = link;
  const sheet = openPage();
  expect(sheet.disabled).toBe(true);
  sheet.insertRule(".b{top:0}", 0);
  expect(link.disabled).toEqual([true, true]);
  sheet.disabled = false;
  sheet.insertRule(".c{top:0}", 0);
  expect(link.disabled).toEqual([true, true, false, false]);
});

it("a page that holds the style of every rule holds no parsed block", async () => {
  const rules = openSheet(numbered(2000)).cssRules;
  const styles = rules.map(styleOf);
  expect(stores.made).toBe(0);
  expect(styles.map((style) => style.getPropertyValue("color"))).toEqual(rules.map(() => "red"));
  expect(stores.made).toBe(2000);
  expect(stores.open).toBeLessThanOrEqual(32);
  await Promise.resolve();
  expect(stores.open).toBe(0);

  expect(rules.map(styleOf).every((style, index) => style === styles[index])).toBe(true);
  expect(read(styles[7], "color")).toBe("red");
  expect(styles[7].parentRule).toBe(rules[7]);
  expect(stores.made).toBe(2001);
});

it("many reads of one rule parse it once", () => {
  const [rule, other] = openSheet(".a{color:red;top:0}.b{color:red}").cssRules;
  for (let i = 0; i < 100; i++) {
    expect(styleOf(rule).length).toBe(2);
    expect(Array.from(styleOf(rule))).toEqual(["color", "top"]);
    expect(read(styleOf(other), "color")).toBe("red");
  }
  expect(stores.made).toBe(2);
});

it("what a page puts on the style of a rule or keeps for it stays", async () => {
  const [rule] = openSheet(".a{color:red}").cssRules;
  const seen = new WeakMap<object, string>([[styleOf(rule), "known"]]);
  Reflect.set(styleOf(rule), "mark", 1);
  expect(read(styleOf(rule), "color")).toBe("red");
  await Promise.resolve();
  expect(read(styleOf(rule), "mark")).toBe(1);
  expect(Reflect.ownKeys(styleOf(rule))).toEqual(["mark"]);
  expect(seen.get(styleOf(rule))).toBe("known");
  expect(styleText()).toBe(".a{color:red}");
});

it("a block that the page changed stays, and an unchanged write changes nothing", async () => {
  const [rule, other] = openSheet(".a{color:red}.b{top:0}").cssRules;
  styleOf(rule).setProperty("color", "lime");
  expect(styleOf(other).removeProperty("color")).toBe("");
  await Promise.resolve();
  expect(stores.open).toBe(1);
  expect(styleOf(rule).getPropertyValue("color")).toBe("lime");
  expect(rule.cssText).toBe(".a { color: lime; }");
  expect(styleText()).toBe(".a { color: lime; }\n.b { top:0 }");
  Reflect.deleteProperty(styleOf(rule), "color");
  expect(rule.cssText).toBe(".a { }");
  expect(styleText()).toBe(".a { }\n.b { top:0 }");
});

it("an iteration goes on while the page reads many other rules", () => {
  const [first, ...others] = openSheet(`.a{color:red;top:0;left:0}${numbered(100)}`).cssRules;
  const names: string[] = [];
  for (const name of styleOf(first)) {
    names.push(name);
    for (const other of others) expect(styleOf(other).length).toBe(1);
  }
  expect(names).toEqual(["color", "top", "left"]);
});

it("a rule that the engine cannot parse still has the declarations of its text", () => {
  const [rule] = openSheet(".a{color:red;margin-top:1px}").cssRules;
  stores.broken = true;
  const style = styleOf(rule);
  expect(Array.from(style)).toEqual(["color", "margin-top"]);
  expect([read(style, "marginTop"), style.item(5), "color" in style]).toEqual(["1px", "", true]);
  style.setProperty("color", "");
  style.setProperty("left", "2px");
  expect(style.removeProperty("margin-top")).toBe("1px");
  expect(rule.cssText).toBe(".a { left: 2px; }");
  expect(styleText()).toBe(".a { left: 2px; }");
});

it("nested style rules expose cssRules, parents and cssText", () => {
  const sheet = openSheet("div { .a { color: red } }");
  const [outer] = sheet.cssRules;
  const nested = childRules(outer);
  expect(nested).toHaveLength(1);
  const child = nested[0];
  expect(read(child, "type")).toBe(1);
  expect(read(child, "selectorText")).toBe("& .a");
  expect(read(child, "parentRule")).toBe(outer);
  expect(read(child, "parentStyleSheet")).toBe(sheet);
  expect(read(child, "cssText")).toBe("& .a { color: red; }");
  expect(read(outer, "cssText")).toBe("div {\n  & .a { color: red; }\n}");
  expect(styleOf(outer).cssText).toBe("");
  expect(childRules(outer)).toBe(nested);
});

it.each([
  [".a", "& .a"],
  ["> .a", "& > .a"],
  ["+ .a", "& + .a"],
  ["~ .a", "& ~ .a"],
  ["> &", "& > &"],
  ["&.a", "&.a"],
  ["&", "&"],
  [".x &", ".x &"],
  [":is(& .a)", ":is(& .a)"],
  [":is(.a, & .b)", ":is(.a, & .b)"],
  [":has(&)", ":has(&)"],
  ['[data-x="&"]', '& [data-x="&"]'],
  [".\\&", "& .\\&"],
  [".a, > .b, .c &, > &", "& .a, & > .b, .c &, & > &"],
  ["width:is(.a0)", "& width:is(.a0)"],
  ["not-a-property:is(.a0)", "& not-a-property:is(.a0)"],
])("nested selector %s canonicalizes to %s", (selector, expected) => {
  const sheet = openSheet(`div { ${selector} { color: red } }`);
  const [outer] = sheet.cssRules;
  const [child] = childRules(outer);
  expect(read(child, "selectorText")).toBe(expected);
});

it("mixed nested declarations become CSSNestedDeclarations", () => {
  const sheet = openSheet(
    "div { color: blue; .a { top: 1px } margin: 1px; padding: 2px; .b { left: 2px } right: 3px; }",
  );
  const [outer] = sheet.cssRules;
  expect(styleOf(outer).cssText).toBe("color: blue;");
  const rules = childRules(outer);
  expect(rules).toHaveLength(4);
  expect(read(rules[0], "selectorText")).toBe("& .a");
  const firstNd = rules[1];
  expect(firstNd).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(firstNd).toBeInstanceOf(CSSRuleInterface);
  expect(read(firstNd, "type")).toBe(0);
  expect(read(firstNd, "parentRule")).toBe(outer);
  expect(read(firstNd, "parentStyleSheet")).toBe(sheet);
  expect(styleOf(firstNd).parentRule).toBe(firstNd);
  expect(read(firstNd, "cssText")).toBe("margin: 1px; padding: 2px;");
  expect(read(rules[2], "selectorText")).toBe("& .b");
  const secondNd = rules[3];
  expect(secondNd).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(read(secondNd, "cssText")).toBe("right: 3px;");
  expect(read(outer, "cssText")).toBe(
    "div {\n  color: blue;\n  & .a { top: 1px; }\n  margin: 1px; padding: 2px;\n" +
      "  & .b { left: 2px; }\n  right: 3px;\n}",
  );
  expect(() => new CSSNestedDeclarationsCls()).toThrow(TypeError);
});

it("empty CSSNestedDeclarations are omitted from parent serialization", () => {
  const sheet = openSheet("div { .a { top: 1px } margin: 1px; padding: 2px; }");
  const [outer] = sheet.cssRules;
  const [, nd] = childRules(outer);
  expect(read(nd, "cssText")).toBe("margin: 1px; padding: 2px;");
  styleOf(nd).removeProperty("margin");
  styleOf(nd).removeProperty("padding");
  expect(read(nd, "cssText")).toBe("");
  expect(read(outer, "cssText")).toBe("div {\n  & .a { top: 1px; }\n}");

  const groupSheet = openSheet("div { @media screen { color: blue } }");
  const [wrapper] = groupSheet.cssRules;
  const [media] = childRules(wrapper);
  const [mediaNd] = childRules(media);
  expect(read(media, "cssText")).toBe("@media screen {\n  color: blue;\n}");
  styleOf(mediaNd).removeProperty("color");
  expect(read(mediaNd, "cssText")).toBe("");
  expect(read(media, "cssText")).toBe("@media screen {\n}");

  const flatSheet = openSheet("div { color: blue; }");
  const [flat] = flatSheet.cssRules;
  expect(read(flat, "cssText")).toBe("div { color: blue; }");
  styleOf(flat).removeProperty("color");
  expect(read(flat, "cssText")).toBe("div { }");

  const collapseSheet = openSheet("div { color: blue; .a { top: 1px } margin: 1px; }");
  const [collapseOuter] = collapseSheet.cssRules;
  expect(childRules(collapseOuter)).toHaveLength(2);
  call(collapseOuter, "deleteRule", 0);
  const collapseRules = childRules(collapseOuter);
  expect(collapseRules).toHaveLength(1);
  expect(collapseRules[0]).toBeInstanceOf(CSSNestedDeclarationsCls);
  styleOf(collapseRules[0]).removeProperty("margin");
  expect(childRules(collapseOuter)).toHaveLength(1);
  expect(read(collapseOuter, "cssText")).toBe("div { color: blue; }");
  styleOf(collapseOuter).removeProperty("color");
  expect(read(collapseOuter, "cssText")).toBe("div { }");
});

it("nested media, supports, layer and container rules expose children", () => {
  const sheet = openSheet(
    "div {" +
      " @media screen { color: blue; .a { top: 1px } }" +
      " @supports (display: grid) { margin: 1px; & .b { left: 1px } }" +
      " @layer base { padding: 2px; }" +
      " @layer { right: 3px; }" +
      " @container card (width > 1px) { bottom: 4px; .c { top: 2px } }" +
      "}",
  );
  const [outer] = sheet.cssRules;
  const rules = childRules(outer);
  expect(rules).toHaveLength(5);
  const [media, supports, layerNamed, layerAnon, container] = rules;
  expect(read(media, "type")).toBe(4);
  expect(read(media, "conditionText")).toBe("screen");
  expect(read(media, "parentRule")).toBe(outer);
  expect(read(media, "parentStyleSheet")).toBe(sheet);
  expect(read(media, "cssText")).toBe("@media screen {\n  color: blue;\n  & .a { top: 1px; }\n}");
  const mediaRules = childRules(media);
  expect(mediaRules).toHaveLength(2);
  expect(mediaRules[0]).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(read(mediaRules[0], "parentRule")).toBe(media);
  expect(read(mediaRules[1], "selectorText")).toBe("& .a");

  expect(read(supports, "type")).toBe(12);
  expect(read(supports, "conditionText")).toBe("(display: grid)");
  expect(read(supports, "cssText")).toBe(
    "@supports (display: grid) {\n  margin: 1px;\n  & .b { left: 1px; }\n}",
  );
  expect(read(supports, "parentRule")).toBe(outer);

  expect(read(layerNamed, "type")).toBe(0);
  expect(read(layerNamed, "name")).toBe("base");
  expect(read(layerNamed, "cssText")).toBe("@layer base {\n  padding: 2px;\n}");
  expect(read(layerAnon, "type")).toBe(0);
  expect(read(layerAnon, "name")).toBe("");
  expect(read(layerAnon, "cssText")).toBe("@layer {\n  right: 3px;\n}");

  expect(container).toBeInstanceOf(CSSContainerRuleCls);
  expect(read(container, "type")).toBe(0);
  expect(read(container, "conditionText")).toBe("card (width > 1px)");
  expect(read(container, "containerName")).toBe("card");
  expect(read(container, "containerQuery")).toBe("(width > 1px)");
  expect(read(container, "parentRule")).toBe(outer);
  expect(read(container, "cssText")).toBe(
    "@container card (width > 1px) {\n  bottom: 4px;\n  & .c { top: 2px; }\n}",
  );
  const containerRules = childRules(container);
  expect(containerRules).toHaveLength(2);
  expect(containerRules[0]).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(read(containerRules[1], "selectorText")).toBe("& .c");
  expect(read(outer, "cssText")).toBe(
    "div {\n" +
      "  @media screen {\n  color: blue;\n  & .a { top: 1px; }\n}\n" +
      "  @supports (display: grid) {\n  margin: 1px;\n  & .b { left: 1px; }\n}\n" +
      "  @layer base {\n  padding: 2px;\n}\n" +
      "  @layer {\n  right: 3px;\n}\n" +
      "  @container card (width > 1px) {\n  bottom: 4px;\n  & .c { top: 2px; }\n}\n" +
      "}",
  );
});

it("deeply nested rules, top-level groups and unclosed blocks parse", () => {
  const deepSheet = openSheet(
    "div { @media screen { @supports (display: grid) { .a { color: red } color: blue; } } }",
  );
  const [deepOuter] = deepSheet.cssRules;
  const [deepMedia] = childRules(deepOuter);
  const [deepSupports] = childRules(deepMedia);
  const deepSupportsRules = childRules(deepSupports);
  expect(deepSupportsRules).toHaveLength(2);
  expect(read(deepSupportsRules[0], "selectorText")).toBe("& .a");
  expect(deepSupportsRules[1]).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(read(deepSupportsRules[1], "cssText")).toBe("color: blue;");
  expect(read(deepSupports, "parentRule")).toBe(deepMedia);
  expect(read(deepMedia, "parentRule")).toBe(deepOuter);
  expect(read(deepSupports, "cssText")).toBe(
    "@supports (display: grid) {\n  & .a { color: red; }\n  color: blue;\n}",
  );
  expect(read(deepMedia, "cssText")).toBe(
    "@media screen {\n  @supports (display: grid) {\n  & .a { color: red; }\n  color: blue;\n}\n}",
  );
  expect(read(deepOuter, "cssText")).toBe(
    "div {\n  @media screen {\n  @supports (display: grid) {\n  & .a { color: red; }\n  color: blue;\n}\n}\n}",
  );

  const groupSheet = openSheet("@media screen { div { .a { color: red } } }");
  const [media] = groupSheet.cssRules;
  const [div] = childRules(media);
  const [nested] = childRules(div);
  expect(read(div, "parentRule")).toBe(media);
  expect(read(nested, "parentRule")).toBe(div);
  expect(read(nested, "selectorText")).toBe("& .a");
  expect(read(media, "cssText")).toBe("@media screen {\n  div {\n  & .a { color: red; }\n}\n}");

  const openSheetCss = openSheet("div { @media screen { color: red; & { color: blue; }");
  const [openOuter] = openSheetCss.cssRules;
  const [openMedia] = childRules(openOuter);
  const openMediaRules = childRules(openMedia);
  expect(openMediaRules).toHaveLength(2);
  expect(openMediaRules[0]).toBeInstanceOf(CSSNestedDeclarationsCls);
  expect(read(openMediaRules[1], "selectorText")).toBe("&");
  expect(read(openMedia, "cssText")).toBe(
    "@media screen {\n  color: red;\n  & { color: blue; }\n}",
  );
});

it("custom properties, strings and rejected items tokenize correctly", () => {
  const plainSheet = openSheet("div { --custom: { foo: bar }; color: red; }");
  expect(childRules(plainSheet.cssRules[0])).toHaveLength(0);

  const mixedSheet = openSheet("div { .a { top: 1px } --custom: { foo: bar }; }");
  const mixedRules = childRules(mixedSheet.cssRules[0]);
  expect(mixedRules).toHaveLength(2);
  expect(mixedRules[1]).toBeInstanceOf(CSSNestedDeclarationsCls);

  const noSemiSheet = openSheet("div { --foo: { a: 1 } .a { top: 1px } }");
  expect(childRules(noSemiSheet.cssRules[0])).toHaveLength(0);

  const stringSheet = openSheet('div { content: "a;b{c}"; a[data-x="{}"] { color: red } }');
  const [stringOuter] = stringSheet.cssRules;
  const stringRules = childRules(stringOuter);
  expect(stringRules).toHaveLength(1);
  expect(read(stringRules[0], "selectorText")).toBe('& a[data-x="{}"]');
});

it("a value that is one block belongs to its declaration", () => {
  for (const value of ["{var(--x)}", "{ var(--x) } !important", "{a;b} /* c */"]) {
    const [rule] = openSheet(`div { color: ${value}; .a { top: 1px } }`).cssRules;
    const [nested, ...others] = childRules(rule);
    expect(others).toHaveLength(0);
    expect(read(nested, "selectorText")).toBe("& .a");
    expect(styleOf(rule).getPropertyValue("color")).toContain("{");
  }
  // With more after the block the text is a rule with a bad selector, and what follows it counts.
  const [rule] = openSheet("div { color: {var(--x)} .a { top: 1px } }").cssRules;
  page.rejectSelector = (s) => /:\s*$/.test(s);
  expect(childRules(rule)).toHaveLength(1);
  expect(styleOf(rule).getPropertyValue("color")).toBe("");
});

it("rejected selectors and disallowed at-rules stay out of cssRules", () => {
  const reject = (s: string) => /:\s*$|\b123|foo:bar/.test(s);

  const widthSheet = openSheet("div { width: {} $$$ foo0 foo1; }");
  page.rejectSelector = reject;
  expect(childRules(widthSheet.cssRules[0])).toHaveLength(0);
  expect(read(widthSheet.cssRules[0], "cssText")).toBe("div { }");

  const invalidSheet = openSheet("div { color: red; 123invalid { top: 1px } margin: 1px; }");
  page.rejectSelector = reject;
  const [invalidOuter] = invalidSheet.cssRules;
  expect(childRules(invalidOuter)).toHaveLength(0);
  expect(styleOf(invalidOuter).cssText).toBe("color: red; margin: 1px;");

  const mixedSheet = openSheet(
    "div { .a { top: 1px } color: blue; 123invalid { left: 2px } margin: 1px; }",
  );
  page.rejectSelector = reject;
  const [mixedOuter] = mixedSheet.cssRules;
  const mixedRules = childRules(mixedOuter);
  expect(mixedRules).toHaveLength(2);
  expect(read(mixedRules[1], "cssText")).toBe("color: blue; margin: 1px;");

  const atSheet = openSheet(
    "div { color: red; @keyframes k { from { top: 1px } } @layer a, b; " +
      "@font-face { font-family: x } margin: 1px; }",
  );
  page.rejectSelector = reject;
  expect(childRules(atSheet.cssRules[0])).toHaveLength(0);

  const badDeclSheet = openSheet("div { .a { top: 1px } color: [bad; }");
  page.rejectSelector = reject;
  expect(childRules(badDeclSheet.cssRules[0])).toHaveLength(1);

  const commentOnly = openSheet("div { /* c */ { color: red } }");
  expect(childRules(commentOnly.cssRules[0])).toHaveLength(0);
  const commentPart = openSheet("div { .a, /* c */ { color: red } }");
  expect(childRules(commentPart.cssRules[0])).toHaveLength(0);
});

it("cascade text preserves unexposed at-rules and rejected items in place", () => {
  const sheet = openSheet(
    "div { color: red; @scope (.x) { top: 1px } .a { left: 1px } " +
      "@starting-style { opacity: 0 } margin: 2px; } .other { color: blue; }",
  );
  const [outer, other] = sheet.cssRules;
  expect(childRules(outer)).toHaveLength(2);
  expect(read(outer, "cssText")).toContain("& .a { left: 1px; }");
  styleOf(other).setProperty("color", "green");
  const text = styleText();
  const tokens = [
    "color: red;",
    "@scope (.x) { top: 1px }",
    "& .a { left: 1px }",
    "@starting-style { opacity: 0 }",
    "margin: 2px;",
  ];
  let last = -1;
  for (const token of tokens) {
    const at = text.indexOf(token);
    expect(at).toBeGreaterThan(last);
    last = at;
  }

  const onlyUnexposed = openSheet("div { @scope (.x) { top: 1px } }");
  const [onlyOuter] = onlyUnexposed.cssRules;
  expect(childRules(onlyOuter)).toHaveLength(0);
  styleOf(onlyOuter).setProperty("color", "blue");
  expect(styleText()).toContain("color: blue;");
  expect(styleText()).toContain("@scope (.x) { top: 1px }");
  expect(styleText().indexOf("color: blue;")).toBeLessThan(
    styleText().indexOf("@scope (.x) { top: 1px }"),
  );

  const nestedGroup = openSheet(
    "div { @media screen { @scope (.x) { top: 1px } color: blue; } } .other { top: 0 }",
  );
  const [groupOuter, groupOther] = nestedGroup.cssRules;
  const [groupMedia] = childRules(groupOuter);
  expect(childRules(groupMedia)).toHaveLength(1);
  styleOf(groupOther).setProperty("top", "1px");
  expect(styleText()).toContain("@scope (.x) { top: 1px }");

  const rejectedSheet = openSheet(
    "div { color: red; 123invalid { top: 1px } margin: 1px; } .other { top: 0 }",
  );
  page.rejectSelector = (s) => /\b123/.test(s);
  const [rejectedOuter, rejectedOther] = rejectedSheet.cssRules;
  expect(childRules(rejectedOuter)).toHaveLength(0);
  styleOf(rejectedOther).setProperty("top", "1px");
  const rejectedText = styleText();
  const redAt = rejectedText.indexOf("color: red;");
  const invalidAt = rejectedText.indexOf("123invalid { top: 1px }");
  const marginAt = rejectedText.indexOf("margin: 1px;");
  expect(redAt).toBeGreaterThanOrEqual(0);
  expect(invalidAt).toBeGreaterThan(redAt);
  expect(marginAt).toBeGreaterThan(invalidAt);

  const trailingSheet = openSheet(
    "div { .a { top: 1px } color: blue; @starting-style { color: green; } } .other { top: 0 }",
  );
  const [trailingOuter, trailingOther] = trailingSheet.cssRules;
  expect(childRules(trailingOuter)).toHaveLength(2);
  styleOf(trailingOther).setProperty("top", "1px");
  const trailingText = styleText();
  const blueAt = trailingText.indexOf("color: blue;");
  const startingAt = trailingText.indexOf("@starting-style { color: green; }");
  expect(blueAt).toBeGreaterThanOrEqual(0);
  expect(startingAt).toBeGreaterThan(blueAt);

  const cases: Array<[string, string[]]> = [
    [
      "color: red; @scope (.x) { top: 1px } .a { left: 1px } @starting-style { opacity: 0 } margin: 2px;",
      [
        "color: red;",
        "@scope (.x) { top: 1px }",
        "& .a { left: 1px }",
        "@starting-style { opacity: 0 }",
        "margin: 2px;",
      ],
    ],
    [
      "color: blue; .a { top: 1px } margin: 1px; padding: 2px; .b { left: 2px } right: 3px;",
      [
        "color: blue;",
        "& .a { top: 1px }",
        "margin: 1px; padding: 2px;",
        "& .b { left: 2px }",
        "right: 3px;",
      ],
    ],
    [
      'content: "a;b{c}"; a[data-x="{}"] { color: red }',
      ['content: "a;b{c}";', '& a[data-x="{}"] { color: red }'],
    ],
    [
      "@media screen { @scope (.x) { top: 1px } color: blue; }",
      ["@media screen {", "@scope (.x) { top: 1px }", "color: blue;"],
    ],
  ];
  for (const [body, expected] of cases) {
    const loopSheet = openSheet(`div { ${body} } .other { top: 0 }`);
    const [loopOuter, loopOther] = loopSheet.cssRules;
    void childRules(loopOuter);
    void read(loopOuter, "cssText");
    styleOf(loopOther).setProperty("color", "lime");
    const mirrored = styleText();
    let at = -1;
    for (const token of expected) {
      const next = mirrored.indexOf(token, at + 1);
      expect(next).toBeGreaterThan(at);
      at = next;
    }
  }
});

it("reading nested rules causes no core writes or restyles", () => {
  const css = "div { color: red; .a { top: 1px } } @media screen { .b { left: 1px } }";
  const styleSheet = openSheet(css);
  const styleTexts = page.texts.length;
  const styleEpoch = page.epoch;
  const [styleOuter, styleMedia] = styleSheet.cssRules;
  void childRules(styleOuter);
  void read(styleOuter, "cssText");
  void read(styleOuter, "selectorText");
  expect(styleOf(styleOuter).cssText).toBe("color: red;");
  void read(styleOuter, "parentRule");
  void childRules(styleMedia);
  expect(page.texts.length).toBe(styleTexts);
  expect(page.epoch).toBe(styleEpoch);

  const { sheet: linkSheet, link } = openLink(css);
  const handovers = link.handovers;
  const linkTexts = page.texts.length;
  const linkEpoch = page.epoch;
  const [linkOuter, linkMedia] = linkSheet.cssRules;
  void childRules(linkOuter);
  void read(linkOuter, "cssText");
  void read(linkOuter, "selectorText");
  expect(styleOf(linkOuter).cssText).toBe("color: red;");
  void read(linkOuter, "parentRule");
  void childRules(linkMedia);
  expect(link.handovers).toBe(handovers);
  expect(page.texts.length).toBe(linkTexts);
  expect(page.epoch).toBe(linkEpoch);
});

it("nested style and selectorText edits reach the core", () => {
  const css = "div { .a { color: blue } margin: 1px; } .other { top: 0 }";
  const sheet = openSheet(css);
  const [outer] = sheet.cssRules;
  const [nested, nd] = childRules(outer);
  Reflect.set(styleOf(nested), "color", "red");
  expect(styleText()).toContain("& .a { color: red; }");
  styleOf(nd).setProperty("margin", "5px");
  expect(styleText()).toContain("margin: 5px;");
  Reflect.set(nested, "selectorText", ".b");
  expect(read(nested, "selectorText")).toBe("& .b");
  expect(styleText()).toContain("& .b { color: red; }");
  Reflect.set(nested, "selectorText", "> .c");
  expect(read(nested, "selectorText")).toBe("& > .c");
  expect(styleText()).toContain("& > .c { color: red; }");
  page.rejectSelector = (s) => /:\s*$/.test(s);
  const before = styleText();
  Reflect.set(nested, "selectorText", "width:");
  expect(read(nested, "selectorText")).toBe("& > .c");
  expect(styleText()).toBe(before);

  const { sheet: linkSheet, link } = openLink(css);
  const [linkOuter] = linkSheet.cssRules;
  const [linkNested, linkNd] = childRules(linkOuter);
  Reflect.set(styleOf(linkNested), "color", "red");
  expect(link.held?.[0]).toContain("& .a { color: red; }");
  styleOf(linkNd).setProperty("margin", "5px");
  expect(link.held?.[0]).toContain("margin: 5px;");
  Reflect.set(linkNested, "selectorText", ".b");
  expect(read(linkNested, "selectorText")).toBe("& .b");
  expect(link.held?.[0]).toContain("& .b { color: red; }");
  Reflect.set(linkNested, "selectorText", "> .c");
  expect(read(linkNested, "selectorText")).toBe("& > .c");
  expect(link.held?.[0]).toContain("& > .c { color: red; }");
  page.rejectSelector = (s) => /:\s*$/.test(s);
  const heldBefore = link.held?.[0];
  Reflect.set(linkNested, "selectorText", "width:");
  expect(read(linkNested, "selectorText")).toBe("& > .c");
  expect(link.held?.[0]).toBe(heldBefore);
});

it("nested bodies stay lazy until cssRules is read", () => {
  const sheet = openSheet("div { .a { color: red } }");
  expect(sheet.cssRules.length).toBe(1);
  expect(page.built).toEqual([]);
  expect(stores.made).toBe(0);

  const deepSheet = openSheet("div { .a { .b { color: red } } }");
  const [outer] = deepSheet.cssRules;
  const outerRules = childRules(outer);
  expect(outerRules).toHaveLength(1);
  expect(page.built).not.toContain("& .b");
  expect(stores.made).toBe(0);
  const nestedRules = childRules(outerRules[0]);
  expect(nestedRules).toHaveLength(1);
  expect(page.built).toContain("& .b");

  const singleSheet = openSheet("div { .a { color: red } }");
  const [singleOuter] = singleSheet.cssRules;
  const singleRules = childRules(singleOuter);
  const builtCount = page.built.length;
  expect(read(singleRules[0], "selectorText")).toBe("& .a");
  expect(read(singleRules[0], "cssText")).toBe("& .a { color: red; }");
  expect(page.built.length).toBe(builtCount);
});
