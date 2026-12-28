// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Makes the names of Rust functions in the engine readable.

const IDENTIFIER = /^[A-Za-z_]\w*$/;

// `_RNv…4wind6string…11StringArena9find_unit` becomes `StringArena::find_unit`: each part has its
// length in front. Other names stay as they are.

/** The last two parts of a mangled name. @returns {string} */
export function readableName(name) {
  if (!name.startsWith("_R")) return name;
  const parts = [];
  const lengths = /[1-9]\d*/g;
  for (let match = lengths.exec(name); match; match = lengths.exec(name)) {
    // A name that begins with a digit or `_` has another `_` in front.
    const from = lengths.lastIndex + (name[lengths.lastIndex] === "_" ? 1 : 0);
    const part = name.slice(from, from + Number(match[0]));
    if (part.length !== Number(match[0]) || !IDENTIFIER.test(part)) continue;
    parts.push(part);
    lengths.lastIndex = from + part.length;
  }
  return parts.slice(-2).join("::") || name;
}
