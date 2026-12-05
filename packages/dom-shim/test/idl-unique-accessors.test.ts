// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { HTML_ELEMENT_INTERFACES } from "../src/element/index.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";

it("keeps attribute getter and setter function objects unique across element interfaces", () => {
  const seenPrototypes = new WeakSet<object>();
  const seenFunctions = new WeakMap<Function, string>();
  const duplicates: string[] = [];

  for (const name of Object.keys(
    HTML_ELEMENT_INTERFACES,
  ) as (keyof typeof HTML_ELEMENT_INTERFACES)[]) {
    const ctor = HTML_ELEMENT_INTERFACES[name];
    finalizeInterface(ctor, idlInterfaceMeta(name, { brandOps: true, brandAttrs: true }));
    const proto = ctor.prototype as object | undefined;
    if (!proto || seenPrototypes.has(proto)) continue;
    seenPrototypes.add(proto);

    for (const key of Object.getOwnPropertyNames(proto)) {
      const desc = Object.getOwnPropertyDescriptor(proto, key);
      if (!desc) continue;
      for (const [fn, field] of [
        [desc.get, "[[Get]]"],
        [desc.set, "[[Set]]"],
      ] as const) {
        if (!fn) continue;
        const label = `${name}.${key}.${field}`;
        const prior = seenFunctions.get(fn);
        if (prior !== undefined) duplicates.push(`${label} === ${prior}`);
        else seenFunctions.set(fn, label);
      }
    }
  }

  expect(duplicates).toEqual([]);
});
