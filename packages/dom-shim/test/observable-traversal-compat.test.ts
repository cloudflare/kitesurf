// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers observable abort ordering, iterator close errors, the detached-document guard,
// NodeIterator removal, and filter realm handling.

import { afterEach, describe, expect, it, vi } from "vitest";
import { tagCallbackRealm } from "../src/events/dispatch.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  Observable,
  Subscriber,
  finalizeObservableInterfaces,
  installAbortAlgorithmBridge,
} from "../src/observable.js";
import { ksGlobal } from "../src/state.js";
import {
  NodeFilter,
  NodeIterator,
  runIteratorPreRemove,
  traversalFilterThrow,
} from "../src/traversal.js";

finalizeObservableInterfaces();

interface FakeFrameElement {
  isConnected: boolean;
}
interface FakeDocument {
  defaultView: { frameElement: FakeFrameElement } | null;
}

const savedDocument = ksGlobal.document;
const savedWindow = ksGlobal.window;

afterEach(() => {
  Reflect.set(ksGlobal, "document", savedDocument);
  ksGlobal.window = savedWindow;
});

// The shim reads these globals as page state, so the test installs them through
// Reflect rather than widening their declared types.
function installDocument(defaultView: FakeDocument["defaultView"]): FakeDocument {
  const doc: FakeDocument = { defaultView };
  Reflect.set(ksGlobal, "document", doc);
  return doc;
}

// NodeIterator only reads these tree links, so a minimal node stands in for the
// shim's NodeBase and lets a test control exactly when pre-removal runs.
interface FakeNode extends Idl.Node {
  append(...children: FakeNode[]): this;
  remove(): void;
}

class FakeNode {
  readonly nodeType: number = 1;
  parentNode: Idl.Node | null = null;
  firstChild: Idl.Node | null = null;
  lastChild: Idl.Node | null = null;
  previousSibling: Idl.Node | null = null;
  nextSibling: Idl.Node | null = null;

  constructor(readonly label: string) {}

  append(...children: FakeNode[]): this {
    for (const child of children) {
      const last = this.lastChild as FakeNode | null;
      child.parentNode = this;
      child.previousSibling = last;
      if (last === null) this.firstChild = child;
      else last.nextSibling = child;
      this.lastChild = child;
    }
    return this;
  }

  remove(): void {
    const parent = this.parentNode as FakeNode | null;
    if (parent === null) return;
    // NodeBase repositions iterators before detaching, while the old position is readable.
    runIteratorPreRemove(this);
    const previous = this.previousSibling as FakeNode | null;
    const next = this.nextSibling as FakeNode | null;
    if (previous === null) parent.firstChild = next;
    else previous.nextSibling = next;
    if (next === null) parent.lastChild = previous;
    else next.previousSibling = previous;
    this.parentNode = null;
    this.previousSibling = null;
    this.nextSibling = null;
  }
}

function makeTree(...labels: string[]): { root: FakeNode; nodes: Record<string, FakeNode> } {
  const root = new FakeNode("root");
  const nodes: Record<string, FakeNode> = {};
  for (const label of labels) {
    const node = new FakeNode(label);
    nodes[label] = node;
    root.append(node);
  }
  return { root, nodes };
}

function expectNext(iterator: NodeIterator, expected: Idl.Node[]): void {
  for (const node of expected) expect(iterator.nextNode()).toBe(node);
}

describe("Observable abort ordering", () => {
  it("closes the subscription before the outer signal fires abort", () => {
    const results: string[] = [];
    const source = new Observable((subscriber) => {
      subscriber.signal.addEventListener("abort", () => results.push("inner signal abort"));
      subscriber.addTeardown(() => results.push("teardown"));
    });
    const controller = new AbortController();
    controller.signal.addEventListener("abort", () => results.push("outer signal abort"));
    source.subscribe({}, { signal: controller.signal });
    controller.abort();
    expect(results).toEqual(["inner signal abort", "teardown", "outer signal abort"]);

    const catchResults: string[] = [];
    const failing = new Observable((subscriber) => subscriber.error(new Error("from the source")));
    const caught = failing.catch(
      () =>
        new Observable((subscriber) => {
          subscriber.addTeardown(() => catchResults.push("inner teardown"));
          subscriber.signal.addEventListener("abort", () =>
            catchResults.push("inner signal abort"),
          );
        }),
    );
    const catchController = new AbortController();
    catchController.signal.addEventListener("abort", () => catchResults.push("outer signal abort"));
    caught.subscribe({}, { signal: catchController.signal });
    catchController.abort();
    expect(catchResults).toEqual(["inner signal abort", "inner teardown", "outer signal abort"]);
  });

  it("rejects toArray synchronously inside abort, after the inner close", async () => {
    const results: string[] = [];
    const observable = new Observable((subscriber) => {
      results.push("Subscribed. active: " + subscriber.active);
      subscriber.signal.addEventListener("abort", () => {
        results.push("Inner signal abort event");
        Promise.resolve("Inner signal Promise").then((value) => results.push(value));
      });
      subscriber.addTeardown(() => {
        results.push("Teardown");
        Promise.resolve("Teardown Promise").then((value) => results.push(value));
      });
    });
    const controller = new AbortController();
    controller.signal.addEventListener("abort", () => {
      results.push("Outer signal abort event");
      Promise.resolve("Outer signal Promise").then((value) => results.push(value));
    });

    let laterPromiseResolved = false;
    const arrayPromise = observable.toArray({ signal: controller.signal }).then(
      () => "resolved",
      () => {
        expect(laterPromiseResolved).toBe(false);
        return "rejected";
      },
    );
    controller.abort();
    // Everything above happens synchronously inside abort(), before any await.
    expect(results).toEqual([
      "Subscribed. active: true",
      "Inner signal abort event",
      "Teardown",
      "Outer signal abort event",
    ]);
    Promise.resolve().then(() => {
      laterPromiseResolved = true;
    });
    await expect(arrayPromise).resolves.toBe("rejected");
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(results).toEqual([
      "Subscribed. active: true",
      "Inner signal abort event",
      "Teardown",
      "Outer signal abort event",
      "Inner signal Promise",
      "Teardown Promise",
      "Outer signal Promise",
    ]);
  });

  it("does not re-run teardowns after completion and installs the abort bridge once", () => {
    const results: string[] = [];
    const source = new Observable((subscriber) => {
      subscriber.addTeardown(() => results.push("teardown"));
      subscriber.complete();
    });
    const controller = new AbortController();
    controller.signal.addEventListener("abort", () => results.push("outer signal abort"));
    source.subscribe({}, { signal: controller.signal });
    controller.abort();
    expect(results).toEqual(["teardown", "outer signal abort"]);
    const abort = AbortController.prototype.abort;
    installAbortAlgorithmBridge();
    expect(AbortController.prototype.abort).toBe(abort);
    expect(abort.length).toBe(0);
    expect(abort.name).toBe("abort");
  });
});

describe("Observable iterable close", () => {
  function syncIterable(returnMethod?: () => unknown): object {
    return {
      [Symbol.iterator]() {
        let value = 0;
        return {
          next() {
            return { value: value++, done: false };
          },
          ...(returnMethod ? { return: returnMethod } : {}),
        };
      },
    };
  }

  function asyncIterable(returnMethod?: () => unknown): object {
    return {
      [Symbol.asyncIterator]() {
        let value = 0;
        return {
          next() {
            return Promise.resolve({ value: value++, done: false });
          },
          ...(returnMethod ? { return: returnMethod } : {}),
        };
      },
    };
  }

  function abortSyncIterable(iterable: object, at: number) {
    const controller = new AbortController();
    const values: number[] = [];
    let thrown: unknown = null;
    Observable.from(iterable).subscribe(
      (value: unknown) => {
        values.push(value as number);
        if (value === at) {
          try {
            controller.abort();
          } catch (caught) {
            thrown = caught;
          }
        }
      },
      { signal: controller.signal },
    );
    return { values, thrown, controller };
  }

  it("throws a sync iterator's return() error out of abort()", () => {
    const error = new Error("return() error");
    const failed = abortSyncIterable(
      syncIterable(() => {
        throw error;
      }),
      2,
    );
    expect(failed.thrown).toBe(error);
    expect(failed.values).toEqual([0, 1, 2]);
    expect(failed.controller.signal.aborted).toBe(true);

    const nonObject = abortSyncIterable(
      syncIterable(() => undefined),
      1,
    );
    expect(nonObject.thrown).toBeInstanceOf(TypeError);
    const message = nonObject.thrown instanceof Error ? nonObject.thrown.message : "";
    expect(message).toContain("return()");
    expect(message).toContain("Object");

    const noReturn = abortSyncIterable(syncIterable(), 1);
    expect(noReturn.thrown).toBeNull();
    expect(noReturn.values).toEqual([0, 1]);
  });

  // An async close error must not be thrown out of abort(); the platform reports
  // it as an unhandled rejection. Vitest skips its own failure for an event that
  // has another listener, so this listener both captures and tolerates it.
  async function collectAsyncCloseRejection(iterable: object): Promise<unknown[]> {
    const rejections: unknown[] = [];
    const onRejection = (reason: unknown): void => {
      rejections.push(reason);
    };
    process.on("unhandledRejection", onRejection);
    try {
      const controller = new AbortController();
      let thrown: unknown = null;
      const aborted = new Promise<void>((resolve) => {
        Observable.from(iterable).subscribe(
          (value: unknown) => {
            if (value === 2) {
              try {
                controller.abort();
              } catch (caught) {
                thrown = caught;
              }
              resolve();
            }
          },
          { signal: controller.signal },
        );
      });
      await aborted;
      expect(thrown).toBeNull();
      await new Promise((resolve) => setTimeout(resolve, 0));
      return rejections;
    } finally {
      process.off("unhandledRejection", onRejection);
    }
  }

  it("reports async iterator return() errors as unhandled rejections", async () => {
    const error = new Error("return() error");
    const rejections = await collectAsyncCloseRejection(
      asyncIterable(() => {
        throw error;
      }),
    );
    expect(rejections).toContain(error);
    const nonObject = await collectAsyncCloseRejection(asyncIterable(() => undefined));
    const typeErrors = nonObject.filter(
      (reason): reason is TypeError => reason instanceof TypeError,
    );
    expect(typeErrors.length).toBeGreaterThan(0);
    expect(typeErrors[0].message).toContain("return()");
    expect(typeErrors[0].message).toContain("Object");
  });
});

describe("Observable detached document", () => {
  it("stops delivering and reporting once the frame element disconnects", () => {
    const frameElement: FakeFrameElement = { isConnected: true };
    installDocument({ frameElement });
    const next = vi.fn();
    const complete = vi.fn();
    let subscriber: Subscriber | null = null;
    new Observable((current) => {
      subscriber = current;
    }).subscribe({ next, complete });
    expect(subscriber).not.toBeNull();
    // Negative control: an attached document still delivers.
    subscriber!.next(1);
    expect(next).toHaveBeenCalledTimes(1);
    frameElement.isConnected = false;
    subscriber!.next(2);
    subscriber!.complete();
    expect(next).toHaveBeenCalledTimes(1);
    expect(complete).not.toHaveBeenCalled();

    const errorFrame: FakeFrameElement = { isConnected: true };
    installDocument({ frameElement: errorFrame });
    const dispatchEvent = vi.fn();
    ksGlobal.window = { dispatchEvent };
    const error = vi.fn();
    let errorSubscriber: Subscriber | null = null;
    new Observable((current) => {
      errorSubscriber = current;
    }).subscribe({ error });
    expect(errorSubscriber).not.toBeNull();
    errorFrame.isConnected = false;
    // An active subscriber closes silently; an inactive one reports nothing.
    errorSubscriber!.error(new Error("first"));
    errorSubscriber!.error(new Error("second"));
    expect(error).not.toHaveBeenCalled();
    expect(dispatchEvent).not.toHaveBeenCalled();
  });
});

describe("NodeIterator removal inside root", () => {
  it("keeps the reference inside root instead of escaping it", () => {
    const body = new FakeNode("body");
    const root = new FakeNode("root");
    const a = new FakeNode("a");
    const a1 = new FakeNode("a1");
    const b = new FakeNode("b");
    const b1 = new FakeNode("b1");
    a.append(a1);
    b.append(b1);
    root.append(a, b);
    body.append(root, new FakeNode("siblingAfterRoot"));
    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, null);
    expectNext(iterator, [root, a, a1, b, b1]);
    expect(iterator.previousNode()).toBe(b1);
    b.remove();
    expect(iterator.referenceNode).toBe(a1);
    expect(iterator.pointerBeforeReferenceNode).toBe(false);

    const tree = makeTree("a", "b", "c");
    const a1b = new FakeNode("a1");
    const b1b = new FakeNode("b1");
    tree.nodes.a.append(a1b);
    tree.nodes.b.append(b1b);
    const second = new NodeIterator(tree.root, NodeFilter.SHOW_ALL, null);
    expectNext(second, [tree.root, tree.nodes.a, a1b, tree.nodes.b, b1b]);
    expect(second.previousNode()).toBe(b1b);
    tree.nodes.b.remove();
    expect(second.referenceNode).toBe(tree.nodes.c);
    expect(second.pointerBeforeReferenceNode).toBe(true);
  });
});

describe("NodeIterator removal during filtering", () => {
  it("returns the accepted node and continues from the retargeted position", () => {
    const { root, nodes } = makeTree("a", "b", "c");
    const filter = {
      acceptNode(node: Idl.Node): number {
        if (node === nodes.b) nodes.b.remove();
        return NodeFilter.FILTER_ACCEPT;
      },
    };
    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, filter);
    expectNext(iterator, [root, nodes.a, nodes.b]);
    expect(iterator.referenceNode).toBe(nodes.a);
    expect(iterator.pointerBeforeReferenceNode).toBe(false);
    expect(iterator.nextNode()).toBe(nodes.c);
  });

  it("retargets a backward traversal whose ancestor is removed by the filter", () => {
    const { root, nodes } = makeTree("a", "b");
    const a1 = new FakeNode("a1");
    const b1 = new FakeNode("b1");
    nodes.a.append(a1);
    nodes.b.append(b1);
    let removeAncestor = false;
    const filter = {
      acceptNode(node: Idl.Node): number {
        if (removeAncestor && node === b1) nodes.b.remove();
        return NodeFilter.FILTER_ACCEPT;
      },
    };
    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, filter);
    expectNext(iterator, [root, nodes.a, a1, nodes.b, b1]);
    removeAncestor = true;
    expect(iterator.previousNode()).toBe(b1);
    expect(iterator.referenceNode).toBe(a1);
    expect(iterator.pointerBeforeReferenceNode).toBe(false);
  });

  it("keeps referenceNode on the last accepted node while the filter runs", () => {
    const { root, nodes } = makeTree("a", "b", "c");
    let seen: Idl.Node | null = null;
    let iterator: NodeIterator | null = null;
    const filter = {
      acceptNode(node: Idl.Node): number {
        if (node === nodes.b && iterator !== null) seen = iterator.referenceNode;
        return NodeFilter.FILTER_ACCEPT;
      },
    };
    iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, filter);
    expectNext(iterator, [root, nodes.a, nodes.b]);
    expect(seen).toBe(nodes.a);

    const second = makeTree("a", "b", "c");
    const removeVisited = {
      acceptNode(node: Idl.Node): number {
        if (node === second.nodes.b) second.nodes.a.remove();
        return NodeFilter.FILTER_ACCEPT;
      },
    };
    const secondIterator = new NodeIterator(second.root, NodeFilter.SHOW_ALL, removeVisited);
    expectNext(secondIterator, [second.root, second.nodes.a, second.nodes.b]);
    expect(secondIterator.referenceNode).toBe(second.nodes.b);
    expect(secondIterator.nextNode()).toBe(second.nodes.c);
  });
});

describe("traversal filter realms", () => {
  class FakeTypeError extends Error {}

  const attachedRealm = { TypeError: FakeTypeError, frameElement: { isConnected: true } };
  const detachedRealm = { TypeError: FakeTypeError, frameElement: { isConnected: false } };
  const node = new FakeNode("node");

  it("throws the filter realm's TypeError for unusable or detached filters", () => {
    const missing = {};
    tagCallbackRealm(missing, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, missing)).toThrow(FakeTypeError);
    const notCallable = { acceptNode: 42 };
    tagCallbackRealm(notCallable, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, notCallable)).toThrow(
      FakeTypeError,
    );
    const revoked = Proxy.revocable({ acceptNode: () => NodeFilter.FILTER_ACCEPT }, {});
    revoked.revoke();
    tagCallbackRealm(revoked.proxy, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, revoked.proxy)).toThrow(
      FakeTypeError,
    );
    const detached = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(detached, detachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, detached)).toThrow(FakeTypeError);
    expect(detached).not.toHaveBeenCalled();
    const noContext = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(noContext, { TypeError: FakeTypeError, document: { defaultView: null } });
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, noContext)).toThrow(FakeTypeError);
    expect(noContext).not.toHaveBeenCalled();
  });

  it("runs attached cross-realm, untagged, and object filters", () => {
    const filter = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(filter, attachedRealm);
    expect(traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toBe(NodeFilter.FILTER_ACCEPT);
    expect(filter).toHaveBeenCalledTimes(1);
    expect(traversalFilterThrow(node, NodeFilter.SHOW_ALL, () => NodeFilter.FILTER_SKIP)).toBe(
      NodeFilter.FILTER_SKIP,
    );
    const { nodes } = makeTree("a");
    const objectFilter = {
      acceptNode(current: Idl.Node): number {
        return current === nodes.a ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
      },
    };
    expect(traversalFilterThrow(nodes.a, NodeFilter.SHOW_ALL, objectFilter)).toBe(
      NodeFilter.FILTER_ACCEPT,
    );
  });
});

describe("observable and traversal IDL shape", () => {
  it("matches IDL lengths, brands, and descriptors", () => {
    expect([Observable.name, Subscriber.name, Observable.length]).toEqual([
      "Observable",
      "Subscriber",
      1,
    ]);
    expect(Subscriber.prototype.next.length).toBe(1);
    expect(Subscriber.prototype.error.length).toBe(1);
    expect(Subscriber.prototype.complete.length).toBe(0);
    expect(Subscriber.prototype.addTeardown.length).toBe(1);
    const source = new Observable(() => {});
    expect(source).toBeInstanceOf(Observable);
    expect(Object.prototype.toString.call(Observable.prototype)).toBe("[object Observable]");
    expect(Object.prototype.toString.call(Subscriber.prototype)).toBe("[object Subscriber]");
    for (const key of ["active", "signal", "next", "error", "complete", "addTeardown"]) {
      const descriptor = Object.getOwnPropertyDescriptor(Subscriber.prototype, key);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
    }
    const subscribe = Object.getOwnPropertyDescriptor(Observable.prototype, "subscribe");
    expect(subscribe?.enumerable).toBe(true);
    expect(subscribe?.configurable).toBe(true);
    expect(Object.getOwnPropertyDescriptor(Observable.prototype, "constructor")?.enumerable).toBe(
      false,
    );
    expect(Object.getOwnPropertyDescriptor(Subscriber.prototype, "constructor")?.enumerable).toBe(
      false,
    );
  });
});
