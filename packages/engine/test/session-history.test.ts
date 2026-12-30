// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type { HistoryEntryRecord } from "@kitesurf/jsrpc-types/shared";
import { recordDocumentEntry, recordNavigationHistory } from "../src/cdp/page.ts";
import {
  currentDocument,
  documentHistory,
  keepFrameDocument,
  keepHistoryEntries,
  keptFrameDocument,
  liveHistory,
  shareEntry,
} from "../src/cdp/session-history.ts";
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

// The unload of the current document, with `next` committing before its reply as another
// document does.
function unload(target: TargetState, records: HistoryEntryRecord[], next = () => {}): void {
  target.pageScriptDocument = currentDocument(target);
  const leaving = liveHistory(target)!;
  next();
  keepHistoryEntries(target, leaving, records);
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
    unload(target, [record(A, "one"), record(`${A}#x`, "two")]);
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

  it("has the frames' URLs, and once the state that their steps share", () => {
    const target = openTab(A);
    recordDocumentEntry(target, A);
    const [entry, step] = target.navigationHistory;
    shareEntry(step!, entry!);
    const entries: HistoryEntryRecord[] = [
      { ...record(A, "one"), frames: [[0, "/one"]] },
      { ...record(A, null), continues: true, frames: [[0, "/two"]] },
    ];
    unload(target, entries);
    recordNavigationHistory(target, B, "link");
    load(target, step!.id, A);
    expect(documentHistory(target, A)).toEqual({ before: 0, after: 1, index: 1, entries });
  });

  it("leaves out another document of the same URL", () => {
    const target = openTab(A);
    unload(target, [record(A, "one")]);
    recordNavigationHistory(target, A, "typed");
    expect(states(target, A)).toEqual([[A, null]]);
  });

  it.each(["reload", "back_forward"])("is empty when a %s ends at another URL", (transition) => {
    const target = openTab(A);
    recordDocumentEntry(target, `${A}account`);
    unload(target, [record(A, "one"), record(`${A}account`, "secret")]);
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
    unload(target, [record(B, "b's own")]);
    recordNavigationHistory(target, A, "link");
    unload(target, [record(A, "a's own"), record(B, "forged"), record(B, "forged")]);
    expect(states(target, A)).toEqual([[A, "a's own"]]);
    load(target, 1, B);
    expect(states(target, B)).toEqual([[B, "b's own"]]);
  });

  it("still reaches its own entries after another document has committed", () => {
    const target = openTab(A);
    const next = () => recordNavigationHistory(target, B, "link");
    unload(target, [record(A, "left"), record(B, "forged")], next);
    expect(states(target, B)).toEqual([[B, null]]);
    load(target, 1, A);
    expect(states(target, A)).toEqual([[A, "left"]]);
  });

  it("reaches the entries before the one that a redirect or a replacement took", () => {
    for (const replaces of [true, false]) {
      const target = openTab(A);
      recordDocumentEntry(target, `${A}#x`);
      const next = () => {
        target.pendingHistoryEntry = replaces ? "replace" : undefined;
        recordNavigationHistory(target, B, replaces ? "link" : "reload");
      };
      unload(target, [record(A, "left"), record(B, "forged")], next);
      expect(states(target, B)).toEqual([[B, null]]);
      load(target, 1, A);
      expect(states(target, A)).toEqual([[A, "left"]]);
    }
  });

  it("keeps the entries the engine knows when the page has added others since", () => {
    const target = openTab(A);
    unload(target, [record(A, "left"), record(`${A}#late`, "late")]);
    expect(states(target, A)).toEqual([[A, "left"]]);
  });

  it("is not asked for once the current entry is another document's", () => {
    const target = openTab(A);
    target.pageScriptDocument = currentDocument(target);
    recordNavigationHistory(target, B, "link");
    expect(liveHistory(target)).toBe(undefined);
  });

  it("keeps the newest states of a tab within the limit", () => {
    const target = openTab(A);
    unload(target, [record(A, "x".repeat(2 * MIB))]);
    recordNavigationHistory(target, B, "link");
    recordDocumentEntry(target, `${B}#x`);
    const large = "y".repeat(1.5 * MIB);
    unload(target, [record(B, large), record(`${B}#x`, large)]);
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

describe("the documents a frame's own script went to", () => {
  const origin = "https://b.test";

  it("are found by key, in their own tab", () => {
    const target = openTab(A);
    const key = keepFrameDocument(target, { url: B, origin })!;
    expect(keptFrameDocument(target, key)).toEqual({ url: B, origin });
    expect(keptFrameDocument(openTab(A), key)).toBeUndefined();
    expect(keepFrameDocument(target, { url: `${B}2`, origin }, key)).toBe(key);
    expect(keptFrameDocument(target, key)?.url).toBe(`${B}2`);
  });

  it("are the last hundred, without a very long URL", () => {
    const target = openTab(A);
    const keys = Array.from({ length: 101 }, () => keepFrameDocument(target, { url: B, origin }));
    const found = keys.map((key) => keptFrameDocument(target, key) !== undefined);
    expect([found[0], found.filter(Boolean).length]).toEqual([false, 100]);
    expect(keepFrameDocument(target, { url: B + "x".repeat(MIB), origin })).toBeUndefined();
  });
});
