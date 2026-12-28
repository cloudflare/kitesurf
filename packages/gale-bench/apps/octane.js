// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Goes before one test of Octane, in place of Octane's own harness. The tests check their results
// themselves and throw or call `alert` when one is wrong.

var __octane;
globalThis.BenchmarkSuite = function () {};
globalThis.Benchmark = function (name, warmUp, deterministic, iterations, run, setup) {
  __octane = { run: run, setup: setup };
};
globalThis.alert = function (message) {
  throw new Error(message);
};
// What the test computed, where it leaves something to look at.
function __result() {
  var out = [];
  if (typeof FluidField === "function") {
    var density = solver.getDens();
    for (var i = 0; i < density.length; i += 97) out.push(density[i].toFixed(9));
  }
  if (typeof MakeNewWorld === "function") {
    var scene = MakeNewWorld();
    for (var step = 0; step < 20; step++) scene.Step(1 / 60, 10, 3);
    for (var body = scene.GetBodyList(); body; body = body.GetNext()) {
      out.push(body.GetPosition().x.toFixed(6), body.GetPosition().y.toFixed(6));
    }
  }
  return "ok " + out.join();
}
var __bench = {
  run: function (rounds) {
    if (__octane.setup) __octane.setup();
    for (var i = 0; i < rounds; i++) __octane.run();
    return __result();
  },
};
