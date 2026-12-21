// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "vitest";
import { stylesheetUtf8Bytes } from "../src/html-encoding.js";

function decode(prefix: string, header = "") {
  const bytes = new Uint8Array([...new TextEncoder().encode(prefix), 0xc8]);
  const utf8 = stylesheetUtf8Bytes(bytes, header, "windows-1251");
  return new TextDecoder().decode(utf8).slice(-1);
}

test("CSS consults the protocol before a leading encoding declaration", () => {
  const prefix = '@charset "windows-1250";';
  expect(decode(prefix, "text/css; charset=windows-1252")).toBe("È");
  expect(decode(prefix, "text/css; charset=unknown")).toBe("Č");
  expect(decode(prefix)).toBe("Č");
  expect(decode(" " + prefix)).toBe("И");
  expect(decode("@charset 'windows-1250';")).toBe("И");
  expect(decode('@charset "utf-16be";')).toBe("\uFFFD");
});

test("CSS consumes a BOM before consulting either fallback", () => {
  const bytes = new Uint8Array([0xfe, 0xff, 0x01, 0x0c]);
  const utf8 = stylesheetUtf8Bytes(bytes, "text/css; charset=utf-8", "windows-1252");
  expect(new TextDecoder().decode(utf8)).toBe("Č");
});

test("a UTF-8 sheet does not need a second byte buffer", () => {
  const bytes = new TextEncoder().encode("body { color: green }");
  expect(stylesheetUtf8Bytes(bytes, "", "UTF-8")).toBe(bytes);
});
