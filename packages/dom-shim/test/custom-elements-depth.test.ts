// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  isConstructorNoSideEffects,
  isValidBuiltinExtendsName,
  recordParsedChildren,
  withCustomElementReactions,
  type CustomElementConstructorLike,
} from "../src/custom-element-reactions.js";
import { ksInternals } from "../src/internals.js";
import { hostIdToDoc } from "../src/registries.js";
import { initState } from "../src/state.js";

function recordingConstructor(reads: string[]): CustomElementConstructorLike {
  class Recorder {}
  return new Proxy(Recorder, {
    get(target, key, receiver) {
      if (typeof key === "string") reads.push(key);
      return Reflect.get(target, key, receiver);
    },
  });
}

describe("valid names", () => {
  it("accepts only real built-in HTML element names for { extends }", () => {
    for (const name of ["p", "div", "button", "h2", "input"]) {
      expect(isValidBuiltinExtendsName(name)).toBe(true);
    }
    for (const name of ["my-el", "foo", "", "bgsound", "blink", "keygen", "spacer"]) {
      expect(isValidBuiltinExtendsName(name)).toBe(false);
    }
  });
});

describe("isConstructorNoSideEffects", () => {
  it("accepts constructors without reading prototype", () => {
    const reads: string[] = [];
    const proxied = recordingConstructor(reads);
    expect(isConstructorNoSideEffects(proxied)).toBe(true);
    expect(reads).toEqual([]);

    const hostile = new Proxy(class {}, {
      get(): never {
        throw new Error("no getter may run");
      },
    });
    expect(isConstructorNoSideEffects(hostile)).toBe(true);
    expect(isConstructorNoSideEffects(class {})).toBe(true);
    expect(isConstructorNoSideEffects(function () {})).toBe(true);
    expect(isConstructorNoSideEffects(class extends Object {})).toBe(true);
  });

  it("rejects non-constructible values", () => {
    for (const value of [
      () => {},
      { m() {} }.m,
      Math.sin,
      async function () {},
      function* () {},
      1,
      "123",
      {},
      [],
      null,
      undefined,
    ]) {
      expect(isConstructorNoSideEffects(value)).toBe(false);
    }
  });
});

describe("parsed markup batches", () => {
  function installFakeDom(childIds: (id: number) => number[]): void {
    const fakeDom = Object.create(null);
    fakeDom.childIds = childIds;
    initState(fakeDom, "about:blank", "");
  }

  function withParsedUpgrade<T>(run: (calls: number[][]) => T): T {
    const calls: number[][] = [];
    const previous = ksInternals.upgradeParsedCustomElements;
    ksInternals.upgradeParsedCustomElements = (ids) => calls.push([...ids]);
    try {
      return run(calls);
    } finally {
      ksInternals.upgradeParsedCustomElements = previous;
    }
  }

  it("records nothing outside a [CEReactions] scope", () => {
    withParsedUpgrade((calls) => {
      installFakeDom(() => {
        throw new Error("dom must not be read");
      });
      recordParsedChildren({ _id: 1 });
      expect(calls).toEqual([]);
    });
  });

  it("records nothing without an installed upgrade hook", () => {
    const previous = ksInternals.upgradeParsedCustomElements;
    ksInternals.upgradeParsedCustomElements = undefined;
    try {
      installFakeDom(() => {
        throw new Error("dom must not be read");
      });
      withCustomElementReactions(() => recordParsedChildren({ _id: 1 }));
    } finally {
      ksInternals.upgradeParsedCustomElements = previous;
    }
  });

  it("records nothing for a scriptless document", () => {
    withParsedUpgrade((calls) => {
      installFakeDom(() => {
        throw new Error("dom must not be read");
      });
      hostIdToDoc.set(42, Object.create(null));
      try {
        withCustomElementReactions(() => recordParsedChildren({ _id: 42 }));
      } finally {
        hostIdToDoc.delete(42);
      }
      expect(calls).toEqual([]);
    });
  });

  it("flushes batches only when the outermost scope exits", () => {
    withParsedUpgrade((calls) => {
      installFakeDom((id) => [id * 10]);
      withCustomElementReactions(() => {
        recordParsedChildren({ _id: 1 });
        withCustomElementReactions(() => {
          recordParsedChildren({ _id: 2 });
        });
        expect(calls).toEqual([]);
        recordParsedChildren({ _id: 3 });
      });
      expect(calls).toEqual([[10], [20], [30]]);
    });
  });
});
