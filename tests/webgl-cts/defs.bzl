"""Declare cacheable Khronos WebGL 1 & 2 Conformance Test Suite buckets and gates."""

load("@aspect_rules_js//js:defs.bzl", "js_run_binary", "js_test")
load("//bazel:executors.bzl", "E2E")
load("//bazel:paths.bzl", "bin_relative", "exec_path")

def webgl_cts_bucket(
        name,
        version,
        prefixes,
        shard = "0/1",
        engines = 2,
        timeout_ms = 10000,
        exec_properties = E2E):
    """Run one hermetic WebGL CTS bucket against //packages/engine:dist."""
    package = native.package_name()
    out_file = name + "/results.json"
    args = [
        "--cts-list",
        exec_path("@webgl_cts//:00_test_list.txt"),
        "--dist",
        bin_relative("packages/engine/dist"),
        "--out",
        bin_relative("%s/%s" % (package, out_file)),
        "--bucket",
        name,
        "--version",
        str(version),
        "--shard",
        shard,
        "--timeout",
        str(timeout_ms),
        "-j",
        str(engines),
    ]
    for prefix in prefixes:
        args.extend(["--prefix", prefix])

    js_run_binary(
        name = name,
        tool = "//scripts:webgl_cts_bucket",
        copy_srcs_to_bin = False,
        srcs = [
            "@webgl_cts//:00_test_list.txt",
            "@webgl_cts//:tests",
            "//packages/engine:assets",
            "//packages/engine:dist",
        ],
        outs = [out_file],
        args = args,
        exec_properties = exec_properties,
        # Local scheduling cap only; not part of the remote action cache key.
        resource_set = "cpu_4",
        mnemonic = "WebglCtsBucket",
        progress_message = "WebGL %d CTS %s" % (version, name),
    )

def webgl_cts_sharded(name, version, prefixes, shards, **kwargs):
    """Declare `shards` deterministic buckets for one category group and return their names."""
    names = []
    for idx in range(shards):
        bucket_name = "%s_%d" % (name, idx)
        webgl_cts_bucket(
            name = bucket_name,
            version = version,
            prefixes = prefixes,
            shard = "%d/%d" % (idx, shards),
            **kwargs
        )
        names.append(bucket_name)
    return names

def webgl_cts_buckets(version, specs, **kwargs):
    """Declare single-shard buckets from `(name, prefixes)` pairs and return their names."""
    names = []
    for name, prefixes in specs:
        webgl_cts_bucket(
            name = name,
            version = version,
            prefixes = prefixes,
            **kwargs
        )
        names.append(name)
    return names

def webgl_cts_merge(name, buckets, versions):
    """Merge bucket results, verify 100% CTS list coverage, and emit report + summary."""
    package = native.package_name()
    out_json = name + "/report.json"
    out_summary = name + "/summary.txt"
    bucket_outs = [":%s/results.json" % bucket for bucket in buckets]
    args = [
        "--cts-list",
        exec_path("@webgl_cts//:00_test_list.txt"),
        "--out-json",
        bin_relative("%s/%s" % (package, out_json)),
        "--out-summary",
        bin_relative("%s/%s" % (package, out_summary)),
    ]
    for version in versions:
        args.extend(["--version", str(version)])
    for out in bucket_outs:
        args.extend(["--bucket", exec_path(out)])

    js_run_binary(
        name = name,
        tool = "//scripts:webgl_cts_merge",
        copy_srcs_to_bin = False,
        srcs = [
            "@webgl_cts//:00_test_list.txt",
            "@webgl_cts//:tests",
        ] + bucket_outs,
        outs = [out_json, out_summary],
        args = args,
        mnemonic = "WebglCtsMerge",
        progress_message = "Merging WebGL CTS report (%s)" % name,
    )

def webgl_cts_gate(name, merged):
    """Test target that passes only when every page in `merged` passed."""
    report = ":%s/report.json" % merged
    summary = ":%s/summary.txt" % merged
    js_test(
        name = name,
        size = "small",
        args = [
            "--report",
            "$(rootpath %s)" % report,
            "--summary",
            "$(rootpath %s)" % summary,
        ],
        data = [report, summary],
        entry_point = "//scripts:webgl_cts_gate",
    )
