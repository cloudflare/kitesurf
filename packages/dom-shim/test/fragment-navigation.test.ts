// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it, vi } from "vitest";
import { DocumentImpl } from "../src/document.js";
import { installWindow, location } from "../src/window.js";

const PAGE = "https://app.example/page";
const current = vi.hoisted(() => ({ url: "", changes: [] as Array<[string, string]> }));
vi.mock("../src/state.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/state.js")>()),
  getCurrentUrl: () => current.url,
  getDocumentUrl: () => current.url,
  setCurrentUrl: (url: string, kind: string) => {
    current.url = url;
    current.changes.push([url, kind]);
  },
}));

beforeEach(() => {
  current.url = PAGE;
  current.changes = [];
});

const NAVIGATIONS: Array<[string, () => void]> = [
  ["location.hash", () => (location.hash = "#a")],
  ["location.href", () => (location.href = "#a")],
  ["location.assign", () => location.assign(`${PAGE}#a`)],
  ["location.replace", () => location.replace(`${PAGE}#a`)],
];

it.each(NAVIGATIONS)("%s with a new fragment is a fragment navigation", (_name, navigate) => {
  navigate();
  expect(current.changes).toEqual([[`${PAGE}#a`, "hash"]]);
});

it("an empty fragment is a fragment navigation that leaves none", () => {
  current.url = `${PAGE}#a`;
  location.hash = "";
  expect(current.changes).toEqual([[PAGE, "hash"]]);
});

it("setting the fragment that pushState brought does not navigate", () => {
  const { history } = installWindow(new DocumentImpl()).windowObj;
  history.pushState(null, "", "#c");
  location.hash = "#c";
  expect(current.changes).toEqual([[`${PAGE}#c`, "pushState"]]);
});

it("pushState and replaceState are not fragment navigations, but traversal is", () => {
  const { history } = installWindow(new DocumentImpl()).windowObj;
  history.scrollRestoration = "manual";
  history.replaceState(null, "", "#a");
  history.pushState(null, "", "#b");
  history.pushState(null, "", "/other#c");
  current.changes = [];
  history.back();
  history.back();
  history.forward();
  expect(current.changes).toEqual([
    [`${PAGE}#b`, "historyApi"],
    [`${PAGE}#a`, "hash"],
    [`${PAGE}#b`, "hash"],
  ]);
});
