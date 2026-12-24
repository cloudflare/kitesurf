# Wind benchmarks in workerd (reference, not wired up)

These files are the driver we measure Wind with. They are here to be read and copied from: paths
and engine names belong to another harness, and no Bazel target uses them yet.

- `bench.mjs` runs the pairs: base and change take turns on one machine, rivals run natively.
- `workerd-run.mjs` writes the config, starts `workerd bench --no-startup --format json --output`,
  reads the samples and the peak memory (`VmHWM`), and can profile with `--prof` in `v8Flags`.
- `wbench.js` is the Worker. It registers one case per small operation, Octane benchmark or
  JetStream iteration, always with `warmup: 0, batch: 1, minTime: 0` and a fixed sample count.
- `workload-config.mjs` holds the iteration counts, `rival-wrap.mjs` gives native engines the same.
- `run.mjs` is the older runner on Node, still needed to read machine code.

Measured with workerd 1.20261217.1 (V8 16.0.141.12):

- `warmup` is a time in milliseconds, not a count: `warmup: 1` made 1,023 calls of a fast function.
- `setup` and `teardown` run once per sample, not once per case.
- Clocks inside the Worker advance in steps of 1 ms, `precise_timers` makes that 3 ms. The command
  times each case from outside in nanoseconds, with about 117 ns of overhead taken off.
- The trap handler is off in this release, so bounds checks are explicit. The flag
  `--wasm-enforce-bounds-checks` is passed as a guard and changes nothing today.
- Exceptions of Wasm (exnref) need no flag. `limits = (memoryMb = 0)` allows at least 450 MiB.
- Lazy Liftoff comes first and TurboFan follows in the background, so the first iterations are slow.
  A warm run needs a throwaway pass in a second instance of the same `WebAssembly.Module`.
- Every process spends about one second on calibration cases of the command.
- The release has no disassembler: `--print-wasm-code` prints sizes only.
- `handlers.mjs` runs in Node only: it samples the interpreter loop with `--prof`, reads V8's machine
  code of that function with its jump table, and prints time and instructions per opcode. It needs
  a build with names, `OPCODES` set to the opcode names in order, and a runner next to it.

## The comparison with QuickJS and JavaScriptCore

`scripts/` and the files next to this one are the whole of it, as they run today. They expect our
folder layout, so take them as a pattern: paths, locks and the choice of a worktree need a change.

- `scripts/build.sh NAME COMMIT` builds one commit with `lib.rs` and `BUILD.bazel.example` as the
  package around the engine, with the allocator of that commit.
- `scripts/ab.sh LOG REPETITIONS KERNELS ENGINES` writes the Bazel package with one test per
  program and starts it with `--runs_per_test`. Each run gets one machine, the engines take turns
  on it, and pairs are only made within one run. `octane`, `js` and `builtins` name the suites.
- `NAME@warm` as an engine is a second instance of the same module after one pass.
- `scripts/pairs.py LOG BASE OTHER...` prints the median of the changes within the pairs and how
  many pairs were won. `mem.py` compares peaks, `behind.py LOG ENGINE RIVAL` lists what is slower.
- The rivals run natively with the same number of iterations (`rival-wrap.mjs`, `qjsrun.js`,
  `jscrun.js`), and only in new processes.

Rivals: QuickJS `d73189dd` as built for zoo.js.org; JavaScriptCore 331443@main from
webkitgtk.org/jsc-built-products/x86_64/release (bundles stay there for about a month), started
with `--useJIT=0`; workerd 1.20261217.1.

## Sharing one machine between many worktrees

`scripts/checks.sh` is what every task runs instead of Bazel itself. The folder `WIND_WORK` holds
the worktrees of the tasks and these shared ones, which are made once and stay loaded:

- `lanes/check-1` to `check-4`: lint takes 4, 1, 2, 3 in this order, tests take 2, 3, 4, so a check
  of one minute never waits behind tests on all places. `lanes/*-line.lock` keeps the order of arrival.
- `base`, `weak`, `place-3`, `place-4`: one measurement each, about 650 MB of memory per place.
- `update`, `roots`, `build-3`, `build-4`: `scripts/build.sh` builds the engines there.

The state of a task, uncommitted edits included, becomes a commit that no branch names
(`snapshot`). The same content always has the same hash, so an engine is built once and reused.
