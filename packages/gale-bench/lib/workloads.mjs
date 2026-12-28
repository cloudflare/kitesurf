// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What the benchmark runs. Each workload has the visit that Gale learns from and a different one
// that is measured. A held-out workload only checks results: never tune anything on it.

import fs from "node:fs";

import { read, root } from "./files.mjs";

const app = (name) => ({
  url: `http://apps/${name}.html`,
  files: () => ({
    [`/${name}.html`]:
      name === "todomvc"
        ? read("dist/apps/todomvc.html")
        : `<!doctype html><title>${name}</title><body><script src="/${name}.js"></script></body>`,
    [`/${name}.js`]: read(`dist/apps/${name}.js`),
    ...(name === "todomvc" && { "/todomvc.css": read("dist/apps/todomvc.css") }),
  }),
});

const library = (name, heldOut = false) => ({
  name,
  kind: "library",
  heldOut,
  ...app(name),
  visits: {
    learn: [["run", "__bench.run(1)"]],
    run: [
      ["run", "__bench.run(2)"],
      ["again", "__bench.run(2)"],
    ],
  },
});

/** One Octane test: the best case for Gale, with nearly all of its time in the scripts. */
const octane = (name, { learn, run, heldOut = false }) => ({
  name,
  kind: "octane",
  heldOut,
  ...app(name),
  visits: {
    learn: [["run", `__bench.run(${learn})`]],
    run: [
      ["run", `__bench.run(${run})`],
      ["again", `__bench.run(${run})`],
    ],
  },
});

const todo = (name, steps) => ({
  name,
  kind: "app",
  ...app("todomvc"),
  visits: {
    learn: [["words", "__bench.words('Pay bill number')"], ...steps],
    run: steps,
  },
});

// A page saved by `record.mjs`. The visit that Gale learns from does `learnClicks`. Requests that
// match `without` fail, and `ready` has expressions that tell when parts of the page can be used:
// `usable` is what the tables show.
const site = (name, { clicks, learnClicks = clicks, heldOut = false, without = null, ready }) => ({
  name,
  kind: "site",
  heldOut,
  recording: name,
  without,
  ready,
  visits: { learn: learnClicks, run: clicks },
});

const click = (selector) => {
  const find = `document.querySelector(${JSON.stringify(selector)})`;
  return `(function(){ var e = ${find}; if (!e) return "absent"; e.click(); return "clicked" })()`;
};
const hydrated = (element) => `(function(){ var e = ${element};
  return !!e && Object.keys(e).some(function(k){ return k.indexOf("__reactProps") === 0 }) })()`;
const link = (path) => click(`a[href="${path}"]`);

export const workloads = [
  todo("todomvc-add", [
    ["empty", "__bench.empty()"],
    ["add", "__bench.add(1000)"],
  ]),
  todo("todomvc-list", [
    ["full", "__bench.full(1000)"],
    ["toggle", "__bench.toggle()"],
    ["clear", "__bench.clear()"],
  ]),
  library("marked"),
  library("lodash"),
  library("d3"),
  library("handlebars", true),
  octane("navier-stokes", { learn: 1, run: 4 }),
  octane("richards", { learn: 4, run: 16 }),
  octane("deltablue", { learn: 2, run: 8 }),
  octane("box2d", { learn: 1, run: 2, heldOut: true }),
  site("react-learn", {
    without: /googletagmanager/,
    // React has hydrated the button, so a click on it does something. The editor comes last.
    ready: {
      "first button": hydrated(`document.querySelectorAll("button")[0]`),
      usable: hydrated(`document.querySelector("button.sandpack-expand")`),
    },
    clicks: [
      ["menu", click('button[aria-label="Menu"]')],
      ["editor", click("button.sandpack-expand")],
    ],
  }),
  // AngularJS 1. Every link opens another page of the documentation in place.
  site("angular-docs", {
    // The list of links is there, which AngularJS makes.
    ready: {
      usable: `document.querySelector('a[href="api/ng/function/angular.forEach"]') !== null`,
    },
    learnClicks: [["open", link("api/ng/function/angular.copy")]],
    clicks: [
      ["open", link("api/ng/function/angular.forEach")],
      ["other", link("api/ng/directive")],
    ],
  }),
  // Vue 2 and Element UI. The page answers its own requests.
  site("vue-admin", {
    ready: { usable: `document.querySelector("button.el-button--primary") !== null` },
    learnClicks: [
      ["login", click("button.el-button--primary")],
      ["open", link("#/documentation/index")],
    ],
    clicks: [
      ["login", click("button.el-button--primary")],
      ["open", link("#/icon/index")],
    ],
  }),
  // jQuery and Bootstrap on a page that works without scripts.
  site("kubernetes", {
    learnClicks: [["menu", click("a.dropdown-toggle")]],
    clicks: [
      ["burger", click("#hamburger")],
      ["menu", click("a.dropdown-toggle")],
      ["section", click("#m-docs-setup-check")],
    ],
  }),
  // MediaWiki with jQuery.
  site("wikipedia", {
    heldOut: true,
    learnClicks: [["menu", click("#vector-main-menu-dropdown-checkbox")]],
    clicks: [
      ["tools", click("#vector-page-tools-dropdown-checkbox")],
      ["contents", click("button.vector-toc-toggle")],
    ],
  }),
];

const RECORDINGS = `${root}rec/`;
const indexOf = (name) => JSON.parse(fs.readFileSync(`${RECORDINGS}${name}/index.json`, "utf8"));

/** @returns {any} */
export function find(name) {
  const workload = workloads.find((w) => w.name === name);
  if (workload) return workload;
  // A page that was just recorded: only its load.
  if (available({ recording: name })) return site(name, { clicks: [] });
  throw new Error(`unknown workload ${name}`);
}

/**
 * Whether the inputs are here: site recordings are made locally and not committed.
 * @returns {boolean}
 */
export const available = (workload) =>
  !workload.recording || fs.existsSync(`${RECORDINGS}${workload.recording}/index.json`);

/**
 * Answers the page's requests from memory. Everything that is not there fails.
 * @returns {{url: string, fetcher: Function, missing: string[]}}
 */
export function fetcherFor(workload) {
  const files = new Map();
  let { url: start } = workload;
  if (workload.recording) {
    const folder = `${RECORDINGS}${workload.recording}/`;
    const index = indexOf(workload.recording);
    start = index.url;
    for (const [key, { status, type, file }] of Object.entries(index.files)) {
      files.set(key, { status, type, text: () => fs.readFileSync(`${folder}f/${file}`, "utf8") });
    }
  } else {
    for (const [key, text] of Object.entries(workload.files())) {
      files.set(key, { status: 200, type: "", text: () => text });
    }
  }
  const { origin } = new URL(start);
  const missing = [];
  const fetcher = async (address) => {
    const url = new URL(address);
    const key = url.origin === origin ? url.pathname + url.search : url.href;
    const found = workload.without?.test(key) ? null : files.get(key);
    if (!found) {
      missing.push(key);
      throw new Error("not in the recording");
    }
    return {
      status: found.status,
      headers: [["content-type", found.type]],
      text: found.text(),
    };
  };
  return { url: start, fetcher, missing };
}
