node packages/wind/bench/workerd/bench.mjs --save-baseline
node packages/wind/bench/workerd/bench.mjs --warm
node packages/wind/bench/workerd/bench.mjs octane-richards operations-json --warm
the current build. `bazel test //packages/wind/bench/workerd:octane` runs a suite once, as a check.
