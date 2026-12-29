// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The timed steps of each kind of workload. The amount of work is fixed: loops that run
// until a time is over collect garbage at other moments in a faster engine.

const OCTANE_RUNS = {
  Richards: 250,
  DeltaBlue: 150,
  Encrypt: 200,
  Decrypt: 16,
  RayTrace: 40,
  RegExp: 16,
  Splay: 250,
  NavierStokes: 16,
  PdfJS: 4,
  Mandreel: 4,
  Gameboy: 4,
  CodeLoadClosure: 64,
  CodeLoadJQuery: 16,
  Box2D: 8,
  Typescript: 5,
  zlib: 10,
};
const SPLAY_NODES = 8000;
const SPLAY_SETUPS = 400;

function loadScripts(vm, scripts) {
  for (const { url, text } of scripts) vm.run(text, url);
}

// Splay's latency score comes from all of its pauses, those of the setup included, so
// every part of the setup and every run is timed alone.
function splay(vm) {
  vm.run(`function __setup() {
    for (let i = 0; i < ${SPLAY_NODES / SPLAY_SETUPS}; i++) InsertNewNode();
  }`);
  return [
    {
      name: "setup",
      samples: SPLAY_SETUPS,
      setup: () => vm.run("splayTree = new SplayTree();"),
      run: () => vm.run("__setup();"),
    },
    {
      name: "Splay",
      samples: OCTANE_RUNS.Splay,
      run: () => vm.run("SplayRun();"),
      teardown: () => vm.run("SplayTearDown();"),
    },
  ];
}

function octane(vm, { scripts }) {
  vm.run("var print = __print, performance = { now: __now }, read, require;");
  loadScripts(vm, scripts);
  vm.run(`__print(JSON.stringify({ suite: BenchmarkSuite.suites.map((suite) => ({
    name: suite.name,
    reference: suite.reference,
    parts: suite.benchmarks.map(({ name }) => name),
  }))[0] }));`);
  vm.run("BenchmarkSuite.ResetRNG();");
  const { suite } = vm.reports;
  suite.runs = Object.fromEntries(suite.parts.map((name) => [name, OCTANE_RUNS[name] ?? 32]));
  if (suite.name === "Splay") return splay(vm);
  return suite.parts.map((name, index) => ({
    name,
    samples: 1,
    setup: () => {
      vm.run(`var __part = BenchmarkSuite.suites[0].benchmarks[${index}]; __part.Setup();`);
    },
    run: () => vm.run(`for (let i = 0; i < ${suite.runs[name]}; i++) __part.run();`, name + ".js"),
    teardown: () => vm.run("__part.TearDown();"),
  }));
}

function jetstream(vm, { scripts, benchmark }) {
  const { kind, iterations, args, deterministicRandom } = benchmark;
  const options = JSON.stringify({ ...args, iterationCount: iterations });
  const create = () => vm.run(`var __benchmark = new Benchmark(${options});`);
  const load = { name: "load", samples: 1, run: () => loadScripts(vm, scripts) };
  if (kind === "WSLBenchmark") {
    return [
      load,
      {
        name: "buildStdlib",
        samples: 1,
        setup: create,
        run: () => vm.finish("__benchmark.buildStdlib()"),
      },
      { name: "run", samples: 1, run: () => vm.finish("__benchmark.run()") },
    ];
  }
  const iteration = (index) => ({
    name: "iteration " + index,
    samples: 1,
    setup: () => {
      if (index === 0) {
        create();
        vm.finish("__benchmark.init?.()");
      }
      vm.finish("__benchmark.prepareForNextIteration?.()");
      if (deterministicRandom) vm.run("Math.random.__resetSeed();");
    },
    run: () => vm.finish(`__benchmark.runIteration(${index})`),
    teardown: () => {
      if (index === iterations - 1) vm.finish(`__benchmark.validate?.(${iterations})`);
    },
  });
  return [load, ...Array.from({ length: iterations }, (_, index) => iteration(index))];
}

function operations(vm, { scripts }) {
  loadScripts(vm, scripts);
  vm.run(`__print(JSON.stringify({ counts: Object.fromEntries(Object.keys(cases).map((name) =>
    [name, typeof counts === "undefined" ? 64000 : counts[name]])) }));`);
  return Object.entries(vm.reports.counts).map(([name, count]) => ({
    name,
    samples: 3,
    warmSamples: 1,
    run: () => vm.run(`cases.${name}(${count});`, name + ".js"),
  }));
}

export const STEPS = { octane, jetstream, operations };
