exports_files(["JetStreamDriver.js"])

# Most of the archive belongs to workloads that need WebAssembly, which nothing here runs.
filegroup(
    name = "files",
    srcs = glob(
        [
            "utils/StartupBenchmark.js",
            "workloads/**",
        ],
        exclude = [
            "workloads/*-wasm/**",
            "workloads/*/dist/*.map",
            "workloads/**/node_modules/**",
            "workloads/Dart/**",
            "workloads/dotnet/**",
            "workloads/transformersjs/**",
        ],
    ),
    visibility = ["//visibility:public"],
)
