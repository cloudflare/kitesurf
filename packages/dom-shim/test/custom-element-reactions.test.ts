// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { CustomElementRegistry } from "../../page-script/src/custom-elements.js";
import { deferReactions } from "../src/custom-element-reactions.js";
import { DOMImplementationCls, type DetachedDocument } from "../src/document.js";
import type { Element } from "../src/element/index.js";
import type * as Idl from "../src/idl/types.generated.js";
import { getInternals, getInternalState } from "../src/internal-state.js";
import type { NodeBase } from "../src/node-base.js";
import { liveWrapper } from "../src/registries.js";
import { liveDocument } from "../src/state.js";
import { make, openPage, openRegistry, pageElement, UpgradeTarget } from "./custom-element-page.js";
import { type FakeDom, FIRST_ID } from "./fake-dom.js";

const IDS = ["1", "2", "3", "4", "8", "9", "h", "l", "s"];
const [A, B, RAW] = [FIRST_ID, FIRST_ID + 1, FIRST_ID + 2];

let fake: FakeDom;
let registry: CustomElementRegistry;
let log: string[];
let a: Element;
let b: Element;
let other: DetachedDocument;
// What the next callback of a kind does after it is logged. Each runs once, so that a callback
// that moves its own element does not start again.
let react: Record<string, (() => void) | undefined>;

function label(node: object | null): string {
  if (!node) return "none";
  const name = String(Reflect.get(node, "localName") || "");
  return name.startsWith("x-") ? name.slice(2) : String(Reflect.get(node, "nodeName"));
}

function note(kind: string, element: object, detail?: string): void {
  const sign = Reflect.get(element, "isConnected") === true ? "+" : "-";
  const place = sign + label(Reflect.get(element, "parentNode"));
  log.push(`${kind}:${label(element)}${detail ?? place}`);
  const next = react[kind];
  react[kind] = undefined;
  next?.();
}

const loggedClass = () =>
  class extends UpgradeTarget {
    connectedCallback() {
      note("con", this);
    }
    disconnectedCallback() {
      note("dis", this);
    }
    adoptedCallback(from: unknown, to: unknown) {
      note("ado", this, `(${from === liveDocument()},${to === liveDocument()})`);
    }
  };

const x = (id: string, ...children: NodeBase[]): Element => make(`x-${id}`, ...children);

const otherBody = (): NodeBase => {
  const body = other.documentElement?.lastChild;
  if (!body) throw new Error("the other document has no body");
  return body;
};

function shadowHost(name: string): Element {
  const host = make(name, x("l"));
  host.attachShadow({ mode: "open" }).append(x("s"));
  a.append(host);
  return host;
}

function rangeOver(node: NodeBase): Idl.Range {
  const range = liveDocument().createRange();
  range.selectNodeContents(node);
  return range;
}

beforeEach(() => {
  ({ fake, registry } = openPage("<a></a><b><x-raw></x-raw></b>"));
  vi.spyOn(console, "error").mockImplementation(() => {});
  getInternals().reportException = (error) => {
    log.push(`error:${Reflect.get(Object(error), "message")}`);
  };
  log = [];
  react = {};
  a = pageElement(A);
  b = pageElement(B);
  other = new DOMImplementationCls(liveDocument()).createHTMLDocument("");
});

afterEach(() => {
  getInternalState().afterScriptInsert = null;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

// Each row builds its tree and returns the operation, whose callbacks alone are compared. An
// entry is the callback, the element, whether it is connected, and its parent at that time.
const rows: Array<[string, () => () => void, string]> = [
  [
    "append, then remove",
    () => () => {
      const one = x("1");
      a.append(one);
      one.remove();
    },
    "con:1+A dis:1-none",
  ],
  [
    "removeChild of a tree",
    () => {
      const one = x("1", x("2"), x("3", x("4")));
      a.append(one);
      return () => a.removeChild(one);
    },
    "dis:1-none dis:2-1 dis:3-1 dis:4-3",
  ],
  [
    "a move by append",
    () => {
      const one = x("1", x("2"));
      a.append(one);
      return () => b.append(one);
    },
    "dis:1+B con:1+B dis:2+1 con:2+1",
  ],
  [
    "a move within the parent",
    () => {
      const one = x("1");
      a.append(one);
      return () => a.append(one);
    },
    "dis:1+A con:1+A",
  ],
  [
    "a move by insertBefore",
    () => {
      const one = x("1");
      a.append(one);
      return () => b.insertBefore(one, b.firstChild);
    },
    "dis:1+B con:1+B",
  ],
  [
    "a move of two by before",
    () => {
      const [one, two, mark] = [x("1"), x("2"), make("i")];
      a.append(one, two);
      b.append(mark);
      return () => mark.before(one, two);
    },
    "dis:1+B con:1+B dis:2+B con:2+B",
  ],
  [
    "innerHTML set to nothing",
    () => {
      a.append(x("1"), x("2"));
      return () => {
        a.innerHTML = "";
      };
    },
    "dis:1-none dis:2-none",
  ],
  [
    "textContent set to nothing",
    () => {
      a.append(x("1"), x("2"));
      return () => {
        a.textContent = "";
      };
    },
    "dis:1-none dis:2-none",
  ],
  [
    "innerHTML set to another element",
    () => {
      a.append(x("1"));
      return () => {
        a.innerHTML = "<x-9></x-9>";
      };
    },
    "con:9+A dis:1-none",
  ],
  [
    "outerHTML",
    () => {
      const one = x("1");
      a.append(one);
      return () => {
        one.outerHTML = "<x-8></x-8>";
      };
    },
    "con:8+A dis:1-none",
  ],
  [
    "replaceChildren",
    () => {
      a.append(x("1"));
      const two = x("2");
      return () => a.replaceChildren(two);
    },
    "dis:1-none con:2+A",
  ],
  [
    "replaceChild",
    () => {
      const [one, two] = [x("1"), x("2")];
      a.append(one);
      return () => a.replaceChild(two, one);
    },
    "dis:1-none con:2+A",
  ],
  [
    "replaceChild with a child of the replaced element",
    () => {
      const two = x("2");
      const one = x("1", two);
      a.append(one);
      return () => a.replaceChild(two, one);
    },
    "dis:1-none dis:2+A con:2+A",
  ],
  [
    "replaceWith of two",
    () => {
      const one = x("1");
      a.append(one);
      const [two, three] = [x("2"), x("3")];
      return () => one.replaceWith(two, three);
    },
    "dis:1-none con:2+A con:3+A",
  ],
  [
    "remove from a detached parent",
    () => {
      const one = x("1");
      make("div", one);
      return () => one.remove();
    },
    "",
  ],
  [
    "Range.deleteContents",
    () => {
      a.append(x("1"), x("2"));
      const range = rangeOver(a);
      return () => range.deleteContents();
    },
    "dis:1-none dis:2-none",
  ],
  [
    "Range.extractContents",
    () => {
      a.append(x("1"), x("2"));
      const range = rangeOver(a);
      return () => range.extractContents();
    },
    "dis:1-#document-fragment dis:2-#document-fragment",
  ],
  [
    "remove of a shadow host",
    () => {
      const host = shadowHost("div");
      return () => host.remove();
    },
    "dis:s-#document-fragment dis:l-DIV",
  ],
  [
    "remove of a shadow host that is a custom element",
    () => {
      const host = shadowHost("x-h");
      return () => host.remove();
    },
    "dis:h-none dis:s-#document-fragment dis:l-h",
  ],
  [
    "a move into another document",
    () => {
      const one = x("1", x("2"));
      a.append(one);
      const body = otherBody();
      return () => body.appendChild(one);
    },
    "dis:1+BODY ado:1(true,false) con:1+BODY dis:2+1 ado:2(true,false) con:2+1",
  ],
  [
    "a move back from another document",
    () => {
      const one = x("1", x("2"));
      otherBody().appendChild(one);
      return () => a.append(one);
    },
    "dis:1+A ado:1(false,true) con:1+A dis:2+1 ado:2(false,true) con:2+1",
  ],
  [
    "adoptNode",
    () => {
      const one = x("1");
      a.append(one);
      return () => other.adoptNode(one);
    },
    "dis:1-none ado:1(true,false)",
  ],
  [
    "connectedCallback that removes its element",
    () => {
      const one = x("1");
      react.con = () => {
        one.remove();
        log.push("after");
      };
      return () => a.append(one);
    },
    "con:1+A dis:1-none after",
  ],
  [
    "disconnectedCallback that inserts its element again",
    () => {
      const one = x("1");
      a.append(one);
      react.dis = () => {
        b.append(one);
        log.push("after");
      };
      return () => one.remove();
    },
    "dis:1-none con:1+B after",
  ],
  [
    "a callback that moves an element whose own callbacks still wait",
    () => {
      const [one, two] = [x("1"), x("2")];
      react.con = () => {
        b.append(two);
        log.push("after");
      };
      return () => a.append(one, two);
    },
    "con:1+A con:2+B dis:2+B con:2+B after",
  ],
  [
    "disconnectedCallback that throws",
    () => {
      a.append(x("1"), x("2"));
      react.dis = () => {
        throw new Error("boom");
      };
      return () => {
        a.innerHTML = "";
      };
    },
    "dis:1-none error:boom dis:2-none",
  ],
  [
    "callbacks that the class gets after define",
    () => {
      class Late extends UpgradeTarget {}
      registry.define("x-late", Late);
      const [late, own] = [x("late"), x("late")];
      const added = loggedClass().prototype;
      Object.defineProperties(Late.prototype, Object.getOwnPropertyDescriptors(added));
      Reflect.set(own, "connectedCallback", () => log.push("own"));
      return () => {
        a.append(late, own);
        a.innerHTML = "";
      };
    },
    "",
  ],
  [
    "an element without a definition",
    () => () => {
      const none = x("none");
      a.append(none);
      none.remove();
    },
    "",
  ],
];

it.each(rows)("%s", (_, build, expected) => {
  for (const id of IDS) registry.define(`x-${id}`, loggedClass());
  const operate = build();
  log = [];
  operate();
  expect(log.join(" ")).toBe(expected);
});

it("looks for elements in what leaves only when a class has the callback", () => {
  const walk = vi.spyOn(fake, "customElementCandidates");
  registry.define(
    "x-plain",
    class extends UpgradeTarget {
      connectedCallback() {}
    },
  );
  const tree = make("div", x("plain"));
  a.append(tree);
  walk.mockClear();
  tree.remove();
  a.textContent = "";
  a.innerHTML = "";
  other.adoptNode(tree);
  expect(walk).not.toHaveBeenCalled();

  registry.define("x-1", loggedClass());
  walk.mockClear();
  b.remove();
  expect(walk.mock.calls).toEqual([[B, true, "", ""]]);
  expect(liveWrapper(RAW)).toBeUndefined();
});

// The script defines the class while the operation that inserted it runs. Up to then the
// operation did not wait for callbacks, because there were none.
it("a first define() inside an operation connects what the operation inserts", () => {
  const expected = { append: "con:1+A defined", replaceChildren: "defined con:1+A" };
  getInternalState().afterScriptInsert = () => {
    registry.define("x-1", loggedClass());
    log.push("defined");
  };
  for (const method of ["append", "replaceChildren"] as const) {
    registry = openRegistry(fake);
    log = [];
    a[method](make("script", "define"), x("1"));
    expect(log.join(" ")).toBe(expected[method]);
  }
});

it("removes an element whose isConnected the page broke", () => {
  registry.define("x-1", loggedClass());
  const broken = make("div");
  a.append(broken);
  Object.defineProperty(broken, "isConnected", {
    get: () => {
      throw new Error("page code");
    },
  });
  broken.remove();
  expect(a.childNodes.length).toBe(0);
});

function isConstructor(fn: Function): boolean {
  try {
    Reflect.construct(Object, [], fn);
    return true;
  } catch {
    return false;
  }
}

it("deferReactions keeps the shape of a method and of an accessor", () => {
  class Sample {
    value = "";
    join(first: string, second: string): string {
      return first + second;
    }
    get text(): string {
      return this.value;
    }
    set text(value: string) {
      this.value = value;
    }
  }
  const shape = (name: string) => {
    const member = Object.getOwnPropertyDescriptor(Sample.prototype, name);
    if (!member) throw new Error(`no member ${name}`);
    const { set, value, ...flagsAndGetter } = member;
    const fn: Function = set ?? value;
    return [fn.name, fn.length, Object.hasOwn(fn, "prototype"), isConstructor(fn), flagsAndGetter];
  };
  const before = [shape("join"), shape("text")];
  deferReactions(Sample.prototype, ["join", "text"]);
  expect([shape("join"), shape("text")]).toEqual(before);
  expect(before[0].slice(0, 4)).toEqual(["join", 2, false, false]);

  const use = () => {
    const sample = new Sample();
    sample.text = sample.join("a", "b");
    return sample.text;
  };
  expect(use()).toBe("ab");
  registry.define("x-1", loggedClass());
  expect(use()).toBe("ab");
});
