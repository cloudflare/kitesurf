// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL §3.2.3: String(), except that a Symbol is rejected where String() would convert it, and
// [LegacyNullToEmptyString] maps null to the empty string.
export function toDOMString(value: unknown, legacyNullToEmptyString = false): string {
  if (legacyNullToEmptyString && value === null) return "";
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}
