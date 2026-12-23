// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The sanitizer runs on a parsed tree, so these tests build one with the shared in-memory fixture
// parser in sanitizer-fixture.ts instead of the wasm DOM.
import { describe, expect, it } from "vitest";
import { ALL_EVENT_HANDLERS } from "../src/event-handler-names.js";
import { WEBIDL_RUNTIME } from "../src/idl/runtime.generated.js";
import {
  installSanitizerApi,
  MAX_STREAM_HTML_BYTES,
  Sanitizer,
  sanitizeTree,
} from "../src/sanitizer.js";
import {
  attributeOf,
  contentOf,
  existingGetHTML,
  existingSetHTMLUnsafe,
  FixtureCharacterData,
  FixtureElement,
  FixtureFragment,
  FixtureText,
  findElements,
  hostWith,
  HTML_NS,
  installed,
  MATHML_NS,
  parseFragmentNodes,
  serialize,
  SVG_NS,
  TEXT_NODE,
} from "./sanitizer-fixture.js";

// `get()` is typed with the IDL unions; the shim always emits the objects these assertions inspect.
function objects<T>(entries: readonly (T | string)[] | undefined, kind: string): T[] {
  return (entries ?? []).map((entry) => {
    if (typeof entry === "string") throw new Error(`expected an ${kind} object, got ${entry}`);
    return entry;
  });
}
/** Constructs a `Sanitizer` from a dictionary the IDL types do not admit, for negative controls. */
function constructSanitizer(configuration: unknown): Sanitizer {
  const value: unknown = Reflect.construct(Sanitizer, [configuration]);
  if (!(value instanceof Sanitizer)) throw new TypeError("Sanitizer construction failed");
  return value;
}
function expectOwnOperation(proto: object, name: string, length: number): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  expect(descriptor?.enumerable, `${name} is an own enumerable property`).toBe(true);
  const value: unknown = descriptor?.value;
  expect(typeof value, `${name} is a function`).toBe("function");
  if (typeof value === "function") expect(value.length, `${name} length`).toBe(length);
}
/** The sync and streaming insertion names for one mode list, safe and unsafe. */
function insertionNames(bases: readonly string[]): string[] {
  return bases.flatMap((base) => {
    const sync = `${base}HTML`;
    const capital = base.charAt(0).toUpperCase() + base.slice(1);
    const stream = base === "set" ? "streamHTML" : `stream${capital}HTML`;
    return [sync, `${sync}Unsafe`, stream, `${stream}Unsafe`];
  });
}
/** The sanitized children of a fresh element after one safe insertion. */
function sanitized(html: string, options?: unknown): string {
  return contentOf(hostWith(html, options));
}
/** The sanitized children of a fresh element after one unsafe insertion. */
function unsafeContent(html: string, options?: unknown): string {
  const host = new FixtureElement("div");
  host.appendHTMLUnsafe(html, options);
  return contentOf(host);
}
/** The sanitized children of a fresh element after one safe insertion of `names` in `namespace`. */
function keptIn(namespace: string, names: readonly string[], html: string): string {
  const elements = names.map((name) => ({ name, namespace }));
  return sanitized(html, { sanitizer: { elements } });
}

describe("Sanitizer WebIDL surface", () => {
  it("exposes the interface object and installs the operations without replacing members", () => {
    expect([installed.Sanitizer, Sanitizer.name, Sanitizer.length]).toEqual([
      Sanitizer,
      "Sanitizer",
      0,
    ]);
    const instance = new Sanitizer();
    expect([Object.prototype.toString.call(instance), instance instanceof Sanitizer]).toEqual([
      "[object Sanitizer]",
      true,
    ]);
    const lengths = WEBIDL_RUNTIME.Sanitizer.methodLengths ?? {};
    expect(Object.keys(lengths)).toHaveLength(12);
    for (const [name, length] of Object.entries(lengths)) {
      expectOwnOperation(Sanitizer.prototype, name, length);
    }
    const table: readonly (readonly [object, readonly string[]])[] = [
      [
        FixtureElement.prototype,
        insertionNames(["set", "append", "prepend", "before", "after", "replaceWith"]),
      ],
      [FixtureFragment.prototype, insertionNames(["set", "append", "prepend"])],
      [FixtureCharacterData.prototype, insertionNames(["before", "after", "replaceWith"])],
    ];
    expect(table.map(([, names]) => names.length)).toEqual([24, 12, 12]);
    for (const [proto, names] of table) {
      for (const name of names) {
        // The element prototype already owns `setHTMLUnsafe`, so the installer leaves it alone.
        if (proto === FixtureElement.prototype && name === "setHTMLUnsafe") continue;
        expectOwnOperation(proto, name, name.startsWith("stream") ? 0 : 1);
      }
    }
    for (const name of ["parseHTML", "parseHTMLUnsafe"]) {
      expectOwnOperation(FixtureFragment, name, 1);
    }
    const targets = [
      FixtureElement.prototype,
      FixtureFragment.prototype,
      FixtureCharacterData.prototype,
      FixtureFragment,
    ];
    for (const name of ["moveBefore", "slot", "getBoxQuads", "ariaNotify", "requestFullscreen"]) {
      for (const target of targets) {
        expect(Object.prototype.hasOwnProperty.call(target, name), name).toBe(false);
      }
    }
    expect(Reflect.get(FixtureElement.prototype, "setHTMLUnsafe")).toBe(existingSetHTMLUnsafe);
    expect(Reflect.get(FixtureElement.prototype, "getHTML")).toBe(existingGetHTML);
  });
});

describe("safe sanitization", () => {
  it("removes unsafe markup in the safe operations and keeps it on the unsafe ones", () => {
    for (const name of ["script", "iframe", "object", "embed", "base", "frame", "style"]) {
      const host = hostWith(`<${name}>payload</${name}><p>ok</p>`);
      expect(findElements(host, name), name).toHaveLength(0);
      expect(serialize(host), name).toContain("<p>ok</p>");
    }
    for (const html of ["<img src='x'>", "<button>go</button>", "<form></form>"]) {
      expect(sanitized(html), html).toBe("");
    }
    const markup = "<p>hi</p><script>alert(1)</script><iframe src='x'></iframe>";
    expect(serialize(FixtureFragment.parseHTML(markup))).toBe("<p>hi</p>");
    expect(findElements(FixtureFragment.parseHTMLUnsafe(markup), "script")).toHaveLength(1);
    const filtered = FixtureFragment.parseHTMLUnsafe(markup, {
      sanitizer: new Sanitizer({ elements: ["div"] }),
    });
    expect(serialize(filtered)).toBe("");
    expect(unsafeContent("<script>alert(1)</script>")).toBe("<script>alert(1)</script>");
  });

  it("strips event handler attributes and srcdoc in safe mode even when configured", () => {
    const host = hostWith(`<a href="x" onerror="1" ONLOAD="2" onmouseover="3">x</a>`);
    const link = findElements(host, "a")[0];
    expect(attributeOf(link, "href")).toBe("x");
    expect(link.attributes.filter((attribute) => attribute.name.startsWith("on"))).toEqual([]);
    const permissive = new Sanitizer({
      elements: ["div", "script"],
      attributes: ["onclick", "id"],
    });
    const custom = hostWith(`<div id="x" onclick="alert(1)">ok</div><script>alert(2)</script>`, {
      sanitizer: permissive,
    });
    expect(findElements(custom, "script")).toHaveLength(0);
    const div = findElements(custom, "div")[0];
    expect([attributeOf(div, "onclick"), attributeOf(div, "id")]).toEqual([null, "x"]);
    const srcdoc = hostWith("<div srcdoc='markup'>ok</div>", {
      sanitizer: new Sanitizer({ elements: [{ name: "div", attributes: ["srcdoc"] }] }),
    });
    expect(attributeOf(findElements(srcdoc, "div")[0], "srcdoc")).toBeNull();
    // `onfoo` is not an event handler content attribute, so a custom configuration keeps it.
    const unknown = new Sanitizer({ elements: [{ name: "div", attributes: ["onfoo"] }] });
    expect(sanitized("<div onfoo='1'>x</div>", { sanitizer: unknown })).toBe(
      '<div onfoo="1">x</div>',
    );
    // A blocklist configuration gets every known handler name added by `removeUnsafe()`.
    const blocklist = new Sanitizer({});
    expect(objects(blocklist.get().removeAttributes, "attribute")).toEqual([]);
    blocklist.removeUnsafe();
    const removed = objects(blocklist.get().removeAttributes, "attribute");
    expect(new Set(removed.map((entry) => entry.name))).toEqual(new Set(ALL_EVENT_HANDLERS));
  });

  it("strips javascript: URLs from navigating attributes, obfuscations, and SVG animations", () => {
    const probes: readonly (readonly [string, string])[] = [
      ["<a href='javascript:alert(1)'></a>", "<a></a>"],
      ["<a href='  JaVaScRiPt:alert(1)'>x</a>", "<a>x</a>"],
      ["<a href='java\tscript:alert(1)'>x</a>", "<a>x</a>"],
      ["<a href='\u0001javascript:alert(1)'>x</a>", "<a>x</a>"],
      ["<area href='javascript:alert(1)'>", "<area>"],
      ["<button formaction='javascript:alert(1)'></button>", "<button></button>"],
      ["<form action='javascript:alert(1)'></form>", "<form></form>"],
      ["<input formaction='javascript:alert(1)'>", "<input>"],
      ["<svg><a href='javascript:alert(1)'></a></svg>", "<svg><a></a></svg>"],
      ["<svg><a xlink:href='javascript:alert(1)'></a></svg>", "<svg><a></a></svg>"],
      ["<math><a href='javascript:alert(1)'></a></math>", "<math><a></a></math>"],
      ["<math><mrow href='javascript:alert(1)'></mrow></math>", "<math><mrow></mrow></math>"],
      ["<svg><animate attributeName='href'></animate></svg>", "<svg><animate></animate></svg>"],
      [
        "<svg><animateTransform attributeName='href'></animateTransform></svg>",
        "<svg><animateTransform></animateTransform></svg>",
      ],
      ["<svg><set attributeName='href'></set></svg>", "<svg><set></set></svg>"],
    ];
    for (const [html, expected] of probes) {
      expect(sanitized(html, { sanitizer: {} }), html).toBe(expected);
    }
    // `animateMotion` cannot retarget an href, and a configured attribute keeps its URL.
    expect(
      sanitized('<svg><animateMotion attributeName="href"></animateMotion></svg>', {
        sanitizer: {},
      }),
    ).toBe('<svg><animateMotion attributeName="href"></animateMotion></svg>');
    expect(
      sanitized("<div href='javascript:alert(1)'></div>", {
        sanitizer: { elements: [{ name: "div", attributes: ["href"] }] },
      }),
    ).toBe('<div href="javascript:alert(1)"></div>');
    expect(unsafeContent("<img src='javascript:alert(1)'>", { sanitizer: {} })).toBe(
      '<img src="javascript:alert(1)">',
    );
    expect(
      sanitized(
        "<a href='https://example.com'>a</a><a href='/relative'>b</a><a href='#anchor'>c</a>",
      ),
    ).toBe('<a href="https://example.com">a</a><a href="/relative">b</a><a href="#anchor">c</a>');
    const javascript = new Sanitizer({ javascriptURLs: true });
    expect(sanitized("<a href='javascript:1'></a>", { sanitizer: javascript })).toBe("<a></a>");
    expect(javascript.get().javascriptURLs).toBe(true);
    const comments = new Sanitizer({ comments: true });
    expect(sanitized("<!--c-->", { sanitizer: comments })).toBe("<!--c-->");
    expect(comments.get().comments).toBe(true);
  });

  it("sanitizes template content, unwraps replaced elements, and keeps namespaces apart", () => {
    const sanitizer = new Sanitizer({ elements: ["template", "b", "script"] });
    const html =
      "<template><script>alert(1)</script><template><script>alert(2)</script><b>x</b>" +
      "</template></template>";
    const host = hostWith(html, { sanitizer });
    expect(findElements(host, "script")).toHaveLength(0);
    expect([findElements(host, "template").length, findElements(host, "b").length]).toEqual([2, 1]);
    const unwrapped = hostWith("<b>hello</b>", {
      sanitizer: new Sanitizer({ replaceWithChildrenElements: ["b"] }),
    });
    expect(findElements(unwrapped, "b")).toHaveLength(0);
    expect(unwrapped.childNodes[0].nodeType).toBe(TEXT_NODE);
    expect(contentOf(unwrapped)).toBe("hello");
    const dlCases: readonly (readonly [readonly string[], string])[] = [
      [["I", "DL"], "<div><dl>test</dl></div>"],
      [["i", "dl"], "<div></div>"],
    ];
    for (const [removeElements, expected] of dlCases) {
      expect(sanitized("<div><dl>test</dl></div>", { sanitizer: { removeElements } })).toBe(
        expected,
      );
    }
    expect(keptIn(MATHML_NS, ["math", "script"], "<math><script></script></math>")).toBe(
      "<math><script></script></math>",
    );
    for (const tag of ["script", "use"]) {
      expect(keptIn(SVG_NS, ["svg", tag], `<svg><${tag}></${tag}></svg>`), tag).toBe("<svg></svg>");
    }
    expect([
      sanitized("<use>text</use>", { sanitizer: { elements: ["use"] } }),
      sanitized("<math><mo fence='true'>+</mo></math>"),
    ]).toEqual(["<use>text</use>", '<math><mo fence="true">+</mo></math>']);
  });

  it("strips data-* attributes and comments by default, and keeps them on unsafe insertion", () => {
    const enabled = new Sanitizer({ elements: ["div"], attributes: [], dataAttributes: true });
    const cases: readonly (readonly [string, unknown, string])[] = [
      ["<div data-token='x' title='y'>ok</div>", undefined, '<div title="y">ok</div>'],
      ["<div data-x='1'></div>", { sanitizer: {} }, '<div data-x="1"></div>'],
      ["<div data-x='1'></div>", { sanitizer: { attributes: [] } }, "<div></div>"],
      ["<div data-token='x'>ok</div>", { sanitizer: enabled }, '<div data-token="x">ok</div>'],
      ["<!--c-->", undefined, ""],
      ["<!--c-->", { sanitizer: { comments: true } }, "<!--c-->"],
    ];
    for (const [html, options, expected] of cases) {
      expect(sanitized(html, options), html).toBe(expected);
    }
    expect(unsafeContent("<!--c--><div data-x='1'></div>", { sanitizer: {} })).toBe(
      '<!--c--><div data-x="1"></div>',
    );
  });

  it("keeps processing instructions by allowlist or blocklist through setHTMLUnsafe", () => {
    const markup = "<?listed a?><?other b?><b>x</b>";
    const allowlist = new Sanitizer({ processingInstructions: ["listed"] });
    expect(unsafeContent(markup, { sanitizer: allowlist })).toBe("<?listed a?><b>x</b>");
    const blocklist = new Sanitizer({ removeProcessingInstructions: ["blocked"] });
    expect(unsafeContent("<?blocked a?><?kept b?><b>x</b>", { sanitizer: blocklist })).toBe(
      "<?kept b?><b>x</b>",
    );
    // `sanitizeTree` keeps instructions when only an empty blocklist is configured.
    const allowed = parseFragmentNodes("<?foo data?><span>x</span>");
    sanitizeTree(allowed, { sanitizer: new Sanitizer({ elements: ["span"] }) }, false);
    expect(serialize(allowed)).toBe("<?foo data?><span>x</span>");
  });
});

describe("Sanitizer configuration", () => {
  it("rejects invalid configurations with a TypeError", () => {
    const invalid: readonly unknown[] = [
      { elements: ["div"], removeElements: ["b"] },
      { attributes: ["id"], removeAttributes: ["class"] },
      { processingInstructions: ["a"], removeProcessingInstructions: ["b"] },
      { elements: [{ name: "div", attributes: ["id"], removeAttributes: ["class"] }] },
      { elements: ["div", "div"] },
      { attributes: ["id", { name: "id" }] },
      { processingInstructions: ["t", "t"] },
      { elements: [{ name: "" }] },
      { attributes: [""] },
      { elements: "div" },
      { elements: ["b"], replaceWithChildrenElements: ["b"] },
      { removeElements: ["b"], replaceWithChildrenElements: ["b"] },
      { dataAttributes: true },
      { removeAttributes: [], dataAttributes: true },
      { replaceWithChildrenElements: ["html"] },
      { replaceWithChildrenElements: [{ name: "svg", namespace: SVG_NS }] },
    ];
    for (const configuration of invalid) {
      expect(() => constructSanitizer(configuration), JSON.stringify(configuration)).toThrow(
        TypeError,
      );
    }
    expect(() => Reflect.construct(Sanitizer, ["bogus"])).toThrow("invalid preset");
  });

  it("defaults the constructor, the empty dictionary, and the flags", () => {
    for (const sanitizer of [new Sanitizer(), new Sanitizer(null), new Sanitizer("default")]) {
      const config = sanitizer.get();
      expect(
        config.comments || config.dataAttributes || config.javascriptURLs,
        "parameter-less defaults are false",
      ).toBe(false);
    }
    const empty = new Sanitizer({}).get();
    expect([empty.comments, empty.javascriptURLs]).toEqual([true, true]);
    expect("dataAttributes" in empty).toBe(false);
    expect([empty.elements, empty.attributes]).toEqual([undefined, undefined]);
    expect([empty.removeElements, empty.removeAttributes]).toEqual([[], []]);
    expect(empty.removeProcessingInstructions).toEqual([]);
    expect(new Sanitizer({ attributes: [] }).get().dataAttributes).toBe(true);
    expect(new Sanitizer({ attributes: [], dataAttributes: false }).get().dataAttributes).toBe(
      false,
    );
    expect("dataAttributes" in new Sanitizer({ removeAttributes: [] }).get()).toBe(false);
    expect(new Sanitizer({ javascriptURLs: undefined }).get().javascriptURLs).toBe(true);
    expect(constructSanitizer({ javascriptURLs: null }).get().javascriptURLs).toBe(false);
  });

  it("returns a fresh, canonical, sorted copy from get()", () => {
    const sanitizer = new Sanitizer({ elements: ["div"], attributes: ["id"] });
    const first = sanitizer.get();
    first.elements?.push("script");
    first.attributes?.push({ name: "onclick", namespace: null });
    const second = sanitizer.get();
    expect(second.elements).toEqual([{ name: "div", namespace: HTML_NS, removeAttributes: [] }]);
    expect(second.attributes).toEqual([{ name: "id", namespace: null }]);
    expect(second.comments && second.dataAttributes && second.javascriptURLs).toBe(true);
    const config = new Sanitizer({
      elements: ["div", "a"],
      attributes: [
        { name: "_", namespace: "b" },
        { name: "_", namespace: null },
        { name: "_", namespace: "a" },
      ],
      processingInstructions: ["t2", "t1"],
    }).get();
    expect(
      [
        objects(config.elements, "element").map((entry) => entry.name),
        objects(config.attributes, "attribute").map((entry) => entry.namespace),
        config.processingInstructions,
      ],
      "sorted names, namespaces, and targets",
    ).toEqual([
      ["a", "div"],
      [null, "a", "b"],
      [{ target: "t1" }, { target: "t2" }],
    ]);
    const perElement = new Sanitizer({
      elements: [{ name: "div", attributes: ["title", "abbr", "dir"] }],
    }).get();
    expect(objects(perElement.elements, "element")[0].attributes).toEqual([
      { name: "abbr", namespace: null },
      { name: "dir", namespace: null },
      { name: "title", namespace: null },
    ]);
    const removed = new Sanitizer({
      removeElements: ["script", { name: "use", namespace: SVG_NS }, "base"],
    }).get();
    expect(removed.removeElements).toEqual([
      { name: "base", namespace: HTML_NS },
      { name: "script", namespace: HTML_NS },
      { name: "use", namespace: SVG_NS },
    ]);
    expect(new Sanitizer({ removeElements: ["DL"] }).get().removeElements).toEqual([
      { name: "DL", namespace: HTML_NS },
    ]);
  });

  it("matches the spec's default configuration shape", () => {
    const config = new Sanitizer().get();
    const elements = objects(config.elements, "element");
    expect(elements).toHaveLength(122);
    expect(
      [HTML_NS, MATHML_NS, SVG_NS].map(
        (ns) => elements.filter((entry) => entry.namespace === ns).length,
      ),
    ).toEqual([75, 28, 19]);
    for (const entry of elements) {
      expect(entry.attributes, entry.name).toBeDefined();
      expect(entry.removeAttributes, entry.name).toBeUndefined();
    }
    expect(config.processingInstructions).toEqual([]);
    expect(config.comments || config.dataAttributes || config.javascriptURLs).toBe(false);
    const names = objects(config.attributes, "attribute").map((entry) => entry.name);
    expect([names.length, names.join() === names.slice().sort().join()]).toEqual([58, true]);
    for (const present of ["dir", "lang", "title"]) expect(names).toContain(present);
    for (const absent of ["id", "class", "style"]) expect(names).not.toContain(absent);
  });

  it("yields exactly the eight baseline elements and the event handler attributes", () => {
    const sanitizer = new Sanitizer({});
    expect(sanitizer.removeUnsafe()).toBe(true);
    const config = sanitizer.get();
    expect(config.elements ?? config.attributes ?? config.replaceWithChildrenElements).toBe(
      undefined,
    );
    expect(config.javascriptURLs).toBe(false);
    expect(config.removeElements).toEqual([
      { name: "base", namespace: HTML_NS },
      { name: "embed", namespace: HTML_NS },
      { name: "frame", namespace: HTML_NS },
      { name: "iframe", namespace: HTML_NS },
      { name: "object", namespace: HTML_NS },
      { name: "script", namespace: HTML_NS },
      { name: "script", namespace: SVG_NS },
      { name: "use", namespace: SVG_NS },
    ]);
    expect(objects(config.removeAttributes, "attribute").length).toBeGreaterThan(0);
    const allowlist = new Sanitizer({ elements: ["div", "script"], attributes: ["id", "onclick"] });
    expect([allowlist.removeUnsafe(), allowlist.removeUnsafe()]).toEqual([true, false]);
    expect(allowlist.get().elements).toEqual([
      { name: "div", namespace: HTML_NS, removeAttributes: [] },
    ]);
    expect(allowlist.get().attributes).toEqual([{ name: "id", namespace: null }]);
    const before = new Sanitizer("default").get();
    const after = new Sanitizer("default");
    expect(after.removeUnsafe()).toBe(false);
    const untouched = after.get();
    expect([untouched.elements?.length, untouched.attributes?.length]).toEqual([
      before.elements?.length,
      before.attributes?.length,
    ]);
    expect(["removeElements" in untouched, "removeAttributes" in untouched]).toEqual([
      false,
      false,
    ]);
    expect(untouched.javascriptURLs).toBe(false);
  });

  it("allows and removes elements in both modes, and refuses non-replaceable ones", () => {
    const sanitizer = new Sanitizer({ elements: [], attributes: ["id"] });
    expect(
      sanitizer.allowElement({
        name: "p",
        attributes: ["id", "dir"],
        removeAttributes: ["id", "lang"],
      }),
    ).toBe(true);
    expect(sanitizer.get().elements?.[0]).toEqual({
      name: "p",
      namespace: HTML_NS,
      attributes: [{ name: "dir", namespace: null }],
      removeAttributes: [{ name: "id", namespace: null }],
    });
    const noChange = new Sanitizer({ elements: ["p"] });
    expect([noChange.allowElement("p"), noChange.allowElement("p")]).toEqual([false, false]);
    expect(noChange.allowElement({ name: "p", attributes: ["dir", "dir"] })).toBe(true);
    expect(noChange.get().elements?.[0]).toEqual({
      name: "p",
      namespace: HTML_NS,
      attributes: [{ name: "dir", namespace: null }],
    });
    // The entry replaces whatever per-element lists it had before; nothing is merged.
    const replaced = new Sanitizer({ elements: [{ name: "div", attributes: ["href", "src"] }] });
    expect(replaced.allowElement({ name: "div", namespace: HTML_NS, attributes: ["class"] })).toBe(
      true,
    );
    expect(objects(replaced.get().elements, "element")[0].attributes).toEqual([
      { name: "class", namespace: null },
    ]);
    const blocklist = new Sanitizer({
      removeElements: ["a"],
      replaceWithChildrenElements: ["b"],
    });
    expect(blocklist.allowElement("span")).toBe(false);
    expect(blocklist.allowElement({ name: "a", attributes: ["dir"] })).toBe(false);
    expect(blocklist.allowElement({ name: "a", removeAttributes: [] })).toBe(true);
    expect(blocklist.get().removeElements).toEqual([]);
    expect(blocklist.get().replaceWithChildrenElements).toEqual([
      { name: "b", namespace: HTML_NS },
    ]);
    const lists = new Sanitizer({ elements: ["p"], replaceWithChildrenElements: ["b"] });
    expect([lists.removeElement("span"), lists.removeElement("b")]).toEqual([false, true]);
    expect(lists.removeElement("p")).toBe(true);
    expect([lists.get().elements, lists.get().replaceWithChildrenElements]).toEqual([[], []]);
    for (const [name, namespace] of [
      ["html", HTML_NS],
      ["svg", SVG_NS],
      ["math", MATHML_NS],
    ]) {
      const fresh = new Sanitizer();
      expect(fresh.replaceElementWithChildren({ name, namespace }), name).toBe(false);
      expect(fresh.get().replaceWithChildrenElements).toBeUndefined();
    }
  });

  it("allows and removes global attributes in both modes", () => {
    const allowlist = new Sanitizer({ attributes: ["id"] });
    expect(allowlist.allowAttribute("id")).toBe(false);
    expect(allowlist.allowAttribute({ name: "id", namespace: "http://example.org/" })).toBe(true);
    expect(allowlist.removeAttribute("id")).toBe(true);
    expect(allowlist.get().attributes).toEqual([{ name: "id", namespace: "http://example.org/" }]);
    const blocklist = new Sanitizer({ removeAttributes: ["title"] });
    expect(blocklist.allowAttribute("id")).toBe(false);
    expect([blocklist.removeAttribute("title"), blocklist.removeAttribute("id")]).toEqual([
      false,
      true,
    ]);
    expect(blocklist.get().removeAttributes).toEqual([
      { name: "id", namespace: null },
      { name: "title", namespace: null },
    ]);
    const guarded = new Sanitizer({ attributes: [] });
    expect(guarded.setDataAttributes(true)).toBe(false);
    expect(guarded.allowAttribute("data-x")).toBe(false);
    expect(guarded.get().attributes).toEqual([]);
    const perElement = new Sanitizer({
      attributes: ["id", "title"],
      elements: [{ name: "div", attributes: ["class", "dir"], removeAttributes: ["title"] }],
    });
    expect(perElement.removeAttribute("dir")).toBe(true);
    expect(objects(perElement.get().elements, "element")[0].attributes).toEqual([
      { name: "class", namespace: null },
    ]);
    expect(perElement.removeAttribute("title")).toBe(true);
    expect(perElement.get().attributes).toEqual([{ name: "id", namespace: null }]);
    expect(objects(perElement.get().elements, "element")[0].removeAttributes).toEqual([]);
  });

  it("reports boolean changes and toggles processing instruction targets", () => {
    const sanitizer = new Sanitizer();
    expect(sanitizer.setComments(false)).toBe(false);
    expect(sanitizer.setComments(true)).toBe(true);
    expect(sanitizer.setDataAttributes(true)).toBe(true);
    expect([sanitizer.setJavascriptURLs(true), sanitizer.setJavascriptURLs(true)]).toEqual([
      true,
      false,
    ]);
    const allowlist = new Sanitizer({ processingInstructions: ["a"] });
    expect(allowlist.allowProcessingInstruction("b")).toBe(true);
    expect(allowlist.allowProcessingInstruction("b")).toBe(false);
    expect([
      allowlist.removeProcessingInstruction("a"),
      allowlist.removeProcessingInstruction("a"),
    ]).toEqual([true, false]);
    expect(allowlist.get().processingInstructions).toEqual([{ target: "b" }]);
    const blocklist = new Sanitizer({});
    expect(blocklist.removeProcessingInstruction("t")).toBe(true);
    expect(blocklist.get().removeProcessingInstructions).toEqual([{ target: "t" }]);
    expect(blocklist.allowProcessingInstruction("t")).toBe(true);
    expect(blocklist.get().removeProcessingInstructions).toEqual([]);
    expect(blocklist.get().processingInstructions).toEqual([{ target: "t" }]);
  });
});

describe("insertion operations", () => {
  it("appends, prepends, replaces, inserts siblings, and writes into shadow roots", () => {
    const host = new FixtureElement("div");
    host.appendHTML("<span>one</span><script>alert(1)</script>");
    host.prependHTML("<em>zero</em>");
    expect(serialize(host)).toBe("<div><em>zero</em><span>one</span></div>");
    const parent = new FixtureElement("div");
    const child = new FixtureElement("span");
    parent.appendChild(child);
    child.replaceWithHTML("<b>bold</b><script>alert(1)</script>");
    expect(serialize(parent)).toBe("<div><b>bold</b></div>");
    const siblings = new FixtureElement("div");
    const text = new FixtureText("x");
    siblings.appendChild(text);
    text.beforeHTML("<span>before</span><script>alert(1)</script>");
    text.afterHTML("<em>after</em>");
    expect(serialize(siblings)).toBe("<div><span>before</span>x<em>after</em></div>");
    const root = new FixtureFragment();
    root.setHTML("<b>hi</b><script>alert(1)</script>");
    expect(serialize(root)).toBe("<b>hi</b>");
  });

  it("buffers streams, inserts once on close, drops on abort, and bounds the markup", async () => {
    const host = new FixtureElement("div");
    const appendWriter = host.streamAppendHTML().getWriter();
    await appendWriter.write("<span>tail</span>");
    expect(contentOf(host)).toBe("");
    await appendWriter.close();
    const text = new FixtureText("mid");
    host.prepend(text);
    const beforeWriter = text.streamBeforeHTML().getWriter();
    await beforeWriter.write("<em>head</em><script>x</script>");
    await beforeWriter.close();
    expect(serialize(host)).toBe("<div><em>head</em>mid<span>tail</span></div>");
    const aborted = new FixtureElement("div");
    const abortedWriter = aborted.streamHTML().getWriter();
    await abortedWriter.write("<b>never</b>");
    await abortedWriter.abort("stop");
    expect(contentOf(aborted)).toBe("");
    expect(() => host.streamHTML({ sanitizer: "bogus" })).toThrow(TypeError);
    const bounded = host.streamHTML().getWriter();
    await expect(bounded.write("a".repeat(MAX_STREAM_HTML_BYTES + 1))).rejects.toBeInstanceOf(
      RangeError,
    );
  });

  it("sanitizes a 2500-level tree and defaults sanitizeTree to safe mode", () => {
    const depth = 2500;
    const html = "<div>".repeat(depth) + "<script>alert(1)</script>" + "</div>".repeat(depth);
    const host = hostWith(html);
    expect(findElements(host, "script")).toHaveLength(0);
    expect(findElements(host, "div")).toHaveLength(depth);
    const fragment = parseFragmentNodes("<script>x</script><p>ok</p>");
    sanitizeTree(fragment);
    expect(serialize(fragment)).toBe("<p>ok</p>");
  });

  it("applies options.sanitizer on setHTMLUnsafe, sanitizing before shadow roots", () => {
    const order: string[] = [];
    class LocalElement extends FixtureElement {}
    installSanitizerApi({
      Element: LocalElement,
      Document: FixtureFragment,
      ShadowRoot: FixtureFragment,
      CharacterData: FixtureCharacterData,
      hooks: {
        parseFragment: (_ctx, html) => {
          order.push("parse");
          return parseFragmentNodes(html);
        },
        parseDocument: (html) => parseFragmentNodes(html),
        applyDeclarativeShadowRoots: (root) => {
          // By the time applyDeclarativeShadowRoots runs, the sanitizer must already have stripped
          // disallowed elements (like <script> / <img>) from the fragment.
          order.push(`apply:${findElements(root as FixtureElement, "img").length}`);
        },
      },
    });
    const host = new LocalElement("div");
    const setHTMLUnsafe = Reflect.get(LocalElement.prototype, "setHTMLUnsafe") as (
      html: string,
      options?: unknown,
    ) => void;
    setHTMLUnsafe.call(host, '<b>ok</b><img src="x" onerror="x=1">', {
      sanitizer: new Sanitizer({ elements: ["b"], attributes: [] }),
    });
    expect([findElements(host, "b").length, findElements(host, "img").length]).toEqual([1, 0]);
    expect(order).toEqual(["parse", "apply:0"]);
  });

  it("throws at the node limit before inserting anything, in every insertion mode", () => {
    const wide = new FixtureFragment();
    wide.childNodes = new Array(1_000_001).fill(new FixtureText("x"));
    installSanitizerApi({
      Element: FixtureElement,
      Document: FixtureFragment,
      ShadowRoot: FixtureFragment,
      CharacterData: FixtureCharacterData,
      hooks: { parseFragment: () => wide, parseDocument: () => wide },
    });
    const host = new FixtureElement("div");
    const parent = new FixtureElement("div");
    const child = new FixtureElement("span");
    parent.appendChild(child);
    const modes: readonly (() => void)[] = [
      () => host.setHTML("<b>x</b>"),
      () => host.appendHTML("<b>x</b>"),
      () => host.prependHTML("<b>x</b>"),
      () => child.beforeHTML("<b>x</b>"),
      () => child.afterHTML("<b>x</b>"),
      () => child.replaceWithHTML("<b>x</b>"),
    ];
    for (const run of modes) expect(run).toThrow(RangeError);
    expect(serialize(host)).toBe("<div></div>");
    expect(serialize(parent)).toBe("<div><span></span></div>");
  });
});
