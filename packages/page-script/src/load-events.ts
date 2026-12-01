// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Dispatches the <style> load event after the element's stylesheet is applied.
// HTML fires it asynchronously, once per insertion or text update, so the
// document's own window load listener still observes the initial styles.
// https://html.spec.whatwg.org/multipage/semantics.html#update-a-style-block

import { ksEventCtors, state } from "./state.ts";
import type { ShimElement, ShimNode } from "./types.ts";

interface StyleMutationRecord {
  type?: string;
  target?: unknown;
  addedNodes?: ArrayLike<unknown>;
}

interface StyleMutationObserver {
  observe(
    target: object,
    options: { childList: boolean; subtree: boolean; characterData: boolean },
  ): void;
  disconnect(): void;
}

type StyleMutationObserverConstructor = new (
  callback: (records: ArrayLike<StyleMutationRecord>) => void,
) => StyleMutationObserver;

// The text each <style> last fired for. A repeat scan, or a mutation that did
// not change the stylesheet, must not fire a second load event.
const dispatchedStyleText = new WeakMap<object, string>();
const observedDocuments = new WeakSet<object>();
let activeObserver: StyleMutationObserver | null = null;

function isElementLike(value: unknown): value is ShimElement {
  return typeof value === "object" && value !== null;
}

function styleElementOf(value: unknown): ShimElement | null {
  if (!isElementLike(value)) return null;
  const tag = value.tagName;
  return typeof tag === "string" && tag.toUpperCase() === "STYLE" ? value : null;
}

function styleText(element: ShimElement): string {
  const text = Reflect.get(element, "textContent");
  return typeof text === "string" ? text : "";
}

function styleIsConnected(element: ShimElement): boolean {
  return Reflect.get(element, "isConnected") !== false;
}

function dispatchStyleLoad(element: ShimElement): void {
  if (!styleIsConnected(element)) return;
  const text = styleText(element);
  if (dispatchedStyleText.get(element) === text) return;
  dispatchedStyleText.set(element, text);
  const EventConstructor = ksEventCtors.Event;
  if (typeof EventConstructor !== "function") return;
  let event: unknown;
  try {
    event = new EventConstructor("load", { bubbles: false, cancelable: false });
  } catch {
    return;
  }
  try {
    state.dispatchTrustedEvent(element as ShimNode, event);
  } catch {
    try {
      element.dispatchEvent(event);
    } catch {}
  }
}

function collectStyleElements(root: unknown, out: ShimElement[]): void {
  if (!isElementLike(root)) return;
  const localName = Reflect.get(root, "localName");
  const name =
    typeof localName === "string" && localName.length > 0
      ? localName
      : Reflect.get(root, "tagName");
  if (typeof name === "string" && name.toLowerCase() === "style") {
    out.push(root);
    return;
  }
  // Only a node with children can hold a descendant <style>, so an appended text node or an
  // empty element does not pay for a querySelectorAll walk.
  const childNodes = Reflect.get(root, "childNodes");
  if (!childNodes || typeof (childNodes as ArrayLike<unknown>).length !== "number") return;
  if ((childNodes as ArrayLike<unknown>).length === 0) return;
  const query = root.querySelectorAll;
  if (typeof query !== "function") return;
  let found: unknown;
  try {
    found = Reflect.apply(query, root, ["style"]);
  } catch {
    return;
  }
  if (!found || typeof (found as ArrayLike<unknown>).length !== "number") return;
  const list = found as ArrayLike<unknown>;
  for (let i = 0; i < list.length; i++) {
    const element = styleElementOf(list[i]);
    if (element) out.push(element);
  }
}

/** Fires load for every connected <style> that has not reported its current text. */
export function flushStyleLoadEvents(): void {
  const document = state.document;
  if (!document) return;
  let styles: ArrayLike<ShimElement>;
  try {
    styles = document.querySelectorAll("style");
  } catch {
    return;
  }
  // Snapshot the length: the loop dispatches load events, and a listener that adds <style>
  // nodes would otherwise grow the live list under it.
  const length = Math.min(styles.length >>> 0, 100_000);
  for (let i = 0; i < length; i++) {
    const element = styles[i];
    if (element) dispatchStyleLoad(element);
  }
}

function isStyleObserverConstructor(value: unknown): value is StyleMutationObserverConstructor {
  return typeof value === "function";
}

/**
 * Watches the current document for <style> insertions and text updates; the
 * initial styles fire from `flushStyleLoadEvents` at the load boundary.
 */
export function installStyleLoadEvents(): void {
  const document = state.document;
  if (!document || observedDocuments.has(document)) return;
  observedDocuments.add(document);
  const Observer: unknown = Reflect.get(globalThis, "MutationObserver");
  if (!isStyleObserverConstructor(Observer)) return;
  if (activeObserver) {
    try {
      activeObserver.disconnect();
    } catch {}
    activeObserver = null;
  }

  const pending: ShimElement[] = [];
  let scheduled = false;
  const flushPending = (): void => {
    scheduled = false;
    for (const element of pending.splice(0)) dispatchStyleLoad(element);
  };

  const observer = new Observer((records) => {
    for (let index = 0; index < records.length; index++) {
      const record = records[index];
      if (!record) continue;
      if (record.type === "characterData") {
        const target = record.target;
        if (!isElementLike(target)) continue;
        const style = styleElementOf(Reflect.get(target, "parentNode"));
        if (style) pending.push(style);
        continue;
      }
      const targetStyle = styleElementOf(record.target);
      if (targetStyle) pending.push(targetStyle);
      const added = record.addedNodes;
      if (!added) continue;
      for (let i = 0; i < added.length; i++) collectStyleElements(added[i], pending);
    }
    if (pending.length === 0 || scheduled) return;
    scheduled = true;
    // The observer callback already runs after the mutation as a microtask; dispatching here
    // keeps the load ahead of timers queued by the same script.
    flushPending();
  });
  try {
    // The document wrapper has no tree position of its own, so observe the root element and
    // reach every <style> through the subtree walk.
    const root = document.documentElement || document;
    observer.observe(root, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    activeObserver = observer;
  } catch {}
}
