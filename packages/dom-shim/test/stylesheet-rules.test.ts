// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import { adoptedStyleSheets, CSSStyleSheetCtor } from "../src/collections.js";
import { Element } from "../src/element/index.js";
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
  epoch = 0;
  styleTextEpoch(): number {
    return this.epoch;
  }
  canonicalizeSelector(selector: string): string {
    this.built.push(selector);
    return selector.replace(/\s+/g, " ");
  }
  setNodeText(id: number, text: string): void {
    this.nodes[id].nodeValue = text;
    this.epoch++;
  }
  appendNodeText(id: number, text: string): boolean {
    this.setNodeText(id, this.nodes[id].nodeValue + text);
    return true;
  }
  dropNode(id: number): boolean {
    return this.removeNode(id);
  }
  // The shim binds these two once, to the first document of the process. Later documents would
  // write to that one, so both go to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    return page.nodes[id].attributes.push(name, value) > 0;
  }
  removeAttribute(): boolean {
    return false;
  }
}

let page: SheetDom;
let stores = { made: 0, open: 0, bases: [] as string[] };

// A parsed declaration block. Its canonical text has ": " and a final semicolon, which the author
// texts below lack, so a test can tell the two apart. A value with a "[" counts as invalid.
function openStore(_context: string, cssText: string, baseUrl: string): RuleStyleDeclarationStore {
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
  stores = { made: 0, open: 0, bases: [] };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
    createRuleStyleDeclaration: openStore,
    canonicalizePageSelectors: (prelude) => prelude,
  });
  const style = nodeFor(STYLE_ID);
  const sheet = style instanceof Element ? style.sheet : null;
  if (!(sheet instanceof CSSStyleSheetCtor)) throw new Error("the style element has no sheet");
  return sheet;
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
  expect(childRules(nesting)).toEqual([]);
  expect(childRules(nesting)).toBe(childRules(nesting));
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
