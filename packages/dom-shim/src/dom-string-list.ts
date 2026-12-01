// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMStringList: the immutable string list Location.ancestorOrigins returns. Not constructible,
// so the only way to make one is makeDOMStringList.

import type * as Idl from "./idl/types.generated.js";

const DOMStringListToken = Symbol("kitesurfDOMStringList");

class DOMStringListCls implements Idl.DOMStringList {
  // The legacy platform-object indexes; item() reads the same values.
  readonly [index: number]: string;
  readonly #values: readonly string[];

  constructor(token: symbol, values: readonly string[]) {
    if (token !== DOMStringListToken) throw new TypeError("Illegal constructor");
    this.#values = values.map(String);
    for (let i = 0; i < this.#values.length; i++) {
      Object.defineProperty(this, i, {
        value: this.#values[i],
        writable: false,
        enumerable: true,
        configurable: true,
      });
    }
  }

  get length(): number {
    return this.#values.length;
  }

  item(index: number): string | null {
    const idx = Number(index) >>> 0;
    return idx < this.#values.length ? this.#values[idx] : null;
  }

  contains(value: string): boolean {
    return this.#values.includes(String(value));
  }

  [Symbol.iterator](): ArrayIterator<string> {
    return this.#values[Symbol.iterator]();
  }
}

function makeDOMStringList(values: readonly string[]): DOMStringListCls {
  return new DOMStringListCls(DOMStringListToken, values);
}

export { DOMStringListCls, makeDOMStringList };
