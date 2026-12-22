// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type { HistoryEntryRecord } from "@kitesurf/jsrpc-types/shared";
import { recordDocumentEntry, recordNavigationHistory } from "../src/cdp/page.ts";
import { documentHistory, keepHistoryEntries } from "../src/cdp/session-history.ts";
import type { TargetState } from "../src/cdp/types.ts";

const A = "https://a.test/";
const B = "https://b.test/";
const MIB = 1024 * 1024;

function openTab(url: string): TargetState {
  const target = {
    title: "",
    navigationHistory: [] as TargetState["navigationHistory"],
    navigationHistoryIndex: 0,
    navigationHistoryScroll: new Map(),
    nextNavigationHistoryId: 1,
  } as TargetState;
  recordNavigationHistory(target, url, "typed");
  return target;
}

const record = (url: string, state: string | null): HistoryEntryRecord => ({
  url,
  state,
  scrollX: 0,
  scrollY: 5,
  scrollRestoration: "manual",
});

function save(target: TargetState, entries: HistoryEntryRecord[], index = entries.length - 1) {
  const current = target.navigationHistory[target.navigationHistoryIndex]!;
  keepHistoryEntries(target, current, { entries, index });
}

function load(target: TargetState, id: number, url: string): void {
  target.pendingHistoryEntry = id;
  recordNavigationHistory(target, url, "back_forward");
}

const states = (target: TargetState, url: string) =>
  documentHistory(target, url)?.entries.map((entry) => [entry.url, entry.state]);

describe("the history a document gets", () => {
  it("has its own entries as they were left, and counts the others", () => {
    const target = openTab(A);
    recordDocumentEntry(target, `${A}#x`);
    save(target, [record(A, "one"), record(`${A}#x`, "two")]);
    recordNavigationHistory(target, B, "link");
    expect(documentHistory(target, B)).toEqual({
      before: 2,
      after: 0,
      index: 0,
      entries: [{ url: B, state: null, scrollX: 0, scrollY: 0, scrollRestoration: "auto" }],
    });

    load(target, 1, A);
    expect(documentHistory(target, A)).toEqual({
      before: 0,
      after: 1,
      index: 0,
      entries: [record(A, "one"), record(`${A}#x`, "two")],
    });
  });

  it("leaves out another document of the same URL", () => {
    const target = openTab(A);
    save(target, [record(A, "one")]);
    recordNavigationHistory(target, A, "typed");
    expect(states(target, A)).toEqual([[A, null]]);
  });

  it.each(["reload", "back_forward"])("is empty when a %s ends at another URL", (transition) => {
    const target = openTab(A);
    recordDocumentEntry(target, `${A}account`);
    save(target, [record(A, "one"), record(`${A}account`, "secret")]);
    target.pendingHistoryEntry = 2;
    recordNavigationHistory(target, B, transition);
    expect(states(target, B)).toEqual([[B, null]]);
    expect(target.navigationHistory.map((entry) => entry.url)).toEqual([A, B]);
    load(target, 1, A);
    expect(states(target, A)).toEqual([[A, "one"]]);
  });

  it("is none for a document that is not the current entry's", () => {
    expect(documentHistory(openTab(A), B)).toBe(undefined);
  });
});

describe("what a page may leave in the history", () => {
  it("reaches only its own entries, whatever it answers", () => {
    const target = openTab(B);
    save(target, [record(B, "b's own")]);
    recordNavigationHistory(target, A, "link");
    save(target, [record(B, "forged"), record(A, "a's own"), record(B, "forged")], 1);
    expect(states(target, A)).toEqual([[A, "a's own"]]);
    load(target, 1, B);
    expect(states(target, B)).toEqual([[B, "b's own"]]);
  });

  it("is dropped when it arrives after another document's commit", () => {
    const target = openTab(A);
    const from = target.navigationHistory[0]!;
    recordNavigationHistory(target, B, "link");
    keepHistoryEntries(target, from, { entries: [record(B, "forged")], index: 0 });
    expect(states(target, B)).toEqual([[B, null]]);
  });

  it("keeps the newest states of a tab within the limit", () => {
    const target = openTab(A);
    save(target, [record(A, "x".repeat(2 * MIB))]);
    recordNavigationHistory(target, B, "link");
    recordDocumentEntry(target, `${B}#x`);
    const large = "y".repeat(1.5 * MIB);
    save(target, [record(B, large), record(`${B}#x`, large)]);
    expect(states(target, B)?.map(([, state]) => state?.length ?? 0)).toEqual([0, 1.5 * MIB]);
  });
});

it("a replaced entry keeps its place, and going back skips the document it had", () => {
  const target = openTab(A);
  recordNavigationHistory(target, `${A}redirects`, "link");
  target.pendingHistoryEntry = "replace";
  recordNavigationHistory(target, B, "link");
  expect(target.navigationHistory.map((entry) => entry.url)).toEqual([A, B]);
  expect(target.navigationHistoryIndex).toBe(1);
  recordNavigationHistory(target, A, "link");
  expect(target.navigationHistory.length).toBe(3);
});
