// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared fake wasm DOM harness for media, image and embedded element tests.

import { DOCUMENT_FRAGMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  DocumentFragmentImpl,
  makeChildrenCollection,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { HTMLElement } from "../src/element/index.js";
import { cache, fragmentIds, resetRegistries } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeChildrenCollection,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNamedNodeMap,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import { installWindow } from "../src/window.js";
import type { KsEventTarget, NodeBase } from "../src/node-base.js";
import { FakeDom as BaseFakeDom, createNodeFactory } from "./forms-fake-dom.js";

export class FakeDom extends BaseFakeDom {
  loadedImages = new Set<number>();
  pendingImages = new Set<number>();

  constructor() {
    super(true);
  }
  // The base constructor calls reset() before subclass fields exist, so reset
  // replaces the sets instead of clearing them.
  reset(): void {
    super.reset();
    this.loadedImages = new Set<number>();
    this.pendingImages = new Set<number>();
  }
  createNamedElement(nodeName: string, localName: string, namespaceURI: string): number {
    this.nodes.push({
      nodeType: ELEMENT_NODE,
      nodeName,
      localName,
      nodeValue: "",
      namespaceURI,
      parent: -1,
      childIds: [],
      attributes: [],
    });
    return this.nodes.length - 1;
  }
  imageNaturalSize(id: number): Uint32Array {
    return this.loadedImages.has(id) ? new Uint32Array([256, 256]) : new Uint32Array(0);
  }
  imageIsPending(id: number): boolean {
    return this.pendingImages.has(id);
  }
}

let wrappers = new Map<number, NodeBase>();

export function resetTestDom(
  fakeDom: FakeDom,
  options: { holder: { dom: FakeDom | null }; current?: { url: string }; scopedQueries?: boolean },
): { fakeDom: FakeDom; page: DocumentImpl; makeElement(tag: string): HTMLElement } {
  resetRegistries();
  fakeDom.reset();
  options.holder.dom = fakeDom;
  if (options.current) options.current.url = "";
  wrappers = new Map();
  const page = new DocumentImpl();
  const factory = createNodeFactory(
    fakeDom,
    () => page,
    () => wrappers,
    {
      registerWrappers: true,
    },
  );
  setNodeFor((id) => {
    if (id > 0 && !wrappers.has(id)) {
      const info = fakeDom.nodeIdentity(id);
      if (
        info &&
        (info.nodeType === DOCUMENT_FRAGMENT_NODE ||
          (info.nodeType === ELEMENT_NODE && fragmentIds.has(id)))
      ) {
        const node = new DocumentFragmentImpl(id, info);
        wrappers.set(id, node);
        cache.set(id, node);
        return node;
      }
    }
    return factory(id);
  });
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setMakeNodeList(makeNodeList);
  if (options.scopedQueries) setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
  return {
    fakeDom,
    page,
    makeElement(tag: string): HTMLElement {
      const el = page.createElement(tag);
      if (!(el instanceof HTMLElement)) throw new Error(`expected ${tag} to be an HTMLElement`);
      return el;
    },
  };
}

export function flushTimers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

export function eventCounter(target: KsEventTarget, type: string): () => number {
  let count = 0;
  target.addEventListener(type, () => {
    count++;
  });
  return () => count;
}

export function thrownName(fn: () => unknown): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

export function thrownCode(fn: () => unknown): number {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.code : -1;
  }
  throw new Error("expected the call to throw");
}
