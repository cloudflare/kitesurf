# gale-bench

Measures and checks Gale, the JIT in `packages/wind/src/vm/gale` whose compiled code is used by the
next visit. A visit runs Wind and Wave's DOM in one Wasm module (`packages/gale-engine`), without layout and
paint. The same visit in V8 on the same DOM is the target.

```bash
bazel run --config=bazelflare //packages/gale-bench:stage   # engine and apps -> dist/
node check.mjs [WORKLOAD...]     # everything that must hold; exits with an error on any difference
node bench.mjs [WORKLOAD...]     # the whole loop as tables, also in dist/bench.json; run it alone
node ab.mjs OLD.wasm [WORKLOAD...]    # OLD.wasm against dist/gale.wasm on bazelflare; HERE=1 for local
node side/side.mjs FILE.js            # V8's machine code next to Gale's, see side/README.md
node record.mjs NAME URL [HOST...]    # saves a page under rec/, which git ignores
bazel test --config=bazelflare //packages/gale-bench:all     # the checks that need no recording
```

`ENGINE` names another engine file for `check.mjs`'s small scripts. `ROUNDS`, `COUNTS`, `COUNT` and
`JOBS` are explained at the top of each program.

## The loop

1. A first visit records: `engine.realm({ learn: true })`, then `engine.record()`.
2. `compile(module, build, records)` turns one or more records into a Wasm module and link data.
3. A next visit takes them in: `engine.realm({ code })`.

Wind compiles most functions when they are first called, here as in production from 512 bytes on
(`lazy` in `realm`). A function that has compiled code is called without that: it gets its bytecode
only for a fallback, a refused call, or an instruction that the engine does for it, such as making a
closure. `compile` and the visits need the same setting, or functions are not found again.

The engine stores nothing. The embedder keeps records and code, by engine build and per customer: a
record can tell what a page did, and code runs with full access to the engine's memory, so nobody else
may be able to change it. `cases/mismatch.mjs` shows what happens when code does not fit: another
engine build is refused, and a function whose place or content changed runs in the interpreter.

## Rules

- Never tune anything on a workload that is marked `heldOut` in `lib/workloads.mjs`.
- No case for a particular site or framework in the engine.
- Site scripts run only without a network. `lib/offline.mjs` checks that before every visit.
- Times are with explicit bounds checks for Wasm, as in production.
