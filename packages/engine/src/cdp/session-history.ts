// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What a tab's history entries hold besides the URL. Each document runs in an isolate of its own,
// so the engine keeps the states of the documents that left until one of them is loaded again.

import type { DocumentHistory, HistoryEntryRecord } from "@kitesurf/jsrpc-types/shared";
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

// Where the page's frames were at an entry, as the page reports it: URLs and keys of documents
// below. Not shared: entries that differ only in a frame share everything else.
const frameUrls = new WeakMap<NavigationHistoryEntry, NonNullable<HistoryEntryRecord["frames"]>>();

// Child frame whose isolate holds a frame step for one of its own nested frames, so traversing
// across that step asks the owning frame isolate instead of reloading the top document.
const stepOwnerFrames = new WeakMap<NavigationHistoryEntry, string>();

// Direct transition for a nested frame whose parent has no isolate of its own.
export interface NestedFrameStep {
  frameId: string;
  fromKey: string;
  toKey: string;
}
const nestedFrameSteps = new WeakMap<NavigationHistoryEntry, NestedFrameStep>();

// The documents that frames of a tab went to by their own script. The page has a key for each, to
// bring the frame back to it, and not the URL, which can be another origin's.
interface FrameDocument {
  url: string;
  origin: string; // of the script
}
const frameDocuments = new WeakMap<TargetState, Map<string, FrameDocument>>();

// Twice the entries of a tab: each adds one document, and a location.replace can bring another.
// A data URL can be as large as a file, and one that long is not worth its memory.
const MAX_FRAME_DOCUMENTS = 100;
const MAX_FRAME_DOCUMENT_URL_UNITS = 64 * 1024;

// The key is random because the tab's next page could otherwise guess it, and send a frame of its
// own there. Undefined when the document is not kept.
export function keepFrameDocument(
  target: TargetState,
  document: FrameDocument,
  key: string = crypto.randomUUID(),
): string | undefined {
  let documents = frameDocuments.get(target);
  if (!documents) frameDocuments.set(target, (documents = new Map()));
  documents.delete(key);
  if (document.url.length > MAX_FRAME_DOCUMENT_URL_UNITS) return undefined;
  documents.set(key, document);
  const [oldest] = documents.keys();
  if (oldest !== undefined && documents.size > MAX_FRAME_DOCUMENTS) documents.delete(oldest);
  return key;
}

export function keptFrameDocument(target: TargetState, key: unknown): FrameDocument | undefined {
  return typeof key === "string" ? frameDocuments.get(target)?.get(key) : undefined;
}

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

// For the step that a navigated frame adds: the page is at the same entry as before, with its
// state, its scroll position and whatever replaceState does to it later.
export function shareEntry(step: NavigationHistoryEntry, of: NavigationHistoryEntry): void {
  kept.set(step, keptFor(of));
}

export function sharesEntry(a: NavigationHistoryEntry, b: NavigationHistoryEntry): boolean {
  return keptFor(a) === keptFor(b);
}

export function setFrameStepOwner(step: NavigationHistoryEntry, ownerFrameId: string): void {
  stepOwnerFrames.set(step, ownerFrameId);
}

export function frameStepOwner(step: NavigationHistoryEntry): string | undefined {
  return stepOwnerFrames.get(step);
}

export function setNestedFrameStep(
  step: NavigationHistoryEntry,
  transition: NestedFrameStep,
): void {
  nestedFrameSteps.set(step, transition);
}

export function nestedFrameStep(step: NavigationHistoryEntry): NestedFrameStep | undefined {
  return nestedFrameSteps.get(step);
}

// For an entry whose document came from another URL than before, as after a redirect: it must not
// see what the last one kept.
export function startDocument(target: TargetState, entry: NavigationHistoryEntry): void {
  kept.delete(entry);
  frameUrls.delete(entry);
  stepOwnerFrames.delete(entry);
  nestedFrameSteps.delete(entry);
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
  const others = target.navigationHistory.filter((entry) => !own(entry));
  for (const state of new Set(others.map(keptFor))) room -= state.state?.length ?? 0;
  for (const entry of others) room -= frameUrlUnits(frameUrls.get(entry));
  for (let i = leaving.entries.length - 1; i >= 0; i--) {
    const entry = leaving.entries[i]!;
    const record: unknown = records[i];
    if (!own(entry) || !isRecord(record) || record.url !== entry.url) continue;
    const frames = readFrameUrls(record.frames);
    room -= frameUrlUnits(frames);
    if (frames.length > 0 && room >= 0) frameUrls.set(entry, frames);
    else frameUrls.delete(entry);
    const { scrollX: x, scrollY: y } = record;
    if (typeof x === "number" && typeof y === "number") {
      target.navigationHistoryScroll.set(entry.id, { x, y });
    }
    // The first of the entries that share a state has it.
    // The page leaves it out of the others.
    const previous = leaving.entries[i - 1];
    if (previous && sharesEntry(entry, previous)) continue;
    const state = typeof record.state === "string" ? record.state : null;
    room -= state?.length ?? 0;
    const keeping = keptFor(entry);
    keeping.state = room < 0 ? null : state;
    keeping.scrollRestoration = record.scrollRestoration === "manual" ? "manual" : "auto";
  }
}

function readFrameUrls(raw: unknown): NonNullable<HistoryEntryRecord["frames"]> {
  if (!Array.isArray(raw)) return [];
  return raw.filter(
    (pair: unknown): pair is [number, string] =>
      Array.isArray(pair) && Number.isInteger(pair[0]) && typeof pair[1] === "string",
  );
}

function frameUrlUnits(frames: HistoryEntryRecord["frames"]): number {
  const PAIR_UNITS = 16; // so that a page cannot fill the engine with empty URLs either
  return (frames ?? []).reduce((units, [, url]) => units + PAIR_UNITS + url.length, 0);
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
  const entries = own.map((entry, i): HistoryEntryRecord => {
    const { state, scrollRestoration } = keptFor(entry);
    const continues = i > 0 && sharesEntry(entry, own[i - 1]!);
    const scroll = target.navigationHistoryScroll.get(entry.id);
    return {
      url: entry.url,
      state: continues ? null : state,
      scrollX: scroll?.x ?? 0,
      scrollY: scroll?.y ?? 0,
      scrollRestoration,
      continues: continues || undefined,
      frames: frameUrls.get(entry),
    };
  });
  return { entries, index: index - first, before: first, after: all.length - 1 - last };
}
