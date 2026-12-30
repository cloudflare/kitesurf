# Benchmarks of the engine alone

They run Wind in `workerd`, as Wasm with explicit bounds checks and the allocator of the shipped
core, and compare two builds of it.

| Suite        | Programs                                                               |
| ------------ | ---------------------------------------------------------------------- |
| `octane`     | the 15 benchmarks of Octane 2                                          |
| `jetstream`  | JetStream 3, without the workloads that need Wasm, workers or `Intl`   |
| `operations` | `operations/basic.js`, and groups of everyday operations on small data |

Bazel downloads Octane, JetStream and `workerd` at fixed versions (`MODULE.bazel`). Their files stay
in the download: some of Octane's are under the GPL and must not be copied into this repository.

## Compare two builds

```bash
git switch --detach <base>
node packages/wind/bench/workerd/bench.mjs --save-baseline
git switch <branch>
node packages/wind/bench/workerd/bench.mjs --warm
node packages/wind/bench/workerd/bench.mjs octane-richards operations-json --warm
```

The base needs this directory too. Without a saved baseline, the command only reports the times of
the current build. `bazel test //packages/wind/bench/workerd:octane` runs a suite once, as a check.

- **Cold** is the first run in a new process. **`--warm`** runs the workload in another instance
  first, so V8 has compiled the code, as for most sessions of a long-lived process.
- One test measures both builds on one machine, and the order changes with every run. `--pairs`
  repeats the test, usually on other machines.
- Every build does the same fixed amount of work (`steps.mjs`).

## Read the result

A row shows the median change over all pairs and in how many of them the new build was faster. It
counts as `faster` or `SLOWER` from 5% on, if three quarters of at least 24 pairs agree. Anything
else is noise. With this many rows, a few cross that line by chance, so repeat a run before you trust
one. Fewer pairs give no verdict: with 8, a build compared with itself had 69 such rows of 629.

Compare numbers from the same run only: machines differ more than builds do.

The last table has the size of the Wasm memory, and the live bytes at their peak. The size depends on
when the collector runs, so a difference below 5% says little; the live bytes are steadier.

## Native build

```bash
node packages/wind/bench/workerd/bench.mjs --native --save-baseline
node packages/wind/bench/workerd/bench.mjs --native
node packages/wind/bench/workerd/bench.mjs --native octane-richards operations-json
node packages/wind/bench/workerd/bench.mjs --native --v8 octane
bazel test --config=bazelflare //packages/wind/bench/native:octane
```

The native binary (`//packages/wind/bench:wind_bench_native`) is built with `opt-level=3`, fat LTO,
one codegen unit, plain x86-64 and `wind::SmallAlloc` instead of Wasm with bounds checks and
`SwapAlloc`. `wind::SmallAlloc` is a thread-local size-class slab allocator for allocations up to
96 bytes (12 uniform 8-byte classes of 512-byte pages packed into plain 16-byte-aligned 4 KiB
`std::alloc::System` chunks), leaving larger blocks and their `realloc` to `std::alloc::System`;
the `wind` library crate does not install a global allocator, so a program that embeds Wind natively
must set `wind::SmallAlloc` as its `#[global_allocator]` itself to get it. Standalone native x86-64 LTO builds should pass
`-Cllvm-args=-tail-dup-pred-size=2000`, `-Cllvm-args=-tail-dup-succ-size=2000`,
`-Cllvm-args=-tail-dup-indirect-size=40` and `-Cllvm-args=-tail-dup-size=20` so LLVM copies the
dispatch block into the handlers instead of one shared jump for every opcode.
`bazel test --config=bazelflare //packages/wind/bench:dispatch_test` checks that the built binary
keeps those per-handler indirect jumps.

- There is no `--warm` mode: there is no compiler to warm up, and every workload runs in a fresh
  process.
- Step times are measured inside the native process around script evaluation and promise draining,
  excluding pipe I/O.
- The memory table reports peak resident memory (`VmHWM` from `/proc/<pid>/status`) instead of Wasm
  memory size and live bytes.
- `--native --v8` compares native Wind against V8 without its JIT (`--jitless`, from Bazel's
  Node toolchain) on the same machine, prints V8's version and omits V8 from the memory table
  because Node's own footprint dominates its RSS.
