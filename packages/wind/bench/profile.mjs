// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Turns stack samples into time or bytes per function and per part of the engine.

// The innermost frame that matches decides, so a part must come before the parts that call it.
const AREAS = [
  ["gc", /::gc::|collect_garbage/],
  ["regexp", /^regress::|::regexp/],
  ["json", /::json/],
  ["parser", /::parser::/],
  ["compiler", /::compiler::|::code_store::/],
  ["realm", /::realm::/],
  ["bigint", /bigint/i],
  ["proxy", /::proxy/],
  ["async", /::promise|::async_gen/],
  ["generator", /::generator|::iter_gen/],
  ["collections", /::collections|::ordered/],
  ["typed array", /::typed_array|::array_buffer|::data_view/],
  ["array", /::builtins::(array|sort)/],
  ["string", /::builtins::string|::string::/],
  ["object", /::builtins::(object|reflect)/],
  ["other builtins", /::builtins::/],
  ["shape", /::shape::/],
  ["property", /::vm::(property|ic|inherited|global)/],
  ["call", /::vm::(call|frame|construct)/],
  ["heap", /::heap::/],
  ["interpreter", /::vm::/],
];
const LIBRARY =
  /^<?(alloc|core|std|hashbrown|smallvec|dlmalloc|rustc_hash)\b|__rust|^__rdl|^hooked_|^mem(cpy|set|move)$/;

// Drops the module name, crate hashes and the numbers of duplicated functions.
const clean = (name) =>
  name.replace(/^wind_bench\.wasm\./, "").replace(/\[[0-9a-f]+\]|::h[0-9a-f]{16}$/g, "");

/** Keeps the samples inside Wind and drops Node's own work.
 * @param {object} profile a V8 .cpuprofile
 * @returns {{stack: string[], weight: number}[]} innermost frame first */
export function cpuSamples(profile) {
  const nodes = new Map(profile.nodes.map((node) => [node.id, node]));
  const parents = new Map();
  for (const node of profile.nodes) {
    for (const child of node.children ?? []) parents.set(child, node.id);
  }
  const weights = new Map();
  profile.samples.forEach((id, index) => {
    weights.set(id, (weights.get(id) ?? 0) + profile.timeDeltas[index]);
  });
  const samples = [];
  for (const [id, weight] of weights) {
    const stack = [];
    for (let at = id; at !== undefined; at = parents.get(at)) {
      const { url, functionName } = nodes.get(at).callFrame;
      if (url.startsWith("wasm:")) stack.push(functionName);
    }
    if (stack.length) samples.push({ stack, weight });
  }
  return samples;
}

/** @param {{stack: string[], weight: number}[]} samples innermost frame first
 * @returns {{total: number, areas: object, self: object, owner: object}} `owner` counts library
 * code, such as a growing vector, as part of the engine function that called it */
export function summarize(samples) {
  const areas = {};
  const self = {};
  const owner = {};
  let total = 0;
  const add = (table, key, weight) => (table[key] = (table[key] ?? 0) + weight);
  for (const { stack, weight } of samples) {
    const names = stack.map(clean);
    total += weight;
    add(self, names[0] ?? "(none)", weight);
    add(owner, names.find((name) => !LIBRARY.test(name)) ?? "(library)", weight);
    let area = "other";
    for (const name of names) {
      const match = AREAS.find(([, pattern]) => pattern.test(name));
      if (!match) continue;
      [area] = match;
      break;
    }
    add(areas, area, weight);
  }
  return { total, areas, self, owner };
}

/** Averages profiles so that every workload counts the same, however long it runs.
 * @param {object[]} summaries @param {"areas" | "self" | "owner"} table
 * @returns {[string, number][]} percentages, largest first */
export function average(summaries, table) {
  const sums = new Map();
  for (const summary of summaries) {
    for (const [key, weight] of Object.entries(summary[table])) {
      sums.set(key, (sums.get(key) ?? 0) + (100 * weight) / summary.total / summaries.length);
    }
  }
  return [...sums].sort((a, b) => b[1] - a[1]);
}
