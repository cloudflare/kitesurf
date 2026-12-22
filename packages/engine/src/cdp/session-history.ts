// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What a tab's history entries hold besides the URL. Each document runs in an isolate of its own,
// so the engine keeps the states of the documents that left until one of them is loaded again.

import type { DocumentHistory } from "@kitesurf/jsrpc-types/shared";
import { isRecord } from "../guards.ts";
import { canRewriteDocumentUrl } from "./page.ts";
import type { NavigationHistoryEntry, TargetState } from "./types.ts";

// The states kept for one tab, in code units. Past it an entry stays but its state is dropped, so
// a page cannot fill the engine with 50 large ones. The page's limit is in dom-shim constants.ts.
const MAX_HISTORY_STATE_UNITS = 4 * 1024 * 1024;

interface KeptEntry {
  // The same object for every entry of one document. It outlives a reload and a load from the
  // history, as in HTML, where the entries share a document state.
  document: object;
  state: string | null;
  scrollRestoration: "auto" | "manual";
}

// Beside the entries and not in them, because Page.getNavigationHistory sends those to the client
// whole. An entry that is dropped takes its state with it.
const kept = new WeakMap<NavigationHistoryEntry, KeptEntry>();

function keptFor(entry: NavigationHistoryEntry): KeptEntry {
  let own = kept.get(entry);
  if (!own) kept.set(entry, (own = { document: {}, state: null, scrollRestoration: "auto" }));
  return own;
}

export function sharesDocument(a: NavigationHistoryEntry, b: NavigationHistoryEntry): boolean {
  return keptFor(a).document === keptFor(b).document;
}

export function joinDocument(entry: NavigationHistoryEntry, of: NavigationHistoryEntry): void {
  keptFor(entry).document = keptFor(of).document;
}

// For an entry whose document came from another URL than before, as after a redirect: it must not
// see what the last one kept.
export function startDocument(target: TargetState, entry: NavigationHistoryEntry): void {
  kept.delete(entry);
  target.navigationHistoryScroll.delete(entry.id);
}

function documentRange(
  all: readonly NavigationHistoryEntry[],
  current: NavigationHistoryEntry,
): { first: number; last: number } {
  const own = (entry: NavigationHistoryEntry | undefined) =>
    entry !== undefined && sharesDocument(entry, current);
  let first = all.indexOf(current);
  let last = first;
  while (own(all[first - 1])) first--;
  while (own(all[last + 1])) last++;
  return { first, last };
}

// The mark that every entry of the current document carries. Comparing two of them tells whether
// the tab is still in the document it was in.
export function currentDocument(target: TargetState): object | undefined {
  const current = target.navigationHistory[target.navigationHistoryIndex];
  return current && keptFor(current).document;
}

export interface LeavingHistory {
  document: object;
  entries: NavigationHistoryEntry[];
}

// The entries of the document in the page isolate. None once another document has committed:
// what the isolate then says must not be read as that document's.
export function liveHistory(target: TargetState): LeavingHistory | undefined {
  const { navigationHistory: all, navigationHistoryIndex: index } = target;
  const current = all[index];
  const document = currentDocument(target);
  if (!current || !document || document !== target.pageScriptDocument) return undefined;
  const { first, last } = documentRange(all, current);
  return { document, entries: all.slice(first, last + 1) };
}

// `records` is page data from the document's unload. It only reaches entries that are still that
// document's, each under its checked URL. Both lists start alike; the page's can have grown since.
export function keepHistoryEntries(
  target: TargetState,
  leaving: LeavingHistory,
  records: unknown,
): void {
  if (!Array.isArray(records)) return;
  const listed = new Set(target.navigationHistory);
  const own = (entry: NavigationHistoryEntry) =>
    listed.has(entry) && kept.get(entry)?.document === leaving.document;
  let room = MAX_HISTORY_STATE_UNITS;
  for (const entry of listed) if (!own(entry)) room -= kept.get(entry)?.state?.length ?? 0;
  for (let i = leaving.entries.length - 1; i >= 0; i--) {
    const entry = leaving.entries[i]!;
    const record: unknown = records[i];
    if (!own(entry) || !isRecord(record) || record.url !== entry.url) continue;
    const state = typeof record.state === "string" ? record.state : null;
    room -= state?.length ?? 0;
    const keeping = keptFor(entry);
    keeping.state = room < 0 ? null : state;
    keeping.scrollRestoration = record.scrollRestoration === "manual" ? "manual" : "auto";
    const { scrollX: x, scrollY: y } = record;
    if (typeof x === "number" && typeof y === "number") {
      target.navigationHistoryScroll.set(entry.id, { x, y });
    }
  }
}

// What the document at `url` gets back. It never gets an entry it could not have added itself, so
// other origins, and other documents of its own, show only in the counts.
export function documentHistory(target: TargetState, url: string): DocumentHistory | undefined {
  const { navigationHistory: all, navigationHistoryIndex: index } = target;
  const current = all[index];
  if (!current) return undefined;
  const { first, last } = documentRange(all, current);
  const own = all.slice(first, last + 1);
  if (!own.every((entry) => canRewriteDocumentUrl(url, entry.url))) return undefined;
  const entries = own.map((entry) => {
    const { state, scrollRestoration } = keptFor(entry);
    const scroll = target.navigationHistoryScroll.get(entry.id);
    return {
      url: entry.url,
      state,
      scrollX: scroll?.x ?? 0,
      scrollY: scroll?.y ?? 0,
      scrollRestoration,
    };
  });
  return { entries, index: index - first, before: first, after: all.length - 1 - last };
}
