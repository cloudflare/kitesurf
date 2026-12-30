// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// An entry is the callback, the element, whether it is connected, and its parent at that time.
// https://html.spec.whatwg.org/multipage/custom-elements.html#custom-element-reactions
test("custom elements hear that they leave a document or change it", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    let log: string[] = [];
    // What the next callback of a kind does after it is logged. Each runs once, so that a callback
    // that moves its own element does not start again.
    const react = new Map<string, () => void>();
    const label = (node: Node | null) => (node ? (node as Element).id || node.nodeName : "none");
    const note = (kind: string, element: Element, detail?: string) => {
      const place = (element.isConnected ? "+" : "-") + label(element.parentNode);
      log.push(`${kind}:${element.id}${detail ?? place}`);
      const next = react.get(kind);
      react.delete(kind);
      next?.();
    };
    customElements.define(
      "x-e",
      class extends HTMLElement {
        connectedCallback() {
          note("con", this);
        }
        disconnectedCallback() {
          note("dis", this);
        }
        adoptedCallback(from: Document, to: Document) {
          note("ado", this, `(${from === document},${to === document})`);
        }
      },
    );
    class Late extends HTMLElement {}
    customElements.define("x-late", Late);
    Reflect.set(Late.prototype, "connectedCallback", () => log.push("late"));
    Reflect.set(Late.prototype, "disconnectedCallback", () => log.push("late"));
    window.addEventListener("error", (event) => {
      log.push("error:" + event.message);
      event.preventDefault();
    });

    const make = (tag: string, id: string, ...children: Node[]) => {
      const element = Object.assign(document.createElement(tag), { id });
      element.append(...children);
      return element;
    };
    const x = (id: string, ...children: Node[]) => make("x-e", id, ...children);
    const a = make("div", "a");
    const b = make("div", "b");
    const other = document.implementation.createHTMLDocument("");
    // The children go into a first, and what that logs is dropped: a row holds only what the
    // operation itself causes.
    const run = (children: Node[], operate: () => unknown) => {
      react.clear();
      b.replaceChildren();
      a.replaceChildren(...children);
      document.body.append(a, b);
      log = [];
      operate();
      return log.join(" ");
    };
    const shadowHost = (tag: string) => {
      const host = make(tag, "h", x("l"));
      host.attachShadow({ mode: "open" }).append(x("s"));
      return host;
    };
    const contentsOf = (node: Node) => {
      const range = document.createRange();
      range.selectNodeContents(node);
      return range;
    };

    const rows: Record<string, string> = {};
    const one = x("1", x("2"), x("3", x("4")));
    rows.append = run([], () => a.append(one));
    rows.remove = run([one], () => one.remove());
    const moved = x("1", x("2"));
    rows.move = run([moved], () => b.append(moved));
    rows.moveInPlace = run([moved], () => a.append(moved));
    rows.moveBefore = run([moved], () => b.insertBefore(moved, null));
    rows.innerHTML = run([x("1"), x("2")], () => (a.innerHTML = ""));
    rows.textContent = run([x("1"), x("2")], () => (a.textContent = ""));
    rows.newInnerHTML = run([x("1")], () => (a.innerHTML = "<x-e id=9></x-e>"));
    const replaced = x("1");
    rows.outerHTML = run([replaced], () => (replaced.outerHTML = "<x-e id=8></x-e>"));
    rows.replaceChildren = run([x("1")], () => a.replaceChildren(x("2")));
    rows.replaceChild = run([replaced], () => a.replaceChild(x("2"), replaced));
    rows.replaceWith = run([replaced], () => replaced.replaceWith(x("2"), x("3")));
    make("div", "detached", replaced);
    rows.detached = run([], () => replaced.remove());
    rows.deleteContents = run([x("1"), x("2")], () => contentsOf(a).deleteContents());
    rows.extractContents = run([x("1"), x("2")], () => contentsOf(a).extractContents());
    const host = shadowHost("div");
    rows.shadow = run([host], () => host.remove());
    const customHost = shadowHost("x-e");
    rows.customShadow = run([customHost], () => customHost.remove());
    rows.otherDocument = run([moved], () => other.body.append(moved));
    rows.back = run([], () => a.append(moved));
    rows.adoptNode = run([replaced], () => other.adoptNode(replaced));
    const self = x("1");
    rows.removesItself = run([], () => {
      react.set("con", () => {
        self.remove();
        log.push("after");
      });
      a.append(self);
    });
    rows.movesItself = run([self], () => {
      react.set("dis", () => {
        b.append(self);
        log.push("after");
      });
      self.remove();
    });
    rows.throws = run([x("1"), x("2")], () => {
      react.set("dis", () => {
        throw new Error("boom");
      });
      a.innerHTML = "";
    });
    rows.late = run([make("x-late", "1")], () => (a.innerHTML = ""));
    rows.noDefinition = run([make("x-none", "1")], () => (a.innerHTML = ""));
    return rows;
  });

  expect(result).toEqual({
    append: "con:1+a con:2+1 con:3+1 con:4+3",
    remove: "dis:1-none dis:2-1 dis:3-1 dis:4-3",
    move: "dis:1+b con:1+b dis:2+1 con:2+1",
    moveInPlace: "dis:1+a con:1+a dis:2+1 con:2+1",
    moveBefore: "dis:1+b con:1+b dis:2+1 con:2+1",
    innerHTML: "dis:1-none dis:2-none",
    textContent: "dis:1-none dis:2-none",
    newInnerHTML: "con:9+a dis:1-none",
    outerHTML: "con:8+a dis:1-none",
    replaceChildren: "dis:1-none con:2+a",
    replaceChild: "dis:1-none con:2+a",
    replaceWith: "dis:1-none con:2+a con:3+a",
    detached: "",
    deleteContents: "dis:1-none dis:2-none",
    extractContents: "dis:1-#document-fragment dis:2-#document-fragment",
    shadow: "dis:s-#document-fragment dis:l-h",
    customShadow: "dis:h-none dis:s-#document-fragment dis:l-h",
    otherDocument: "dis:1+BODY ado:1(true,false) con:1+BODY dis:2+1 ado:2(true,false) con:2+1",
    back: "dis:1+a ado:1(false,true) con:1+a dis:2+1 ado:2(false,true) con:2+1",
    adoptNode: "dis:1-none ado:1(true,false)",
    removesItself: "con:1+a dis:1-none after",
    movesItself: "dis:1-none con:1+b after",
    throws: "dis:1-none error:Uncaught Error: boom dis:2-none",
    late: "",
    noDefinition: "",
  });
});

// Each script runs during the insertion, while the rest of the operation still waits. The first
// defines the class of the element after it, the second moves such an element.
test("an inserted script defines and moves the elements inserted with it", async ({ page }) => {
  await setContent(page, '<!doctype html><body><div id="a"></div><div id="b"></div></body>');
  const result = await page.evaluate(() => {
    const log: string[] = [];
    Reflect.set(globalThis, "__log", log);
    const a = document.getElementById("a")!;
    const script = (source: string) =>
      Object.assign(document.createElement("script"), { textContent: source });
    const element = (id: string) => Object.assign(document.createElement("x-s"), { id });
    const observer = new MutationObserver(() => {});
    observer.observe(a, { childList: true });

    const define = script(`customElements.define("x-s", class extends HTMLElement {
      connectedCallback() { __log.push("con:" + this.id + "+" + this.parentNode.id); }
      disconnectedCallback() { __log.push("dis:" + this.id + "+" + this.parentNode.id); }
    });
    __log.push("defined");`);
    a.replaceChildren(define, element("1"));
    log.push("returned");
    a.append(
      script('document.getElementById("b").append(document.getElementById("2"));'),
      element("2"),
    );
    const records = observer
      .takeRecords()
      .map(({ addedNodes, removedNodes }) => [addedNodes.length, removedNodes.length]);
    return { log, records };
  });

  expect(result).toEqual({
    log: ["defined", "con:1+a", "returned", "con:2+b", "dis:2+b", "con:2+b"],
    records: [
      [2, 0],
      [2, 0],
      [0, 1],
    ],
  });
});
