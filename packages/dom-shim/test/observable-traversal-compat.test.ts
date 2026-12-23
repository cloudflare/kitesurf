// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the observable abort ordering, sync/async iterator close errors, the
// detached-document guard, and NodeIterator removal plus filter realm handling.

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
// shim's NodeBase and lets a test control exactly when pre-removal runs. The
// merged interface declares the rest of Node for the type checker only; those
// members do not exist at runtime.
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
  });

  it("keeps the catch handler's inner subscriber ahead of the outer event", () => {
    const results: string[] = [];
    const source = new Observable((subscriber) => subscriber.error(new Error("from the source")));
    const caught = source.catch(
      () =>
        new Observable((subscriber) => {
          subscriber.addTeardown(() => results.push("inner teardown"));
          subscriber.signal.addEventListener("abort", () => results.push("inner signal abort"));
        }),
    );
    const controller = new AbortController();
    controller.signal.addEventListener("abort", () => results.push("outer signal abort"));

    caught.subscribe({}, { signal: controller.signal });
    controller.abort();

    expect(results).toEqual(["inner signal abort", "inner teardown", "outer signal abort"]);
  });

  it("rejects toArray synchronously inside abort, after the inner close", async () => {
    const results: string[] = [];
    const observable = new Observable((subscriber) => {
      results.push(`Subscribed. active: ${subscriber.active}`);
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

  it("does not re-run teardowns when aborting after completion", () => {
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
  });

  it("installs the abort bridge once and keeps the IDL abort shape", () => {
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

  it("throws a sync iterator's return() error out of abort()", () => {
    const error = new Error("return() error");
    const values: number[] = [];
    const controller = new AbortController();
    let thrown: unknown = null;

    Observable.from(
      syncIterable(() => {
        throw error;
      }),
    ).subscribe(
      (value: unknown) => {
        values.push(value as number);
        if (value === 2) {
          try {
            controller.abort();
          } catch (caught) {
            thrown = caught;
          }
        }
      },
      { signal: controller.signal },
    );

    expect(thrown).toBe(error);
    expect(values).toEqual([0, 1, 2]);
    expect(controller.signal.aborted).toBe(true);
  });

  it("throws a TypeError when a sync iterator's return() is not an Object", () => {
    const controller = new AbortController();
    let thrown: unknown = null;

    Observable.from(syncIterable(() => undefined)).subscribe(
      (value: unknown) => {
        if (value === 1) {
          try {
            controller.abort();
          } catch (caught) {
            thrown = caught;
          }
        }
      },
      { signal: controller.signal },
    );

    expect(thrown).toBeInstanceOf(TypeError);
    const message = thrown instanceof Error ? thrown.message : "";
    expect(message).toContain("return()");
    expect(message).toContain("Object");
  });

  it("aborts a sync iterator with no return() method without an error", () => {
    const controller = new AbortController();
    const values: number[] = [];
    let thrown: unknown = null;

    Observable.from(syncIterable()).subscribe(
      (value: unknown) => {
        values.push(value as number);
        if (value === 1) {
          try {
            controller.abort();
          } catch (caught) {
            thrown = caught;
          }
        }
      },
      { signal: controller.signal },
    );

    expect(thrown).toBeNull();
    expect(values).toEqual([0, 1]);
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

  it("reports an async iterator's return() error instead of throwing out of abort()", async () => {
    const error = new Error("return() error");
    const rejections = await collectAsyncCloseRejection(
      asyncIterable(() => {
        throw error;
      }),
    );
    expect(rejections).toContain(error);
  });

  it("reports a non-Object async iterator return() as a TypeError", async () => {
    const rejections = await collectAsyncCloseRejection(asyncIterable(() => undefined));
    const typeErrors = rejections.filter(
      (reason): reason is TypeError => reason instanceof TypeError,
    );
    expect(typeErrors.length).toBeGreaterThan(0);
    expect(typeErrors[0].message).toContain("return()");
    expect(typeErrors[0].message).toContain("Object");
  });
});

describe("Observable detached document", () => {
  it("stops delivering once the frame element disconnects", () => {
    const frameElement: FakeFrameElement = { isConnected: true };
    installDocument({ frameElement });
    const next = vi.fn();
    const complete = vi.fn();
    let subscriber: Subscriber | null = null;
    const source = new Observable((current) => {
      subscriber = current;
    });

    source.subscribe({ next, complete });
    expect(subscriber).not.toBeNull();
    // Negative control: an attached document still delivers.
    subscriber!.next(1);
    expect(next).toHaveBeenCalledTimes(1);

    frameElement.isConnected = false;
    subscriber!.next(2);
    subscriber!.complete();

    expect(next).toHaveBeenCalledTimes(1);
    expect(complete).not.toHaveBeenCalled();
  });

  it("suppresses errors and never reports on the window once detached", () => {
    const frameElement: FakeFrameElement = { isConnected: true };
    installDocument({ frameElement });
    const dispatchEvent = vi.fn();
    ksGlobal.window = { dispatchEvent };
    const error = vi.fn();
    let subscriber: Subscriber | null = null;
    const source = new Observable((current) => {
      subscriber = current;
    });

    source.subscribe({ error });
    expect(subscriber).not.toBeNull();
    frameElement.isConnected = false;

    // An active subscriber closes silently; an inactive one reports nothing.
    subscriber!.error(new Error("first"));
    subscriber!.error(new Error("second"));

    expect(error).not.toHaveBeenCalled();
    expect(dispatchEvent).not.toHaveBeenCalled();
  });
});

describe("NodeIterator removal inside root", () => {
  it("stays at the previous node instead of escaping root", () => {
    const body = new FakeNode("body");
    const root = new FakeNode("root");
    const a = new FakeNode("a");
    const a1 = new FakeNode("a1");
    const b = new FakeNode("b");
    const b1 = new FakeNode("b1");
    const siblingAfterRoot = new FakeNode("siblingAfterRoot");
    a.append(a1);
    b.append(b1);
    root.append(a, b);
    body.append(root, siblingAfterRoot);

    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, null);
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(a);
    expect(iterator.nextNode()).toBe(a1);
    expect(iterator.nextNode()).toBe(b);
    expect(iterator.nextNode()).toBe(b1);
    expect(iterator.previousNode()).toBe(b1);

    b.remove();

    expect(iterator.referenceNode).toBe(a1);
    expect(iterator.pointerBeforeReferenceNode).toBe(false);
  });

  it("moves to the following sibling inside root when there is one", () => {
    const { root, nodes } = makeTree("a", "b", "c");
    const a1 = new FakeNode("a1");
    const b1 = new FakeNode("b1");
    nodes.a.append(a1);
    nodes.b.append(b1);

    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, null);
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(nodes.a);
    expect(iterator.nextNode()).toBe(a1);
    expect(iterator.nextNode()).toBe(nodes.b);
    expect(iterator.nextNode()).toBe(b1);
    expect(iterator.previousNode()).toBe(b1);

    nodes.b.remove();

    expect(iterator.referenceNode).toBe(nodes.c);
    expect(iterator.pointerBeforeReferenceNode).toBe(true);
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
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(nodes.a);
    expect(iterator.nextNode()).toBe(nodes.b);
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
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(nodes.a);
    expect(iterator.nextNode()).toBe(a1);
    expect(iterator.nextNode()).toBe(nodes.b);
    expect(iterator.nextNode()).toBe(b1);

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
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(nodes.a);
    expect(iterator.nextNode()).toBe(nodes.b);

    expect(seen).toBe(nodes.a);
  });

  it("does not move the reference when the filter removes an already visited node", () => {
    const { root, nodes } = makeTree("a", "b", "c");
    const filter = {
      acceptNode(node: Idl.Node): number {
        if (node === nodes.b) nodes.a.remove();
        return NodeFilter.FILTER_ACCEPT;
      },
    };

    const iterator = new NodeIterator(root, NodeFilter.SHOW_ALL, filter);
    expect(iterator.nextNode()).toBe(root);
    expect(iterator.nextNode()).toBe(nodes.a);
    expect(iterator.nextNode()).toBe(nodes.b);
    expect(iterator.referenceNode).toBe(nodes.b);
    expect(iterator.nextNode()).toBe(nodes.c);
  });
});

describe("traversal filter realms", () => {
  class FakeTypeError extends Error {}

  const attachedRealm = { TypeError: FakeTypeError, frameElement: { isConnected: true } };
  const detachedRealm = { TypeError: FakeTypeError, frameElement: { isConnected: false } };
  const node = new FakeNode("node");

  it("throws the filter realm's TypeError when acceptNode is missing", () => {
    const filter = {};
    tagCallbackRealm(filter, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toThrow(FakeTypeError);
  });

  it("throws the filter realm's TypeError when acceptNode is not callable", () => {
    const filter = { acceptNode: 42 };
    tagCallbackRealm(filter, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toThrow(FakeTypeError);
  });

  it("throws the filter realm's TypeError for a revoked Proxy filter", () => {
    const revoked = Proxy.revocable({ acceptNode: () => NodeFilter.FILTER_ACCEPT }, {});
    revoked.revoke();
    tagCallbackRealm(revoked.proxy, attachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, revoked.proxy)).toThrow(
      FakeTypeError,
    );
  });

  it("throws for a detached realm without invoking the filter", () => {
    const filter = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(filter, detachedRealm);
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toThrow(FakeTypeError);
    expect(filter).not.toHaveBeenCalled();
  });

  it("throws for a realm whose document lost its browsing context", () => {
    const filter = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(filter, { TypeError: FakeTypeError, document: { defaultView: null } });
    expect(() => traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toThrow(FakeTypeError);
    expect(filter).not.toHaveBeenCalled();
  });

  it("runs a cross-realm filter from an attached realm", () => {
    const filter = vi.fn(() => NodeFilter.FILTER_ACCEPT);
    tagCallbackRealm(filter, attachedRealm);
    expect(traversalFilterThrow(node, NodeFilter.SHOW_ALL, filter)).toBe(NodeFilter.FILTER_ACCEPT);
    expect(filter).toHaveBeenCalledTimes(1);
  });

  it("runs an untagged filter and a filter object", () => {
    expect(traversalFilterThrow(node, NodeFilter.SHOW_ALL, () => NodeFilter.FILTER_SKIP)).toBe(
      NodeFilter.FILTER_SKIP,
    );
    const { nodes } = makeTree("a");
    const filter = {
      acceptNode(current: Idl.Node): number {
        return current === nodes.a ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
      },
    };
    expect(traversalFilterThrow(nodes.a, NodeFilter.SHOW_ALL, filter)).toBe(
      NodeFilter.FILTER_ACCEPT,
    );
  });
});

describe("observable and traversal IDL shape", () => {
  it("matches the observable IDL lengths and brands", () => {
    expect(Observable.name).toBe("Observable");
    expect(Subscriber.name).toBe("Subscriber");
    expect(Observable.length).toBe(1);
    expect(Observable.prototype.subscribe.length).toBe(0);
    expect(Observable.from.length).toBe(1);
    expect(Subscriber.prototype.next.length).toBe(1);
    expect(Subscriber.prototype.error.length).toBe(1);
    expect(Subscriber.prototype.complete.length).toBe(0);
    expect(Subscriber.prototype.addTeardown.length).toBe(1);

    const source = new Observable(() => {});
    expect(Object.prototype.toString.call(source)).toBe("[object Observable]");
    expect(Object.prototype.toString.call(Observable.prototype)).toBe("[object Observable]");
    expect(Object.prototype.toString.call(Subscriber.prototype)).toBe("[object Subscriber]");
  });

  it("exposes WebIDL descriptors and rejects construction", () => {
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

    expect(() => Reflect.construct(Subscriber, [])).toThrow(TypeError);
    expect(() => Reflect.apply(Subscriber, undefined, [])).toThrow(TypeError);
    expect(() => Reflect.construct(Observable, [])).toThrow(TypeError);
  });

  it("exposes the NodeFilter constants as frozen values", () => {
    expect(Object.isFrozen(NodeFilter)).toBe(true);
    expect(NodeFilter.FILTER_ACCEPT).toBe(1);
    expect(NodeFilter.SHOW_ALL).toBe(0xffffffff);
  });
});
