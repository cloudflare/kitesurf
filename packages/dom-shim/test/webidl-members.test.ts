// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { installInterfaceMembers, installPutForwards } from "../src/webidl.js";

function accessor(proto: object, name: string): Required<Pick<PropertyDescriptor, "get" | "set">> {
  const desc = Object.getOwnPropertyDescriptor(proto, name);
  if (!desc?.get || !desc.set) throw new Error(`${name} is not an accessor`);
  return { get: desc.get, set: desc.set };
}

it("gives every interface its own copy of a mixin accessor", () => {
  let stored = 1;
  const source = {
    get value() {
      return stored;
    },
    set value(v: number) {
      stored = Number(v);
    },
  };
  const first = Object.create(source) as object;
  const second = Object.create(source) as object;
  installInterfaceMembers(first, source, ["value"]);
  installInterfaceMembers(second, source, ["value"]);

  const own = accessor(first, "value");
  const other = accessor(second, "value");
  const original = accessor(source, "value");
  // attributes-accessors-unique-function-objects.html walks the window's prototypes and fails on
  // the first getter or setter two interfaces share.
  expect(own.get).not.toBe(other.get);
  expect(own.get).not.toBe(original.get);
  expect(own.set).not.toBe(other.set);
  expect(own.set).not.toBe(original.set);

  const desc = Object.getOwnPropertyDescriptor(first, "value");
  expect(desc?.enumerable).toBe(true);
  expect(desc?.configurable).toBe(true);
  expect(own.get.name).toBe("get value");
  expect(own.set.name).toBe("set value");
  // The copies keep answering through the original.
  expect(own.get.call(first)).toBe(1);
  own.set.call(first, 2);
  expect(own.get.call(first)).toBe(2);
});

it("keeps an own member, and skips a name the source lacks", () => {
  const source = {
    get value() {
      return 1;
    },
  };
  const target = { value: 7 } as Record<string, unknown>;
  installInterfaceMembers(target, source, ["value", "missing"]);

  expect(target.value).toBe(7);
  expect(Object.getOwnPropertyDescriptor(target, "missing")).toBeUndefined();
});

// Negative control: the old installAsOwn copied the descriptor's function objects, so this is the
// shape the uniqueness assertion above has to reject.
it("control: a direct descriptor copy shares the accessor function", () => {
  const source = {
    get value() {
      return 1;
    },
  };
  const first = Object.create(source) as object;
  const second = Object.create(source) as object;
  const desc = Object.getOwnPropertyDescriptor(source, "value");
  for (const target of [first, second]) {
    Object.defineProperty(target, "value", {
      configurable: true,
      enumerable: true,
      get: desc?.get,
    });
  }

  expect(Object.getOwnPropertyDescriptor(first, "value")?.get).toBe(
    Object.getOwnPropertyDescriptor(second, "value")?.get,
  );
});

it("forwards a [PutForwards] assignment to the attribute's member", () => {
  const list = { value: "original" };
  const source = {
    get list() {
      return list;
    },
  };
  const proto = Object.create(source) as object;
  installPutForwards(proto, "list", "value");
  const element = Object.create(proto) as { list: string };

  element.list = "next";
  expect(list.value).toBe("next");

  // The setter reads the attribute first, so an own getter the page installed answers.
  const fake = { value: "original" };
  Object.defineProperty(element, "list", {
    configurable: true,
    get: () => fake,
    set: accessor(proto, "list").set,
  });
  element.list = "forwarded";
  expect(fake.value).toBe("forwarded");
  expect(list.value).toBe("next");
});

it("propagates an exception from the attribute's getter", () => {
  const source = {
    get list() {
      return { value: "" };
    },
  };
  const proto = Object.create(source) as object;
  installPutForwards(proto, "list", "value");
  const element = Object.create(proto) as { list: string };
  Object.defineProperty(element, "list", {
    configurable: true,
    get() {
      throw new SyntaxError("nope");
    },
    set: accessor(proto, "list").set,
  });

  expect(() => {
    element.list = "x";
  }).toThrow(SyntaxError);
});

it("throws a TypeError when the attribute's value is not an object", () => {
  const source = {
    get list(): unknown {
      return null;
    },
  };
  const proto = Object.create(source) as object;
  installPutForwards(proto, "list", "value");
  const element = Object.create(proto) as { list: unknown };

  expect(() => {
    element.list = "x";
  }).toThrow(TypeError);
});

it("does not throw when the forwarded assignment is refused", () => {
  const target: Record<string, unknown> = {};
  Object.defineProperty(target, "value", { value: null, writable: false });
  const source = {
    get list() {
      return target;
    },
  };
  const proto = Object.create(source) as object;
  installPutForwards(proto, "list", "value");
  const element = Object.create(proto) as { list: string };

  expect(() => {
    element.list = "x";
  }).not.toThrow();
  expect(target.value).toBeNull();
});

it("installs once and leaves an existing own member alone", () => {
  const source = {
    get list() {
      return { value: "" };
    },
  };
  const proto = Object.create(source) as object;
  installPutForwards(proto, "list", "value");
  const first = accessor(proto, "list");
  installPutForwards(proto, "list", "value");

  expect(accessor(proto, "list")).toEqual(first);
});
