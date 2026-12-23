// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { buildDocument, sweepDetachedWrappers } from "./dom-shim.js";

const APPEND_ROWS = 200;
const ITEMS = 64;
const BYTES_BATCH = 64;
const STYLE_READ_ITEMS = 200;
const STYLE_READ_FRAMES = 4;
const STYLE_LOOKUP_DECLS =
  "color: red; width: 100px; height: 20px; display: block; position: relative; top: 4px; left: 8px; opacity: 0.5";
const STYLE_LOOKUP_SET = ["color", "left", "opacity"];
const STYLE_LOOKUP_UNSET = ["zIndex", "marginTop", "backgroundColor"];
const EVENTS_ITEMS = 200;
const DATASET_ITEMS = 1000;
const LABEL_PAIRS = 64;

function sharedHandler() {}

function cleanupRoot(stage, root) {
  if (root.parentNode === stage) stage.removeChild(root);
  sweepDetachedWrappers();
}

/** Registers DOM shim workloads over one shared DomHandle.
 * @returns {void} */
export function registerShimCases({ run, create, check }) {
  let shared = null;
  function initShim() {
    shared ??= (() => {
      const doc = create("<!doctype html><div id='stage'></div>");
      const built = buildDocument(doc, {
        pageUrl: "https://example.test/",
        initialCookieString: "",
      });
      const stage = built.document.getElementById("stage");
      return { doc, document: built.document, stage, Event: built.Event };
    })();
    return shared;
  }

  function setupRoot(tag, attach) {
    const { document, stage, Event } = initShim();
    const root = document.createElement(tag);
    stage.appendChild(root);
    const state = { document, stage, root, calls: 0, Event };
    attach?.(state);
    return state;
  }

  run(
    "shim.append-rows",
    (state) => {
      for (let i = 0; i < APPEND_ROWS; i++) {
        state.root.appendChild(state.document.createElement("li"));
      }
      state.calls += 1;
      return state.root.childElementCount;
    },
    {
      setup() {
        const state = setupRoot("ul");
        state.list = state.root;
        return state;
      },
      verify(state) {
        check(
          state.list.childElementCount === state.calls * APPEND_ROWS,
          "shim.append-rows: wrong child count",
        );
        cleanupRoot(state.stage, state.root);
      },
      timing: { batch: 1 },
      batch: 1,
    },
  );

  run(
    "shim.attributes",
    (state) => {
      const phase = state.calls++ & 1;
      const title = phase ? "alpha" : "beta";
      const id = phase ? "1" : "2";
      let checksum = 0;
      for (const el of state.elements) {
        el.setAttribute("title", title);
        el.setAttribute("data-id", id);
        if (el.hasAttribute("aria-label")) checksum += 1;
        checksum += el.getAttribute("title").length;
        checksum += el.getAttribute("data-id").length;
        if (el.getAttribute("data-missing") === null) checksum += 1;
      }
      state.checksum = checksum;
      return checksum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("data-id", "0");
            el.setAttribute("title", "row-0");
            el.setAttribute("aria-label", "item-0");
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        const phase = (state.calls - 1) & 1;
        const first = state.elements[0];
        check(first.getAttribute("title") === (phase ? "alpha" : "beta"), "shim.attributes: title");
        check(first.getAttribute("data-id") === (phase ? "1" : "2"), "shim.attributes: data-id");
        check(first.getAttribute("aria-label") === "item-0", "shim.attributes: aria-label");
        const expected = ITEMS * (3 + (phase ? 5 : 4));
        check(state.checksum === expected, "shim.attributes: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  run(
    "shim.style",
    (state) => {
      const phase = state.calls++ & 1;
      let sum = 0;
      for (const el of state.elements) {
        const s = el.style;
        s.color = phase ? "blue" : "red";
        s.width = phase ? "120px" : "100px";
        s.setProperty("--k", phase ? "1" : "2");
        sum += s.color.length + s.width.length + s.getPropertyValue("--k").length + s.height.length;
      }
      state.sum = sum;
      return sum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("style", "color: red; width: 100px; height: 20px");
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        const phase = (state.calls - 1) & 1;
        const style = state.elements[0].style;
        check(style.color === (phase ? "blue" : "red"), "shim.style: color");
        check(style.width === (phase ? "120px" : "100px"), "shim.style: width");
        check(style.getPropertyValue("--k") === (phase ? "1" : "2"), "shim.style: --k");
        check(state.sum > 0, "shim.style: empty sum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  run(
    "shim.style-read",
    (state) => {
      let sum = 0;
      for (let frame = 0; frame < STYLE_READ_FRAMES; frame++) {
        for (const el of state.elements) {
          const s = el.style;
          sum += s.color.length + s.width.length + s.height.length;
        }
      }
      state.sum = sum;
      return sum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < STYLE_READ_ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("style", "color: red; width: 100px; height: 20px");
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        const style = state.elements[0].style;
        check(style.color === "red", "shim.style-read: color");
        check(style.width === "100px", "shim.style-read: width");
        check(style.height === "20px", "shim.style-read: height");
        check(state.sum === STYLE_READ_ITEMS * STYLE_READ_FRAMES * 12, "shim.style-read: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  run(
    "shim.style-lookup",
    (state) => {
      let sum = 0;
      for (const el of state.elements) {
        const s = el.style;
        for (const name of STYLE_LOOKUP_SET) {
          if (name in s) sum += 1;
          const desc = Object.getOwnPropertyDescriptor(s, name);
          if (desc) sum += desc.value.length;
        }
        for (const name of STYLE_LOOKUP_UNSET) {
          if (name in s) sum += 1;
          if (Object.getOwnPropertyDescriptor(s, name) === undefined) sum += 1;
        }
        if (!("notAProp" in s)) sum += 1;
        if (Object.getOwnPropertyDescriptor(s, "notAProp") === undefined) sum += 1;
      }
      state.sum = sum;
      return sum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("style", STYLE_LOOKUP_DECLS);
            state.root.appendChild(el);
            state.elements.push(el);
          }
          check(state.elements[0].style.length === 8, "shim.style-lookup: setup declarations");
        });
      },
      verify(state) {
        const style = state.elements[0].style;
        check(style.length === 8, "shim.style-lookup: declarations");
        check(
          Object.getOwnPropertyDescriptor(style, "opacity")?.value === "0.5",
          "shim.style-lookup: set",
        );
        check(
          Object.getOwnPropertyDescriptor(style, "zIndex") === undefined,
          "shim.style-lookup: unset",
        );
        check("zIndex" in style && !("notAProp" in style), "shim.style-lookup: has");
        check(state.sum === ITEMS * 20, "shim.style-lookup: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  run(
    "shim.class-list",
    (state) => {
      const phase = state.calls++ & 1;
      let checksum = 0;
      for (const el of state.elements) {
        const cl = el.classList;
        cl.toggle("active");
        cl.add(phase ? "a" : "b");
        cl.remove(phase ? "b" : "a");
        checksum += (cl.contains("active") ? 1 : 0) + (cl.contains("item") ? 1 : 0) + cl.length;
      }
      state.checksum = checksum;
      return checksum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < ITEMS; i++) {
            const el = state.document.createElement("div");
            el.className = "item row";
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        const active = state.calls % 2 === 1;
        const phase = (state.calls - 1) & 1;
        const cl = state.elements[0].classList;
        check(cl.contains("active") === active, "shim.class-list: active");
        check(cl.contains("item"), "shim.class-list: item");
        check(cl.contains(phase ? "a" : "b"), "shim.class-list: toggled");
        check(cl.length === (active ? 4 : 3), "shim.class-list: length");
        check(state.checksum === ITEMS * (active ? 6 : 4), "shim.class-list: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  run(
    "shim.dataset",
    (state) => {
      const value = state.calls++ & 1 ? "alpha" : "beta";
      let sum = 0;
      for (const el of state.elements) {
        el.setAttribute("title", value);
        sum += el.dataset.x.length;
        sum += Object.keys(el.dataset).length;
      }
      state.sum = sum;
      return sum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          for (let i = 0; i < DATASET_ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("data-x", "1");
            el.setAttribute("data-y-z", "2");
            el.setAttribute("data-a", "3");
            el.setAttribute("data-b", "4");
            el.setAttribute("data-c", "5");
            el.setAttribute("title", "0");
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        const expected = (state.calls - 1) & 1 ? "alpha" : "beta";
        const first = state.elements[0];
        check(first.getAttribute("title") === expected, "shim.dataset: title");
        check(first.dataset.x === "1", "shim.dataset: data-x");
        check(Object.keys(first.dataset).length === 5, "shim.dataset: keys");
        check(state.sum === DATASET_ITEMS * 6, "shim.dataset: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 1,
    },
  );

  run(
    "shim.labels",
    (state) => {
      const value = state.calls++ & 1 ? "alpha" : "beta";
      let sum = 0;
      for (const input of state.inputs) {
        input.setAttribute("title", value);
        sum += input.labels.length;
      }
      state.sum = sum;
      return sum;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.inputs = [];
          for (let i = 0; i < LABEL_PAIRS; i++) {
            const id = `lbl-${i}`;
            const label = state.document.createElement("label");
            label.htmlFor = id;
            const input = state.document.createElement("input");
            input.id = id;
            input.setAttribute("title", "0");
            state.root.appendChild(label);
            state.root.appendChild(input);
            state.inputs.push(input);
          }
          for (const input of state.inputs) {
            check(input.labels.length === 1, "shim.labels: setup length");
          }
        });
      },
      verify(state) {
        const expected = (state.calls - 1) & 1 ? "alpha" : "beta";
        const first = state.inputs[0];
        check(first.getAttribute("title") === expected, "shim.labels: title");
        check(first.labels.length === 1, "shim.labels: length");
        check(state.sum === LABEL_PAIRS, "shim.labels: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 1,
    },
  );

  run(
    "shim.events",
    (state) => {
      state.calls += 1;
      for (const el of state.elements) {
        el.addEventListener("click", state.listener);
        el.onclick = state.onclick;
      }
      for (const el of state.elements) el.dispatchEvent(state.event);
      const clicks = state.clicks;
      for (const el of state.elements) {
        el.removeEventListener("click", state.listener);
        el.onclick = null;
      }
      state.sum = clicks;
      return clicks;
    },
    {
      setup() {
        return setupRoot("div", (state) => {
          state.elements = [];
          state.clicks = 0;
          state.listener = () => {
            state.clicks += 1;
          };
          state.onclick = () => {
            state.clicks += 1;
          };
          state.event = new state.Event("click");
          for (let i = 0; i < EVENTS_ITEMS; i++) {
            const el = state.document.createElement("div");
            state.root.appendChild(el);
            state.elements.push(el);
          }
        });
      },
      verify(state) {
        check(state.clicks === state.calls * EVENTS_ITEMS * 2, "shim.events: click count");
        check(state.sum === state.clicks, "shim.events: checksum");
        cleanupRoot(state.stage, state.root);
      },
      batch: 4,
    },
  );

  for (const [name, tag, childTag, checksumPerItem, attach] of [
    ["shim.by-class", "div", "div", 3, "class"],
    ["shim.children", "ul", "li", 2, "children"],
    ["shim.options", "select", "option", 6, "options"],
  ]) {
    run(
      name,
      (state) => {
        const value = String(state.calls++);
        let sum = 0;
        for (let i = 0; i < state.list.length; i++) {
          const el = state.list[i];
          el.setAttribute("data-v", value);
          sum += el.tagName.length;
        }
        state.checksum = sum;
        return sum;
      },
      {
        setup() {
          const state = setupRoot(tag, (state) => {
            for (let i = 0; i < ITEMS; i++) {
              const el = state.document.createElement(childTag);
              if (attach === "class") {
                el.className = "row";
                state.root.appendChild(el);
                if (i % 4 === 3) state.root.appendChild(state.document.createElement("span"));
              } else {
                if (attach === "options") el.value = String(i);
                state.root.appendChild(el);
              }
            }
          });
          if (attach === "class") state.list = state.root.getElementsByClassName("row");
          else if (attach === "children") state.list = state.root.children;
          else state.list = state.root.options;
          check(state.list.length === ITEMS, `${name}: setup length`);
          return state;
        },
        verify(state) {
          const expected = String(state.calls - 1);
          check(state.list.length === ITEMS, `${name}: length`);
          check(state.list[0].getAttribute("data-v") === expected, `${name}: value`);
          check(state.checksum === ITEMS * checksumPerItem, `${name}: checksum`);
          cleanupRoot(state.stage, state.root);
        },
        batch: attach === "children" ? 4 : 2,
      },
    );
  }

  run(
    "shim.bytes",
    (state) => {
      let sum = 0;
      for (let i = 0; i < BYTES_BATCH; i++) {
        const el = state.document.createElement("div");
        el.setAttribute("data-a", "1");
        el.setAttribute("title", "t");
        el.setAttribute("class", "a");
        el.setAttribute("style", "color: red");
        el.appendChild(state.document.createElement("span"));
        state.root.appendChild(el);
        sum += el.attributes.length;
        sum += el.classList.contains("a") ? 1 : 0;
        sum += el.children.length;
        sum += el.childNodes.length;
        sum += el.dataset.a.length;
        sum += el.style.color.length;
        el.style.color = "blue";
        el.onclick = sharedHandler;
        el.addEventListener("click", sharedHandler);
      }
      state.calls += 1;
      return sum;
    },
    {
      setup() {
        return setupRoot("div");
      },
      verify(state) {
        check(
          state.root.childElementCount === state.calls * BYTES_BATCH,
          "shim.bytes: wrong child count",
        );
        cleanupRoot(state.stage, state.root);
      },
      timing: { batch: 1 },
      batch: 1,
    },
  );
}
