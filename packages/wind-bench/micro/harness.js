// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runs before each group of small operations, on Wind and on V8. A group calls `setup` once with
// the data its operations share, then `op` for each operation: its body runs in a loop with the
// counter `i`, and leaves its result in `r` so that no engine can skip the work.
/* oxlint-disable no-unused-vars, no-new-func -- The groups and the runner use these names. */

var __shared = "";
var __ops = [];
function setup(source) {
  __shared = source;
}
function op(name, body, before) {
  __ops.push({ name: name, body: body, before: before || "", count: 1, best: Infinity });
}

async function __runOps(only) {
  var SAMPLE_MS = 4;
  // One operation alone is run for a profile, which needs more time than a measurement.
  var SAMPLES = only ? 150 : 5;
  var chosen = __ops.filter(function (entry) {
    return !only || entry.name === only;
  });
  // The first pass finds how often to repeat each operation. It also runs all of them before any
  // is timed, so that the order of the operations matters less.
  for (var entry of chosen) {
    var kind = /\bawait\b/.test(entry.body) ? "async function" : "function";
    var loop = "for (let i = 0; i < n; i++) {" + entry.body + "}";
    var source = "let r;" + entry.before + ";return " + kind + " (n) {" + loop + "return r;}";
    entry.run = new Function(__shared + ";" + source)();
    for (;;) {
      var start = __now();
      await entry.run(entry.count);
      var elapsed = __now() - start;
      if (elapsed >= SAMPLE_MS) break;
      entry.count *= elapsed < SAMPLE_MS / 8 ? 8 : 2;
    }
  }
  var ops = {};
  for (var sample = 0; sample < SAMPLES; sample++) {
    for (var timed of chosen) {
      var before = __now();
      await timed.run(timed.count);
      timed.best = Math.min(timed.best, ((__now() - before) * 1e6) / timed.count);
      ops[timed.name] = timed.best;
    }
  }
  __print(JSON.stringify({ times: [], ops: ops }));
}
