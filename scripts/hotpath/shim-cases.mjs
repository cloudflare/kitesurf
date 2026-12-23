// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { buildDocument, sweepDetachedWrappers } from "./dom-shim.js";

const APPEND_ROWS = 200;
const CLONE_ROWS = 200;
const FIRST_ACCESS_GROUPS = 200;
const FIRST_ACCESS_NODES = FIRST_ACCESS_GROUPS * 5;
const FIRST_ACCESS_HTML = Array.from(
  { length: FIRST_ACCESS_GROUPS },
  (_, i) => `<div class="row"><span>item ${i}</span><a href="#${i}">open ${i}</a></div>`,
).join("");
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
const HTML_NS = "http://www.w3.org/1999/xhtml";
const BY_ID_ITEMS = 1200;
const BY_NAME_ITEMS = 1200;
const BY_NAME_GROUPS = 12;
const BY_TAG_GROUPS = 200;
const BY_TAG_FIRST_ROOTS = 60;
const CLICK_ROWS = 200;
const CLICK_STRIDE = 10;
const QUERY_GROUPS = 200;
const QUERY_SELECTORS = [
  "#qsec-0 > span",
  "#qsec-100 > span",
  "#qsec-199 > em",
  ".a .b",
  "div.item",
  "a.item",
];
const SET_ATTR_ITEMS = 1000;
const SET_ATTR_STRIDE = 10;
const SET_TEXT_ITEMS = 1000;
const SET_TEXT_SLICE = 150;
const WALK_ROWS = 300;
const WALK_CELLS = 5;

function sharedHandler() {}

function cleanupRoot(stage, root) {
  if (root.parentNode === stage) stage.removeChild(root);
  sweepDetachedWrappers();
}

function makeRowTemplate(document) {
  const tr = document.createElement("tr");
  const td1 = document.createElement("td");
  td1.className = "col-md-1";
  td1.appendChild(document.createTextNode(" "));
  const td2 = document.createElement("td");
  td2.className = "col-md-4";
  const a2 = document.createElement("a");
  a2.appendChild(document.createTextNode(" "));
  td2.appendChild(a2);
  const td3 = document.createElement("td");
  td3.className = "col-md-1";
  const a3 = document.createElement("a");
  const span = document.createElement("span");
  span.className = "glyphicon glyphicon-remove";
  span.setAttribute("aria-hidden", "true");
  a3.appendChild(span);
  td3.appendChild(a3);
  const td4 = document.createElement("td");
  td4.className = "col-md-6";
  tr.appendChild(td1);
  tr.appendChild(td2);
  tr.appendChild(td3);
  tr.appendChild(td4);
  return tr;
}

function walkSubtree(root) {
  let count = 0;
  for (let child = root.firstChild; child !== null; child = child.nextSibling) {
    count += 1;
    if (child.nodeType === 1) count += walkSubtree(child);
  }
  return count;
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

  let active = null;
  function clearActive() {
    if (!active) return;
    const prev = active;
    active = null;
    cleanupRoot(prev.state.stage, prev.state.root);
  }

  function setupRoot(tag, attach) {
    clearActive();
    const { document, stage, Event } = initShim();
    const root = document.createElement(tag);
    stage.appendChild(root);
    const state = { document, stage, root, calls: 0, Event };
    attach?.(state);
    return state;
  }

  // Reuse large static trees across samples of one case to avoid setup GC noise; clear on switch.
  function reuseRoot(name, tag, attach, reset) {
    if (active?.name === name) {
      reset?.(active.state);
      return active.state;
    }
    const state = setupRoot(tag, attach);
    active = { name, state };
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
    "shim.clone-rows",
    (state) => {
      const base = state.calls * CLONE_ROWS;
      for (let i = 0; i < CLONE_ROWS; i++) {
        const id = base + i + 1;
        const tr = state.template.cloneNode(true);
        const td1 = tr.firstChild;
        const a2 = td1.nextSibling.firstChild;
        td1.firstChild.nodeValue = String(id);
        a2.firstChild.nodeValue = `row ${id}`;
        state.tbody.appendChild(tr);
      }
      state.calls += 1;
      return state.tbody.childElementCount;
    },
    {
      setup() {
        return setupRoot("table", (state) => {
          state.tbody = state.document.createElement("tbody");
          state.root.appendChild(state.tbody);
          state.template = makeRowTemplate(state.document);
        });
      },
      verify(state) {
        const count = state.calls * CLONE_ROWS;
        check(state.tbody.childElementCount === count, "shim.clone-rows: wrong row count");
        const last = state.tbody.lastChild;
        const td1 = last.firstChild;
        const a2 = td1.nextSibling.firstChild;
        check(td1.firstChild.nodeValue === String(count), "shim.clone-rows: id text");
        check(a2.firstChild.nodeValue === `row ${count}`, "shim.clone-rows: label text");
        const icon = td1.nextSibling.nextSibling.firstChild.firstChild;
        check(icon.getAttribute("aria-hidden") === "true", "shim.clone-rows: icon");
        cleanupRoot(state.stage, state.root);
      },
      timing: { batch: 1 },
      batch: 1,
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

  let firstAccessPrimed = false;
  function primeFirstAccess() {
    for (let i = 0; i < 5; i++) {
      const state = setupRoot("div");
      state.root.innerHTML = FIRST_ACCESS_HTML;
      check(walkSubtree(state.root) === FIRST_ACCESS_NODES, "shim.first-access: prime count");
      cleanupRoot(state.stage, state.root);
    }
  }

  // Warm up before timing: batch 1 with warmup 0 gives each sample fresh unwrapped parser nodes.
  run(
    "shim.first-access",
    (state) => {
      state.calls += 1;
      state.visited = walkSubtree(state.root);
      return state.visited;
    },
    {
      setup() {
        if (!firstAccessPrimed) {
          primeFirstAccess();
          firstAccessPrimed = true;
        }
        return setupRoot("div", (state) => {
          state.root.innerHTML = FIRST_ACCESS_HTML;
        });
      },
      verify(state) {
        check(state.calls === 1, "shim.first-access: reused setup");
        check(state.visited === FIRST_ACCESS_NODES, "shim.first-access: wrong node count");
        check(
          state.root.firstChild.firstChild.firstChild.nodeValue === "item 0",
          "shim.first-access: first text",
        );
        check(
          state.root.lastChild.lastChild.firstChild.nodeValue === `open ${FIRST_ACCESS_GROUPS - 1}`,
          "shim.first-access: last text",
        );
        cleanupRoot(state.stage, state.root);
      },
      timing: { batch: 1, warmup: 0 },
      batch: 1,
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
    "shim.by-id",
    (state) => {
      state.calls += 1;
      let sum = 0;
      for (let i = 0; i < state.hitIds.length; i++) {
        const hit = state.document.getElementById(state.hitIds[i]);
        if (hit) sum += hit.tagName.length;
        if (state.document.getElementById(state.missIds[i]) === null) sum += 1;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.by-id", "div", (state) => {
          state.hitIds = [];
          state.missIds = [];
          for (let i = 0; i < BY_ID_ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("id", `bid-${i}`);
            if (i === 0) state.first = el;
            state.root.appendChild(el);
            if (i % 2 === 0) {
              state.hitIds.push(`bid-${i}`);
              state.missIds.push(`bmiss-${i}`);
            }
          }
        });
      },
      verify(state) {
        check(state.checksum === (BY_ID_ITEMS / 2) * 4, "shim.by-id: checksum");
        check(state.document.getElementById("bid-0") === state.first, "shim.by-id: hit");
        check(state.document.getElementById("bmiss-0") === null, "shim.by-id: miss");
      },
      batch: 4,
    },
  );

  run(
    "shim.by-name",
    (state) => {
      const start = (state.calls++ & 1) * (BY_NAME_GROUPS / 2);
      let sum = 0;
      for (let k = start; k < start + BY_NAME_GROUPS / 2; k++) {
        const list = state.document.getElementsByName(state.hitNames[k]);
        const len = list.length;
        sum += len + list[0].tagName.length + list[len - 1].tagName.length;
      }
      for (let k = 0; k < 2; k++) {
        if (state.document.getElementsByName(state.missNames[k]).length === 0) sum += 1;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.by-name", "form", (state) => {
          state.hitNames = [];
          for (let k = 0; k < BY_NAME_GROUPS; k++) state.hitNames.push(`fld-${k}`);
          state.missNames = ["absent-0", "absent-1"];
          for (let i = 0; i < BY_NAME_ITEMS; i++) {
            const inp = state.document.createElement("input");
            inp.setAttribute("name", `fld-${i % BY_NAME_GROUPS}`);
            state.root.appendChild(inp);
          }
        });
      },
      verify(state) {
        const perGroup = BY_NAME_ITEMS / BY_NAME_GROUPS;
        const expected = (BY_NAME_GROUPS / 2) * (perGroup + 10) + 2;
        check(state.checksum === expected, "shim.by-name: checksum");
        check(state.document.getElementsByName("fld-0").length === perGroup, "shim.by-name: hit");
        check(state.document.getElementsByName("absent-0").length === 0, "shim.by-name: miss");
      },
      batch: 2,
    },
  );

  run(
    "shim.by-tag",
    (state) => {
      state.calls += 1;
      let sum = 0;
      for (const tag of ["div", "SPAN", "div"]) {
        const list = state.root.getElementsByTagName(tag);
        const len = list.length;
        sum +=
          len +
          list[0].tagName.length +
          list[len >> 1].tagName.length +
          list[len - 1].tagName.length;
      }
      for (const tag of ["a", "p", "a"]) {
        const list = state.root.getElementsByTagNameNS(HTML_NS, tag);
        const len = list.length;
        sum +=
          len +
          list[0].tagName.length +
          list[len >> 1].tagName.length +
          list[len - 1].tagName.length;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.by-tag", "div", (state) => {
          for (let i = 0; i < BY_TAG_GROUPS; i++) {
            const sec = state.document.createElement("section");
            sec.appendChild(state.document.createElement("div"));
            sec.appendChild(state.document.createElement("span"));
            sec.appendChild(state.document.createElement("a"));
            sec.appendChild(state.document.createElement("p"));
            state.root.appendChild(sec);
          }
        });
      },
      verify(state) {
        const expected = 6 * BY_TAG_GROUPS + 39;
        check(state.checksum === expected, "shim.by-tag: checksum");
        check(state.root.getElementsByTagName("SPAN").length === BY_TAG_GROUPS, "shim.by-tag: tag");
        check(
          state.root.getElementsByTagNameNS(HTML_NS, "a").length === BY_TAG_GROUPS,
          "shim.by-tag: ns",
        );
      },
      batch: 2,
    },
  );

  run(
    "shim.by-tag-first",
    (state) => {
      state.calls += 1;
      let sum = 0;
      for (let k = 0; k < 2; k++) {
        if (state.probe.parentNode === state.root) state.root.removeChild(state.probe);
        else state.root.appendChild(state.probe);
        const list = state.root.getElementsByTagName("span");
        const len = list.length;
        sum += len + list[0].tagName.length + list[len - 1].tagName.length;
      }
      for (const r of state.smallRoots) {
        const list = r.getElementsByTagName("span");
        sum += list.length + list[0].tagName.length;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.by-tag-first", "div", (state) => {
          state.smallRoots = [];
          for (let i = 0; i < BY_TAG_FIRST_ROOTS; i++) {
            const art = state.document.createElement("article");
            for (let g = 0; g < 4; g++) {
              art.appendChild(state.document.createElement("div"));
              art.appendChild(state.document.createElement("span"));
              art.appendChild(state.document.createElement("a"));
              art.appendChild(state.document.createElement("p"));
            }
            state.root.appendChild(art);
            state.smallRoots.push(art);
          }
          state.probe = state.document.createElement("span");
        });
      },
      verify(state) {
        const spans = BY_TAG_FIRST_ROOTS * 4;
        const expected = spans + 1 + 8 + (spans + 8) + BY_TAG_FIRST_ROOTS * 8;
        check(state.checksum === expected, "shim.by-tag-first: checksum");
        check(state.probe.parentNode === null, "shim.by-tag-first: probe detached");
      },
      batch: 2,
    },
  );

  run(
    "shim.click",
    (state) => {
      state.calls += 1;
      for (let i = 0; i < state.targets.length; i += CLICK_STRIDE) {
        const cell = state.targets[i];
        cell.click();
        cell.dispatchEvent(new state.Event("ping", { bubbles: true }));
      }
      state.checksum = state.clicks + state.pings;
      return state.checksum;
    },
    {
      setup() {
        return reuseRoot(
          "shim.click",
          "table",
          (state) => {
            const tbody = state.document.createElement("tbody");
            state.root.appendChild(tbody);
            state.targets = [];
            state.clicks = 0;
            state.pings = 0;
            tbody.addEventListener("click", () => {
              state.clicks += 1;
            });
            tbody.addEventListener("ping", () => {
              state.pings += 1;
            });
            for (let i = 0; i < CLICK_ROWS; i++) {
              const tr = state.document.createElement("tr");
              const td1 = state.document.createElement("td");
              const wrap = state.document.createElement("div");
              const sp = state.document.createElement("span");
              const btn = state.document.createElement("button");
              sp.appendChild(btn);
              wrap.appendChild(sp);
              td1.appendChild(wrap);
              tr.appendChild(td1);
              tr.appendChild(state.document.createElement("td"));
              tbody.appendChild(tr);
              state.targets.push(btn);
            }
          },
          (state) => {
            state.calls = 0;
            state.clicks = 0;
            state.pings = 0;
          },
        );
      },
      verify(state) {
        const perCall = CLICK_ROWS / CLICK_STRIDE;
        check(state.clicks === state.calls * perCall, "shim.click: click count");
        check(state.pings === state.calls * perCall, "shim.click: ping count");
        check(state.checksum === state.clicks + state.pings, "shim.click: checksum");
      },
      batch: 2,
    },
  );

  run(
    "shim.query",
    (state) => {
      state.calls += 1;
      let sum = 0;
      for (const sel of QUERY_SELECTORS) {
        const one = state.root.querySelector(sel);
        if (one) sum += one.tagName.length;
        const all = state.root.querySelectorAll(sel);
        sum += all.length + all[0].tagName.length;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.query", "div", (state) => {
          for (let i = 0; i < QUERY_GROUPS; i++) {
            const sec = state.document.createElement("section");
            sec.setAttribute("id", `qsec-${i}`);
            sec.className = "a";
            const sp = state.document.createElement("span");
            sp.className = "b";
            const dv = state.document.createElement("div");
            dv.className = "item";
            const p = state.document.createElement("p");
            p.className = "b";
            const a = state.document.createElement("a");
            a.className = "item";
            const em = state.document.createElement("em");
            sec.appendChild(sp);
            sec.appendChild(dv);
            sec.appendChild(p);
            sec.appendChild(a);
            sec.appendChild(em);
            state.root.appendChild(sec);
          }
        });
      },
      verify(state) {
        const expected = 23 + (QUERY_GROUPS * 2 + 8) + (QUERY_GROUPS + 6) + (QUERY_GROUPS + 2);
        check(state.checksum === expected, "shim.query: checksum");
        check(
          state.root.querySelectorAll(".a .b").length === QUERY_GROUPS * 2,
          "shim.query: class",
        );
        check(state.root.querySelector("#qsec-199 > em")?.tagName === "EM", "shim.query: id");
      },
      batch: 2,
    },
  );

  run(
    "shim.set-attribute",
    (state) => {
      const phase = state.calls++ & 1;
      const title = phase ? "alpha" : "beta";
      const dataX = phase ? "1" : "2";
      const cls = phase ? "box on" : "box off";
      let sum = 0;
      for (const entry of state.touched) {
        const el = entry.el;
        if (entry.unchanged) {
          el.setAttribute("title", "keep");
          el.setAttribute("data-x", "0");
          el.setAttribute("class", "box");
          el.setAttribute("id", entry.idSame);
          sum += 1;
        } else {
          el.setAttribute("title", title);
          el.setAttribute("data-x", dataX);
          el.setAttribute("class", cls);
          el.setAttribute("id", phase ? entry.idA : entry.idB);
          sum += 2;
        }
      }
      sum +=
        state.elements[0].getAttribute("title").length +
        state.elements[SET_ATTR_STRIDE].getAttribute("title").length;
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.set-attribute", "div", (state) => {
          state.elements = [];
          state.touched = [];
          for (let i = 0; i < SET_ATTR_ITEMS; i++) {
            const el = state.document.createElement("div");
            el.setAttribute("title", "keep");
            el.setAttribute("data-x", "0");
            el.setAttribute("class", "box");
            el.setAttribute("id", `sa-${i}`);
            state.root.appendChild(el);
            state.elements.push(el);
          }
          for (let i = 0; i < SET_ATTR_ITEMS; i += SET_ATTR_STRIDE) {
            state.touched.push({
              el: state.elements[i],
              unchanged: ((i / SET_ATTR_STRIDE) & 1) === 0,
              idSame: `sa-${i}`,
              idA: `sa-${i}-a`,
              idB: `sa-${i}-b`,
            });
          }
        });
      },
      verify(state) {
        const phase = (state.calls - 1) & 1;
        const same = state.elements[0];
        const changed = state.elements[SET_ATTR_STRIDE];
        check(same.getAttribute("title") === "keep", "shim.set-attribute: unchanged title");
        check(same.getAttribute("data-x") === "0", "shim.set-attribute: unchanged data-x");
        check(same.getAttribute("class") === "box", "shim.set-attribute: unchanged class");
        check(same.getAttribute("id") === "sa-0", "shim.set-attribute: unchanged id");
        check(
          changed.getAttribute("title") === (phase ? "alpha" : "beta"),
          "shim.set-attribute: title",
        );
        check(changed.getAttribute("data-x") === (phase ? "1" : "2"), "shim.set-attribute: data-x");
        check(
          changed.getAttribute("class") === (phase ? "box on" : "box off"),
          "shim.set-attribute: class",
        );
        check(
          changed.getAttribute("id") === `sa-${SET_ATTR_STRIDE}-${phase ? "a" : "b"}`,
          "shim.set-attribute: id",
        );
        const touched = SET_ATTR_ITEMS / SET_ATTR_STRIDE;
        const expected = (touched / 2) * 3 + 4 + (phase ? 5 : 4);
        check(state.checksum === expected, "shim.set-attribute: checksum");
      },
      batch: 2,
    },
  );

  run(
    "shim.set-text",
    (state) => {
      const phase = state.calls++ & 1;
      const a = phase ? "alpha" : "beta";
      const b = phase ? "gamma" : "delta";
      let sum = 0;
      for (let i = 0; i < SET_TEXT_SLICE; i++) {
        state.texts[i].nodeValue = a;
        sum += a.length;
      }
      for (let i = SET_TEXT_SLICE; i < SET_TEXT_SLICE * 2; i++) {
        state.texts[i].data = b;
        sum += b.length;
      }
      for (let i = SET_TEXT_SLICE * 2; i < SET_TEXT_SLICE * 3; i++) {
        state.texts[i].textContent = a;
        sum += a.length;
      }
      let created = null;
      for (let i = 0; i < SET_TEXT_SLICE; i++) {
        created = state.document.createTextNode(b);
        sum += created.data.length;
      }
      sum +=
        state.texts[0].nodeValue.length +
        state.texts[SET_TEXT_SLICE].data.length +
        state.texts[SET_TEXT_SLICE * 2].textContent.length;
      state.lastCreated = created;
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.set-text", "div", (state) => {
          state.texts = [];
          for (let i = 0; i < SET_TEXT_ITEMS; i++) {
            const el = state.document.createElement("span");
            const text = state.document.createTextNode("init");
            el.appendChild(text);
            state.root.appendChild(el);
            state.texts.push(text);
          }
        });
      },
      verify(state) {
        const phase = (state.calls - 1) & 1;
        const a = phase ? "alpha" : "beta";
        const b = phase ? "gamma" : "delta";
        check(state.texts[0].nodeValue === a, "shim.set-text: nodeValue");
        check(state.texts[SET_TEXT_SLICE].data === b, "shim.set-text: data");
        check(state.texts[SET_TEXT_SLICE * 2].textContent === a, "shim.set-text: textContent");
        check(state.lastCreated.data === b, "shim.set-text: createTextNode");
        const expected = SET_TEXT_SLICE * 2 * (a.length + b.length) + 2 * a.length + b.length;
        check(state.checksum === expected, "shim.set-text: checksum");
        sweepDetachedWrappers();
      },
      timing: { batch: 1 },
      batch: 1,
    },
  );

  run(
    "shim.walk",
    (state) => {
      state.calls += 1;
      let sum = 0;
      for (let row = state.tbody.firstChild; row !== null; row = row.nextSibling) {
        sum += 1;
        let last = null;
        for (let cell = row.firstChild; cell !== null; cell = cell.nextSibling) {
          if (cell.parentNode === row) sum += 1;
          last = cell;
        }
        for (let cell = last; cell !== null; cell = cell.previousSibling) {
          sum += 1;
        }
      }
      for (let row = state.tbody.lastChild; row !== null; row = row.previousSibling) {
        if (row.parentNode === state.tbody) sum += 1;
      }
      state.checksum = sum;
      return sum;
    },
    {
      setup() {
        return reuseRoot("shim.walk", "table", (state) => {
          const tbody = state.document.createElement("tbody");
          state.root.appendChild(tbody);
          state.tbody = tbody;
          for (let i = 0; i < WALK_ROWS; i++) {
            const tr = state.document.createElement("tr");
            for (let c = 0; c < WALK_CELLS; c++) {
              tr.appendChild(state.document.createElement("td"));
            }
            tbody.appendChild(tr);
          }
        });
      },
      verify(state) {
        check(state.checksum === WALK_ROWS * (2 + 2 * WALK_CELLS), "shim.walk: checksum");
      },
      batch: 4,
    },
  );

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
