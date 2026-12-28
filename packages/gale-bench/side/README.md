# side: the same JavaScript as machine code of V8 and of Gale

```bash
bazel run --config=bazelflare //packages/gale-bench:stage_engine   # the engine -> dist/gale.wasm
node side/side.mjs FILE.js                    # hot functions: counts, and why Gale needs more
node side/side.mjs FILE.js FUNCTION --code    # one function, with both machine codes
node side/side.mjs FOLDER --out numbers.json  # all files of a folder, numbers into a file
node side/side.mjs FILE.js --build A.wasm --build B.wasm   # two engines next to each other
```

`FILE.js` defines `run()`, which does the work and returns something to compare. Put the work into
functions that `run()` calls: `run()` itself has compiled code only if it does more than 3% of it.

It needs Docker and about 1 GB for the first run, which fetches Node and builds QEMU. Both stay in
`~/.cache/kitesurf-gale-side`. It stops when less than `MIN_FREE_GB` (13) of disk are free.

## How to read it

All numbers are instructions for x86-64, for one call of the function.

- **in what it calls**: V8's built-ins, or the engine's helpers in Wasm.
- **by purpose**: each instruction of the function has exactly one purpose.
- **why**: the difference, split by origin. The parts add up to it.

| Origin |                                                                                |
| ------ | ------------------------------------------------------------------------------ |
| a      | Gale lacks a fact that V8 has, such as the type of a field                     |
| b      | Gale knew it and did it anyway, also what a loop finds out again in each round |
| c      | V8 makes more of Wasm than of JavaScript: bounds checks, values on the stack   |
| d      | Wind's layout: numbers in place of addresses, elements two loads away          |
| e      | work in a helper of the engine                                                 |
| p      | the program itself; below zero where V8 has work that Gale does not have       |

With `--code`, each line says how often it ran, what it is for, and its place: the source for V8, the
offset in the function's Wasm for Gale. `leaves:` is the reason for which V8 gives up the code there.

`--json` and `--out` give a list with one entry for each file. `gale` and `v8` in `functions` are for
one call, so multiply by `calls`. `causes` holds the lines below each origin. `others` is code of the
page that was not looked at, and `regions` all work by whose code it is.

## How far to trust it

- **Counts are exact** for a function's own code. They come from QEMU, which counts each block of one
  call of `run()` after warming up. Of three calls, V8 counts with the cheapest and Gale with the middle one.
- **Work in helpers** is exact for short runs. Of long ones, evenly spread parts are followed and scaled up.
- **Instructions are not time.** Measure cycles on real hardware before you decide by a small difference.
- **Purposes** come from the addresses and comparisons in the code, and V8's instructions are matched
  to its graph by what fits best. Single lines can be wrong.
- **The split into origins follows rules** (`origins.mjs`). It shows where to look and is no measurement.
- Gale learns for up to 1.5 seconds, so its code can differ a little between runs. `run()` must do the same in each call.
- A line that begins with `!!!` means that the numbers of this file mean little, for example because
  V8 called a function too seldom to make its final code. Let `run()` do more then.

## Unlike production

- V8's built-ins are far from the compiled code (`--no-short-builtin-calls`): QEMU cannot move them.
- V8 compiles earlier than usual and not in the background. The code is the same.
- Gale's functions go to TurboFan when they are first called, and V8 does not inline Wasm functions.
- There is one page, no document, and the CPU is QEMU's EPYC-Milan.

## Another version of V8

The first line of `V8_VERSIONS` in `setup.mjs` is production's. Put a new line in front of it, with a
build of Node from the [list of canaries](https://nodejs.org/download/v8-canary/index.json) and the
checksum from its `SHASUMS256.txt`. Then run the test with known counts, which will ask for the new count:

```bash
bazel run --config=bazelflare //packages/gale-bench:side_count_test
```

`--v8 14.6` looks at another version of the list. When a count is far off, or most purposes are
"calculation and branches", V8 prints something in another way: see `machine-code.mjs` and `align.mjs`.

## Files

`side.mjs` is the program, `compare.mjs` the order of the work, `setup.mjs` Node, QEMU and Docker,
`gale.mjs` learns and compiles, `linux/` runs in the container. `trace.mjs`, `machine-code.mjs` and
`wasm.mjs` read what came out, `attribute.mjs` joins it, `purposes.mjs` and `wasm-purposes.mjs` say
what instructions are for, `origins.mjs` splits the difference, and `report.mjs` prints it.
