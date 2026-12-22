// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, expect, it } from "vitest";
import { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import { hasParsedHandle } from "../src/registries.js";
import { nodeFor } from "../src/state.js";
import { FakeDom, FIRST_ID } from "./fake-dom.js";

let parsed: ParsedDocument;
let root: ParsedElement;

function parsedNode(name: string): ParsedElement {
  const found = parsed.querySelector(name);
  if (!found) throw new Error(`no parsed ${name}`);
  return found;
}

function outline(node: ParsedElement): string {
  const children = Array.from(node.childNodes, outline).join(" ");
  const name = node.nodeValue ?? node.localName;
  return children === "" ? name : `${name}(${children})`;
}

// The page has a node for each id of the parsed document. A member that looks a parsed node up
// there finds one of these.
beforeAll(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom("<p><q></q><q></q><q></q></p>") as unknown as Parameters<
    typeof buildDocument
  >[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
});

beforeEach(() => {
  parsed = new DOMParser().parseFromString("<main><a></a><b>x</b><i></i></main>", "text/html");
  root = parsedNode("main");
});

type Change = (nodes: Record<"a" | "b" | "i", ParsedElement>) => void;
const changes: Array<[string, Change, string]> = [
  ["remove", ({ b }) => b.remove(), "main(a i)"],
  ["append", ({ a }) => root.append(a, "t"), "main(b(x) i a t)"],
  ["prepend", ({ i }) => root.prepend("t", i), "main(t i a b(x))"],
  ["prepend of the first child", ({ a }) => root.prepend(a), "main(a b(x) i)"],
  ["replaceChildren", ({ i, a }) => root.replaceChildren(i, a), "main(i a)"],
  ["before", ({ b, i }) => b.before(i, "t"), "main(a i t b(x))"],
  ["before, with the node itself", ({ b, i }) => b.before(i, b), "main(a i b(x))"],
  ["after", ({ a, i }) => a.after("t", i), "main(a t i b(x))"],
  ["after the last", ({ a, i }) => i.after(a), "main(b(x) i a)"],
  ["replaceWith", ({ b, i }) => b.replaceWith("t", i), "main(a t i)"],
  ["replaceWith, with the node itself", ({ b }) => b.replaceWith(b, "t"), "main(a b(x) t i)"],
  ["insertBefore", ({ a, i }) => root.insertBefore(i, a), "main(i a b(x))"],
  ["insertBefore itself", ({ b }) => root.insertBefore(b, b), "main(a b(x) i)"],
  ["replaceChild", ({ a, b, i }) => b.replaceChild(i, b.firstChild ?? a), "main(a b(i))"],
  ["replaceChild with the next one", ({ b, i }) => root.replaceChild(i, b), "main(a i)"],
  ["textContent", ({ b }) => (b.textContent = "y"), "main(a b(y) i)"],
  ["textContent of nothing", ({ b }) => (b.textContent = null), "main(a b i)"],
  ["innerHTML", ({ b }) => (b.innerHTML = "<u>z</u>w"), "main(a b(u(z) w) i)"],
  ["outerHTML", ({ b }) => (b.outerHTML = "<u></u><s></s>"), "main(a u s i)"],
  ["afterbegin", ({ b }) => b.insertAdjacentHTML("afterbegin", "<u></u>"), "main(a b(u x) i)"],
  ["afterend", ({ a }) => a.insertAdjacentHTML("afterEnd", "<u></u>t"), "main(a u t b(x) i)"],
  ["an element", ({ a, i }) => a.insertAdjacentElement("beforebegin", i), "main(i a b(x))"],
  ["a deep clone", ({ a, b }) => a.append(b.cloneNode(true)), "main(a(b(x)) b(x) i)"],
  ["a shallow clone", ({ a, b }) => a.append(b.cloneNode()), "main(a(b) b(x) i)"],
];

it.each(changes)("%s changes the parsed tree and no other", (_, change, expected) => {
  change({ a: parsedNode("a"), b: parsedNode("b"), i: parsedNode("i") });
  expect(outline(root)).toBe(expected);
  const page = nodeFor(FIRST_ID);
  expect(page?.childNodes.length).toBe(3);
  expect(page?.isConnected).toBe(true);
});

const refused: Array<[string, () => unknown, string]> = [
  ["a child in itself", () => parsedNode("b").append(root), "HierarchyRequestError"],
  ["a child of a text", () => parsedNode("b").firstChild?.append("t"), "HierarchyRequestError"],
  ["a second root", () => parsed.append(parsedNode("a")), "HierarchyRequestError"],
  ["a text in the document", () => parsed.append("t"), "HierarchyRequestError"],
  ["another reference", () => root.insertBefore(parsedNode("a"), parsed.body), "NotFoundError"],
  ["another child", () => root.removeChild(parsedNode("html")), "NotFoundError"],
  ["no node", () => root.appendChild(null), "TypeError"],
  ["no position", () => root.insertAdjacentHTML("inside", ""), "SyntaxError"],
];

it.each(refused)("%s is refused", (_, change, error) => {
  let name = "no error";
  try {
    change();
  } catch (thrown) {
    name = String(Reflect.get(Object(thrown), "name"));
  }
  expect(name).toBe(error);
});

it("an iterator goes on after its node was removed", () => {
  const visited: string[] = [];
  // The shim's types keep parsed nodes apart from the interface's, which pages do not.
  // Calling by name keeps the test on that footing.
  const iterator = Reflect.apply(parsed.createNodeIterator, parsed, [root, 1]);
  for (let node = iterator.nextNode(); node; node = iterator.nextNode()) {
    visited.push(node.nodeName);
    if (node.nodeName === "A" || node.nodeName === "B") node.parentNode?.removeChild(node);
  }
  expect(visited).toEqual(["MAIN", "A", "B", "I"]);
});

// The way a sanitizer finds members that markup cannot shadow, on the page's prototypes. The
// receiver can still be a node of any document.
function lookUp(name: string): (node: object, ...args: unknown[]) => unknown {
  for (let proto = Element.prototype; proto; proto = Object.getPrototypeOf(proto)) {
    const member = Object.getOwnPropertyDescriptor(proto, name);
    const own: unknown = member?.get ?? member?.value;
    if (typeof own === "function") return (node, ...args) => Reflect.apply(own, node, args);
  }
  throw new Error(`no member ${name}`);
}

it("members of the page's prototypes answer for the parsed node", () => {
  const b = parsedNode("b");
  expect(lookUp("parentNode")(b)).toBe(root);
  expect(lookUp("nextSibling")(b)).toBe(parsedNode("i"));
  expect(lookUp("childNodes")(b)).toHaveLength(1);
  expect(lookUp("localName")(b)).toBe("b");
  expect(hasParsedHandle(Object(lookUp("cloneNode")(b, true)))).toBe(true);
  lookUp("setAttribute")(b, "title", "t");
  expect(b.getAttribute("title")).toBe("t");
  lookUp("remove")(b);
  expect(outline(root)).toBe("main(a i)");
  expect(() => lookUp("attachShadow")(b, { mode: "open" })).toThrow(TypeError);
});

it("only an element of a parsed document is an Element", () => {
  const b = parsedNode("b");
  expect([b, b.firstChild, parsed].map((node) => node instanceof Element)).toEqual([
    true,
    false,
    false,
  ]);
});
