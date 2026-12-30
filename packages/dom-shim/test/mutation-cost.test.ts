// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Element } from "../src/element/index.js";
import type * as Idl from "../src/idl/types.generated.js";
import { buildDocument } from "../src/index.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import { elemNs } from "../src/registries.js";
import { elementFor, liveDocument } from "../src/state.js";
import type { HTMLFormElement } from "../src/element/forms/form.js";
import type { HTMLInputElement } from "../src/element/forms/input.js";
import type { HTMLLabelElement } from "../src/element/forms/label.js";
import type { HTMLOptionElement, HTMLSelectElement } from "../src/element/forms/select.js";
import { FakeDom, FIRST_ID } from "./fake-dom.js";

const LIST_ID = FIRST_ID;
const [SMALL, LARGE] = [1_000, 4_000];

// The calls into wasm, and the node ids that came back from them. A step that lists all siblings
// again for every node makes few calls, but it shows in the ids.
let cost = { calls: 0, ids: 0 };
let page: PageDom;
let observer: MutationObserverImpl | null = null;

class PageDom extends FakeDom {
  // The shim binds the attribute calls to the first document of the process, so they go on from
  // there to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(page, id, name, value);
  }
}

function counted(dom: PageDom): object {
  const methods: Record<string, unknown> = {};
  for (const proto of [FakeDom.prototype, PageDom.prototype]) {
    for (const name of Object.getOwnPropertyNames(proto)) {
      const method: unknown = Reflect.get(dom, name);
      if (name === "constructor" || typeof method !== "function") continue;
      methods[name] = (...args: unknown[]): unknown => {
        const result: unknown = Reflect.apply(method, dom, args);
        cost.calls++;
        if (Array.isArray(result)) cost.ids += result.length;
        return result;
      };
    }
  }
  return Object.create(methods);
}

function openList(rows: number): Element {
  page = new PageDom(`<ul>${"<li></li>".repeat(rows)}</ul>`);
  const handle = counted(page) as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  const list = elementFor(LIST_ID);
  if (!list) throw new Error("the page has no list");
  return list;
}

const make = (name: string): Element => liveDocument().createElement(name);

function wrapRows(list: Element): Element[] {
  return Array.from(list.children);
}

function observe(
  target: Idl.Node,
  options: Idl.MutationObserverInit = { childList: true, subtree: true },
): void {
  observer = new MutationObserverImpl(() => {});
  observer.observe(target, options);
}

function observeBody(options: Idl.MutationObserverInit): void {
  const body = liveDocument().body;
  if (!body) throw new Error("the page has no body");
  observe(body, options);
}

beforeEach(() => {
  cost = { calls: 0, ids: 0 };
});

afterEach(() => {
  observer?.disconnect();
  observer = null;
  vi.unstubAllGlobals();
});

// What a script does to a list of `size` rows. Only the function that comes back is measured, and
// the rest prepares the page for it.
type Prepare = (list: Element, size: number) => () => void;

const appendRows: Prepare = (list, size) => () => {
  for (let i = 0; i < size; i++) list.appendChild(make("li"));
};

const prepareGetByClass: Prepare = (list, size) => {
  for (let i = 0; i < size; i++) list.children[i].className = "row";
  return () => {
    const rows = list.getElementsByClassName("row");
    for (let i = 0; i < rows.length; i++) rows[i].setAttribute("title", "x");
  };
};

const prepareFormElements: Prepare = (list, size) => {
  const form = liveDocument().createElement("form") as HTMLFormElement;
  list.append(form);
  for (let i = 0; i < size; i++) form.append(liveDocument().createElement("input"));
  return () => {
    const els = form.elements;
    for (let i = 0; i < els.length; i++) els[i].setAttribute("title", "x");
  };
};

const prepareSelectOptions: Prepare = (list, size) => {
  const select = liveDocument().createElement("select") as HTMLSelectElement;
  list.append(select);
  for (let i = 0; i < size; i++) {
    const option = liveDocument().createElement("option") as HTMLOptionElement;
    option.value = `v${i}`;
    select.append(option);
  }
  return () => {
    const options = select.options;
    for (let i = 0; i < options.length; i++) options[i].setAttribute("title", "x");
  };
};

const prepareSelectSelectedIndex: Prepare = (list, size) => {
  const select = liveDocument().createElement("select") as HTMLSelectElement;
  list.append(select);
  for (let i = 0; i < size; i++) {
    const option = liveDocument().createElement("option") as HTMLOptionElement;
    option.value = `v${i}`;
    select.append(option);
  }
  return () => {
    select.selectedIndex = size - 1;
  };
};

const prepareSelectValue: Prepare = (list, size) => {
  const select = liveDocument().createElement("select") as HTMLSelectElement;
  list.append(select);
  for (let i = 0; i < size; i++) {
    const option = liveDocument().createElement("option") as HTMLOptionElement;
    option.value = `v${i}`;
    select.append(option);
  }
  return () => {
    select.value = `v${size - 1}`;
  };
};

const prepareControlLabels: Prepare = (list, size) => {
  const rows: HTMLLabelElement[] = [];
  for (let i = 0; i < size; i++) {
    const label = liveDocument().createElement("label") as HTMLLabelElement;
    if (i === 0) label.htmlFor = "target";
    list.append(label);
    rows.push(label);
  }
  const input = liveDocument().createElement("input") as HTMLInputElement;
  input.id = "target";
  list.append(input);
  void input.labels?.length;
  return () => {
    for (let i = 0; i < size; i++) {
      rows[i].setAttribute("title", "x");
      void input.labels?.length;
    }
  };
};

function makeRowTemplate(): Element {
  const template = make("tr");
  const td1 = make("td");
  td1.append(liveDocument().createTextNode(""));
  const td2 = make("td");
  const a2 = make("a");
  a2.append(liveDocument().createTextNode(""));
  td2.append(a2);
  const td3 = make("td");
  const a3 = make("a");
  a3.append(make("span"));
  td3.append(a3);
  template.append(td1, td2, td3, make("td"));
  return template;
}

const prepareCloneRow: Prepare = (_list, size) => {
  const template = makeRowTemplate();
  return () => {
    for (let i = 0; i < size; i++) {
      const row = template.cloneNode(true) as Element;
      const firstTd = row.firstChild as Element;
      const anchor = firstTd.nextSibling!.firstChild as Element;
      firstTd.firstChild!.nodeValue = "1";
      anchor.firstChild!.nodeValue = "a";
    }
  };
};

const cases: Array<[name: string, callsPerRow: number, prepare: Prepare]> = [
  ["creating and appending rows", 2, appendRows],
  [
    "appending rows that an observer of the whole tree sees",
    6,
    (list, size) => {
      observe(list);
      return appendRows(list, size);
    },
  ],
  [
    "inserting a fragment of rows",
    2,
    (list, size) => {
      const fragment = liveDocument().createDocumentFragment();
      for (let i = 0; i < size; i++) fragment.appendChild(make("li"));
      return () => list.insertBefore(fragment, list.firstChild);
    },
  ],
  [
    "moving every row to the front",
    4,
    (list, size) => () => {
      for (let i = 0; i < size; i++) {
        const last = list.lastChild;
        if (last) list.insertBefore(last, list.firstChild);
      }
    },
  ],
  [
    "inserting rows right after the first one",
    14,
    (list, size) => () => {
      const first = list.children[0];
      for (let i = 0; i < size; i++) first.insertAdjacentElement("afterend", make("li"));
    },
  ],
  [
    "removing every second row",
    1,
    (list) => {
      const rows = wrapRows(list);
      return () => {
        for (let i = 0; i < rows.length; i += 2) list.removeChild(rows[i]);
      };
    },
  ],
  [
    "taking the rows out one by one from the front",
    10,
    (list) => () => {
      while (list.firstChild) list.removeChild(list.firstChild);
    },
  ],
  ["replaceChildren() of rows that no script has seen", 4, (list) => () => list.replaceChildren()],
  [
    "replaceChildren() of rows that a script holds",
    1,
    (list) => {
      wrapRows(list);
      return () => list.replaceChildren();
    },
  ],
  [
    "emptying textContent of rows that a script holds",
    1,
    (list) => {
      wrapRows(list);
      return () => {
        list.textContent = "";
      };
    },
  ],
  [
    "reading the lists of children after every insertion",
    14,
    (list, size) => () => {
      for (let i = 0; i < size; i++) {
        list.appendChild(make("li"));
        expect(list.childNodes[size + i]).toBe(list.lastChild);
        expect(list.children.length).toBe(size + i + 1);
      }
    },
  ],
  [
    "writing an attribute of every child by its index",
    4,
    (list) => () => {
      for (let i = 0; i < list.children.length; i++) list.children[i].setAttribute("title", "x");
    },
  ],
  [
    "writing an attribute of every element of a name by its index",
    4,
    (list) => () => {
      const rows = list.getElementsByTagName("li");
      for (let i = 0; i < rows.length; i++) rows[i].setAttribute("title", "x");
    },
  ],
  ["writing an attribute of every element of a class by its index", 4, prepareGetByClass],
  ["writing an attribute of every form control by its index", 4, prepareFormElements],
  ["writing an attribute of every select option by its index", 4, prepareSelectOptions],
  ["setting selectedIndex on a long select", 4, prepareSelectSelectedIndex],
  ["setting value on a long select", 4, prepareSelectValue],
  ["reading labels of every form control by its index", 4, prepareControlLabels],
  ["cloning a ten-node row template and filling two texts", 13, prepareCloneRow],
  // The range lives until it is collected, and every later removal would have to look at it. So no
  // case may come after this one.
  [
    "removing rows while a range is in the list",
    12,
    (list) => {
      const rows = wrapRows(list);
      const range = liveDocument().createRange();
      range.setStart(list, rows.length);
      return () => {
        for (const row of rows) list.removeChild(row);
        expect(range.startOffset).toBe(0);
      };
    },
  ],
];

function measure(prepare: Prepare, size: number): typeof cost {
  const run = prepare(openList(size), size);
  cost = { calls: 0, ids: 0 };
  run();
  observer?.disconnect();
  return { ...cost };
}

function callsOf(run: () => void): number {
  cost = { calls: 0, ids: 0 };
  run();
  return cost.calls;
}

it("cloning a plain row template makes one wasm call even with comments and dirty inputs elsewhere", () => {
  const fake = new PageDom("<div></div>");
  page = fake;
  const names: string[] = [];
  const methods: Record<string, unknown> = {};
  for (const proto of [FakeDom.prototype, PageDom.prototype]) {
    for (const name of Object.getOwnPropertyNames(proto)) {
      const method: unknown = Reflect.get(fake, name);
      if (name === "constructor" || typeof method !== "function") continue;
      methods[name] = (...args: unknown[]): unknown => {
        const result: unknown = Reflect.apply(method, fake, args);
        names.push(name);
        cost.calls++;
        if (Array.isArray(result)) cost.ids += result.length;
        return result;
      };
    }
  }
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = Object.create(methods) as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  const doc = liveDocument();
  const body = doc.body;
  if (!body) throw new Error("the page has no body");
  const template = makeRowTemplate();
  body.append(doc.createComment("other"));
  const dirty = doc.createElement("input");
  dirty.value = "edited";
  body.append(dirty);
  const materialized = doc.createElement("template");
  const materializedContent = materialized.content;
  if (!materializedContent) throw new Error("template has no content");
  const materializedChild = doc.createElement("b");
  materializedChild.textContent = "x";
  materializedContent.append(materializedChild);
  body.append(materialized);

  cost = { calls: 0, ids: 0 };
  names.length = 0;
  const tr = template.cloneNode(true) as Element;
  expect(cost.calls).toBe(1);
  expect(cost.ids).toBe(0);
  expect(names).toEqual(["cloneSubtree"]);

  cost = { calls: 0, ids: 0 };
  names.length = 0;
  const td1 = tr.firstChild as Element;
  const a2 = td1.nextSibling!.firstChild as Element;
  const t1 = td1.firstChild!;
  const t2 = a2.firstChild!;
  t1.nodeValue = "1";
  t2.nodeValue = "a";
  expect(names.filter((name) => name === "nodeInfo").length).toBe(0);
  expect(names.filter((name) => name === "parentId").length).toBe(0);
  expect(t1.nodeValue).toBe("1");
  expect(t2.nodeValue).toBe("a");
});

it("importing and cloning plain template contents makes one wasm call", () => {
  const fake = new PageDom("<div></div>");
  page = fake;
  const names: string[] = [];
  const methods: Record<string, unknown> = {};
  for (const proto of [FakeDom.prototype, PageDom.prototype]) {
    for (const name of Object.getOwnPropertyNames(proto)) {
      const method: unknown = Reflect.get(fake, name);
      if (name === "constructor" || typeof method !== "function") continue;
      methods[name] = (...args: unknown[]): unknown => {
        const result: unknown = Reflect.apply(method, fake, args);
        names.push(name);
        cost.calls++;
        if (Array.isArray(result)) cost.ids += result.length;
        return result;
      };
    }
  }
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = Object.create(methods) as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  const doc = liveDocument();

  const rowTemplate = doc.createElement("template");
  const rowContent = rowTemplate.content;
  if (!rowContent) throw new Error("template has no content");
  const row = doc.createElement("tr");
  const td1 = doc.createElement("td");
  td1.append(doc.createTextNode(" "));
  const td2 = doc.createElement("td");
  const a2 = doc.createElement("a");
  a2.append(doc.createTextNode(" "));
  td2.append(a2);
  const td3 = doc.createElement("td");
  const a3 = doc.createElement("a");
  a3.append(doc.createElement("span"));
  td3.append(a3);
  row.append(td1, td2, td3, doc.createElement("td"));
  rowContent.append(row);

  const smallTemplate = doc.createElement("template");
  const smallContent = smallTemplate.content;
  if (!smallContent) throw new Error("template has no content");
  const div = doc.createElement("div");
  const span = doc.createElement("span");
  span.textContent = "a";
  const b = doc.createElement("b");
  b.textContent = "b";
  div.append(span, b);
  smallContent.append(div);

  const measure = (run: () => void): { calls: number; ids: number; names: string[] } => {
    cost = { calls: 0, ids: 0 };
    names.length = 0;
    run();
    return { calls: cost.calls, ids: cost.ids, names: [...names] };
  };

  const importedRow = measure(() => {
    doc.importNode(rowContent, true);
  });
  expect(importedRow).toEqual({ calls: 1, ids: 0, names: ["cloneSubtree"] });
  expect(elemNs.size).toBe(0);

  const importedSmall = measure(() => {
    doc.importNode(smallContent, true);
  });
  expect(importedSmall).toEqual({ calls: 1, ids: 0, names: ["cloneSubtree"] });
  expect(elemNs.size).toBe(0);

  const clonedRow = measure(() => {
    rowContent.cloneNode(true);
  });
  expect(clonedRow).toEqual({ calls: 1, ids: 0, names: ["cloneSubtree"] });

  const clonedSmall = measure(() => {
    smallContent.cloneNode(true);
  });
  expect(clonedSmall).toEqual({ calls: 1, ids: 0, names: ["cloneSubtree"] });
  expect(elemNs.size).toBe(0);
});

it("appends under an attributes observer keep the unobserved cost", () => {
  const list = openList(4);
  observeBody({ attributes: true, subtree: true });
  expect(
    callsOf(() => {
      const li = make("li");
      list.appendChild(li);
    }),
  ).toBeLessThanOrEqual(2);
});

it("appends under a characterData observer keep the unobserved cost", () => {
  const list = openList(4);
  observeBody({ characterData: true, subtree: true });
  expect(
    callsOf(() => {
      const li = make("li");
      list.appendChild(li);
    }),
  ).toBeLessThanOrEqual(2);
});

it("appends under a childList subtree observer cost at most five calls", () => {
  const list = openList(0);
  observeBody({ childList: true, subtree: true });
  expect(
    callsOf(() => {
      const li = make("li");
      list.appendChild(li);
    }),
  ).toBeLessThanOrEqual(5);
});

it("removals under an attributes observer keep the unobserved cost", () => {
  const list = openList(4);
  const rows = wrapRows(list);
  observeBody({ attributes: true, subtree: true });
  const row = rows[0];
  expect(callsOf(() => list.removeChild(row))).toBeLessThanOrEqual(1);
});

it("removals under a childList subtree observer cost at most four calls", () => {
  const list = openList(4);
  const rows = wrapRows(list);
  observeBody({ childList: true, subtree: true });
  const row = rows[0];
  expect(callsOf(() => list.removeChild(row))).toBeLessThanOrEqual(4);
});

it("attribute writes under a childList observer do not read the old value", () => {
  const list = openList(4);
  const rows = wrapRows(list);
  observeBody({ childList: true, subtree: true });
  const row = rows[0];
  expect(callsOf(() => row.setAttribute("title", "x"))).toBeLessThanOrEqual(1);
});

it("replaceChild and replaceWith take one core call", () => {
  let list = openList(4);
  let rows = wrapRows(list);
  let fresh = make("li");
  expect(callsOf(() => list.replaceChild(fresh, rows[0]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => list.replaceChild(make("li"), rows[0]))).toBeLessThanOrEqual(2);

  list = openList(4);
  rows = wrapRows(list);
  fresh = make("li");
  expect(callsOf(() => rows[1].replaceWith(fresh))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => rows[1].replaceWith(make("li")))).toBeLessThanOrEqual(2);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => list.replaceChild(rows[2], rows[1]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => list.replaceChild(rows[0], rows[1]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => rows[0].replaceWith(rows[0]))).toBeLessThanOrEqual(1);

  fresh = make("li");
  const detached = make("li");
  expect(callsOf(() => detached.replaceWith(fresh))).toBeLessThanOrEqual(1);
});

it("replaceChild under an attributes observer keeps the unobserved cost", () => {
  const list = openList(4);
  const rows = wrapRows(list);
  const fresh = make("li");
  observeBody({ attributes: true, subtree: true });
  expect(callsOf(() => list.replaceChild(fresh, rows[0]))).toBeLessThanOrEqual(1);
});

it("replaceChild under a childList subtree observer costs at most five calls", () => {
  const list = openList(4);
  const rows = wrapRows(list);
  const fresh = make("li");
  observeBody({ childList: true, subtree: true });
  expect(callsOf(() => list.replaceChild(fresh, rows[0]))).toBeLessThanOrEqual(5);
  const records = observer?.takeRecords() ?? [];
  expect(records.length).toBe(1);
  expect(records[0].target).toBe(list);
  expect(Array.from(records[0].addedNodes)).toEqual([fresh]);
  expect(Array.from(records[0].removedNodes)).toEqual([rows[0]]);
  expect(records[0].previousSibling).toBeNull();
  expect(records[0].nextSibling).toBe(rows[1]);
});

it.each(cases)("%s costs each row the same in a longer list", (_name, callsPerRow, prepare) => {
  const small = measure(prepare, SMALL);
  const large = measure(prepare, LARGE);
  expect(large.calls).toBeLessThanOrEqual(callsPerRow * LARGE + 50);
  expect(large.calls).toBeLessThan(5 * small.calls + 50);
  expect(large.ids).toBeLessThan(5 * small.ids + 50);
});

function openSelect(size: number): { select: HTMLSelectElement; first: HTMLOptionElement } {
  const list = openList(0);
  const select = liveDocument().createElement("select") as HTMLSelectElement;
  list.append(select);
  let first: HTMLOptionElement | null = null;
  for (let i = 0; i < size; i++) {
    const option = liveDocument().createElement("option") as HTMLOptionElement;
    option.value = `v${i}`;
    select.append(option);
    if (first === null) first = option;
  }
  if (first === null) throw new Error("the select has no option");
  return { select, first };
}

const optionSteps: Array<
  [name: string, run: (select: HTMLSelectElement, first: HTMLOptionElement) => unknown]
> = [
  ["select.item(0)", (select) => select.item(0)],
  ["select.options.remove(0)", (select) => select.options.remove(0)],
  ["select.options[0] = null", (select) => Reflect.set(select.options, "0", null)],
  ["first option index", (_select, first) => first.index],
];

it.each(optionSteps)("%s costs the same in a longer option list", (_name, run) => {
  const costs = [20, 2_000].map((size) => {
    const { select, first } = openSelect(size);
    cost = { calls: 0, ids: 0 };
    run(select, first);
    return { ...cost };
  });
  expect(costs[1].calls).toBe(costs[0].calls);
  expect(costs[1].ids).toBe(costs[0].ids);
});

const steps: Array<[name: string, run: (list: Element) => unknown]> = [
  ["appending a row", (list) => list.appendChild(make("li"))],
  ["removing a row", (list) => list.removeChild(list.children[0])],
  ["asking a row whether it is connected", (list) => list.children[0].isConnected],
];

// The list is in as many nested blocks as on a real page, and in far more. An observer of the
// outermost block has to be found from the list.
it.each(steps)("%s costs the same at any depth", (_name, run) => {
  const costs = [4, 200].map((depth) => {
    const list = openList(3);
    wrapRows(list);
    let around = list;
    for (let i = 0; i < depth; i++) {
      const block = make("div");
      around.replaceWith(block);
      block.append(around);
      around = block;
    }
    observe(around);
    cost = { calls: 0, ids: 0 };
    run(list);
    observer?.disconnect();
    return cost.calls;
  });
  expect(costs[1]).toBe(costs[0]);
});

it("empties wrapped rows in one core call", () => {
  const empties: Array<(list: Element) => void> = [
    (list) => {
      list.textContent = "";
    },
    (list) => {
      list.innerHTML = "";
    },
    (list) => {
      list.replaceChildren();
    },
  ];
  for (const empty of empties) {
    const list = openList(1_000);
    wrapRows(list);
    cost = { calls: 0, ids: 0 };
    empty(list);
    expect(cost.calls).toBeLessThanOrEqual(1);
  }
});

it("creates nodes with a single core call", () => {
  openList(1);
  cost = { calls: 0, ids: 0 };
  make("section");
  expect(cost.calls).toBe(1);

  make("li");
  cost = { calls: 0, ids: 0 };
  make("li");
  expect(cost.calls).toBe(1);

  cost = { calls: 0, ids: 0 };
  const svg = liveDocument().createElementNS("http://www.w3.org/2000/svg", "linearGradient");
  expect(cost.calls).toBe(1);
  expect(svg.localName).toBe("linearGradient");
  expect(svg.tagName).toBe("linearGradient");

  cost = { calls: 0, ids: 0 };
  liveDocument().createTextNode("x");
  expect(cost.calls).toBe(1);

  cost = { calls: 0, ids: 0 };
  liveDocument().createComment("c");
  expect(cost.calls).toBe(1);

  cost = { calls: 0, ids: 0 };
  liveDocument().createDocumentFragment();
  expect(cost.calls).toBe(1);
});

it("creates, moves, and removes nodes with few core calls", () => {
  let list = openList(4);
  expect(
    callsOf(() => {
      const li = make("li");
      list.appendChild(li);
    }),
  ).toBeLessThanOrEqual(2);

  list = openList(4);
  expect(
    callsOf(() => {
      const li = make("li");
      const text = liveDocument().createTextNode("x");
      li.appendChild(text);
      list.appendChild(li);
    }),
  ).toBeLessThanOrEqual(4);

  list = openList(4);
  let rows = wrapRows(list);
  expect(callsOf(() => list.appendChild(rows[0]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  const other = make("div");
  list.appendChild(other);
  expect(callsOf(() => other.appendChild(rows[0]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => list.insertBefore(rows[1], rows[0]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  const cross = make("div");
  const anchor = make("span");
  cross.appendChild(anchor);
  list.appendChild(cross);
  expect(callsOf(() => cross.insertBefore(rows[0], anchor))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => list.removeChild(rows[0]))).toBeLessThanOrEqual(1);

  list = openList(4);
  rows = wrapRows(list);
  expect(callsOf(() => rows[0].remove())).toBeLessThanOrEqual(2);
});
