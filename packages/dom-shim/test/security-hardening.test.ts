// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it } from "vitest";
import type { DocumentImpl } from "../src/document.js";
import {
  COMMENT_NODE,
  DOCTYPE_NODE,
  PROCESSING_INSTRUCTION_NODE,
} from "../src/constants.js";
import type * as Idl from "../src/idl/types.generated.js";
import { linkLoadFired, resetRegistries } from "../src/registries.js";
import { isValidXmlName, XML_NAME_RE } from "../src/util/validation.js";
import { installWindow } from "../src/window.js";
import { XMLSerializer } from "../src/xml-serializer.js";

function serialize(node: {
  nodeType: number;
  data?: string;
  target?: string;
  name?: string;
  publicId?: string;
  systemId?: string;
}): string {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- minimal node fixture.
  return new XMLSerializer().serializeToString(node as unknown as Idl.Node);
}

it("rejects markup characters and invalid XML chars in names", () => {
  for (const good of ["div", "my-element", "svg:rect", "_x", "a.b"]) {
    expect(isValidXmlName(good), good).toBe(true);
    expect(XML_NAME_RE.test(good), good).toBe(true);
  }
  for (const bad of [
    "a<b",
    "a>b",
    "a/b",
    'a"b',
    "a'b",
    "a=b",
    "a b",
    "a\u0000b",
    "1bad",
    "-bad",
    "a:b:c",
    ":a",
    "a:",
  ]) {
    expect(isValidXmlName(bad), bad).toBe(false);
    expect(XML_NAME_RE.test(bad), bad).toBe(false);
  }
});

it("escapes comment, PI and doctype terminators in XMLSerializer", () => {
  expect(serialize({ nodeType: COMMENT_NODE, data: " a -- b " })).toBe("<!-- a -- b -->");
  const comment = serialize({ nodeType: COMMENT_NODE, data: "x--><b>y</b>" });
  expect(comment).not.toContain("--><b>");
  expect(comment).toContain("--&gt;");
  expect(serialize({ nodeType: PROCESSING_INSTRUCTION_NODE, target: "pi", data: "a?>" })).toBe(
    "<?pi a?&gt;?>",
  );
  expect(serialize({ nodeType: PROCESSING_INSTRUCTION_NODE, target: "pi", data: "ok" })).toBe(
    "<?pi ok?>",
  );
  expect(
    serialize({
      nodeType: DOCTYPE_NODE,
      name: "html",
      publicId: 'a" onload="x',
      systemId: "",
    }),
  ).toBe('<!DOCTYPE html PUBLIC "a&quot; onload=&quot;x">');
});

afterEach(() => {
  Reflect.deleteProperty(globalThis, "__proto__");
});

it("window __proto__ assignment stays a plain member", () => {
  const original = Object.getPrototypeOf(globalThis);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- minimal document fixture.
  const win = installWindow({} as unknown as DocumentImpl).window;
  const payload = { polluted: true };
  Reflect.set(win, "__proto__", payload);
  expect(Object.getPrototypeOf(globalThis)).toBe(original);
  expect(Reflect.get({}, "polluted")).toBeUndefined();
  expect(Object.getOwnPropertyDescriptor(globalThis, "__proto__")?.value).toBe(payload);
  Reflect.set(win, "regularProbe", 1);
  expect(Reflect.get(win, "regularProbe")).toBe(1);
});

it("resetRegistries clears linkLoadFired", () => {
  linkLoadFired.set(7, { href: "https://example.test/a", load: 1 });
  resetRegistries();
  expect(linkLoadFired.size).toBe(0);
});
