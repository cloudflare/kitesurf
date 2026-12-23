// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { toDOMString } from "../src/webidl-binding.js";

describe("toDOMString", () => {
  it("converts like String()", () => {
    expect(toDOMString(1)).toBe("1");
    expect(toDOMString(true)).toBe("true");
    expect(toDOMString(null)).toBe("null");
    expect(toDOMString(undefined)).toBe("undefined");
  });

  it("maps null to the empty string under [LegacyNullToEmptyString]", () => {
    expect(toDOMString(null, true)).toBe("");
    expect(toDOMString(undefined, true)).toBe("undefined");
  });

  it("rejects a Symbol", () => {
    expect(() => toDOMString(Symbol("s"))).toThrow("Cannot convert a Symbol value to a string");
    expect(() => toDOMString(Symbol("s"), true)).toThrow(TypeError);
  });
});
