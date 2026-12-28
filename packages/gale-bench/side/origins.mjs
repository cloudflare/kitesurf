// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Splits the difference between Gale's and V8's code for a function by where it comes from. The
// parts always add up to the difference, but where one ends and the next begins is a rule.

import { PURPOSE } from "./purposes.mjs";

export const ORIGINS = {
  a: "a fact is missing",
  b: "Gale knew it and did it anyway",
  c: "V8 makes more of Wasm than of JavaScript",
  d: "Wind's layout of objects",
  e: "work in a helper of the engine",
  p: "the program itself",
};

// What V8 pays for a check where it has none to compare with: load, comparison and jump.
const USUAL_CHECK = 3;

// Purposes that have one origin. V8 has to do the same for the first four, so only the rest counts.
const SIMPLE = [
  ["c", "values on the stack", [PURPOSE.stack]],
  ["c", "moves and constants", [PURPOSE.move, PURPOSE.constant]],
  ["c", "calls, start and end of functions", [PURPOSE.call, PURPOSE.frame]],
  ["b", "collector and depth checks", [PURPOSE.poll]],
  ["c", "bounds checks", [PURPOSE.boundsCheck]],
  ["c", "start and size of memory", [PURPOSE.memory]],
  ["d", "object addresses from numbers", [PURPOSE.address]],
  ["b", "frames and registers for the interpreter", [PURPOSE.registers]],
  ["b", "write barrier", [PURPOSE.barrier]],
  ["a", "method guards", [PURPOSE.methodGuard]],
  ["a", "global variables", [PURPOSE.global]],
  ["e", "around helper calls", [PURPOSE.helper]],
  ["p", "tags of integers", [PURPOSE.tag]],
];
// Gale can do these again although nothing has changed.
const PROGRAM = [
  PURPOSE.indexCheck,
  PURPOSE.overflowCheck,
  PURPOSE.otherCheck,
  PURPOSE.load,
  PURPOSE.store,
  PURPOSE.work,
];
const CHECKS = [
  [PURPOSE.shapeCheck, "shape checks"],
  [PURPOSE.typeCheck, "checks of the kind of a value"],
];

// `gale` and `v8` hold instructions for each call: `outside` is what is called, `by` its own work
// by purpose, `again` the part of that which Gale repeats, and `checks` the number of checks.

/** @returns {{origins: Record<string, number>, causes: Record<string, any>}} */
export function splitByOrigin(gale, v8) {
  const origins = Object.fromEntries(Object.keys(ORIGINS).map((origin) => [origin, 0]));
  const causes = {};
  const add = (origin, cause, count) => {
    if (!count) return;
    origins[origin] += count;
    causes[origin] ??= {};
    causes[origin][cause] = (causes[origin][cause] ?? 0) + count;
  };
  const more = (purpose) => (gale.by[purpose] ?? 0) - (v8.by[purpose] ?? 0);

  add("e", "in helpers", gale.outside - v8.outside);
  for (const [origin, cause, purposes] of SIMPLE) {
    for (const purpose of purposes) add(origin, cause, more(purpose));
  }
  // V8 reads one pointer to find an array's elements, and that counts among its loads.
  const lookups = gale.again[PURPOSE.elements] ?? 0;
  add("b", "the same array looked up again", lookups);
  add("d", "an array's elements are two steps away", more(PURPOSE.elements) - lookups);
  for (const purpose of PROGRAM) {
    const again = gale.again[purpose] ?? 0;
    add("b", `${purpose}, the same again`, again);
    add("p", purpose, more(purpose) - again);
  }
  for (const [purpose, name] of CHECKS) splitChecks(gale, v8, purpose, name, add);
  return { origins, causes };
}

/** Checks can be more, and each can cost more. */
function splitChecks(gale, v8, purpose, name, add) {
  const again = gale.again[purpose] ?? 0;
  const work = (gale.by[purpose] ?? 0) - again;
  const workInV8 = v8.by[purpose] ?? 0;
  const number = gale.checks[purpose] ?? 0;
  const numberInV8 = v8.checks[purpose] ?? 0;
  add("b", `${name}, the same again`, again);
  if (!number || !work) {
    // Parts of checks whose jump counts elsewhere.
    add("p", `${name} that only V8 does`, work - workInV8);
    return;
  }
  const cost = (work + again) / number;
  const costInV8 = numberInV8 ? workInV8 / numberInV8 : USUAL_CHECK;
  const needed = Math.min(work / cost, numberInV8);
  add("a", `${name} that V8 does not need`, work - needed * cost);
  add("d", `${name} cost more each`, needed * (cost - costInV8));
  add("p", `${name} that only V8 does`, needed * costInV8 - workInV8);
}
