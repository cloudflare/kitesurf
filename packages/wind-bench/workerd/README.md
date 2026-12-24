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
