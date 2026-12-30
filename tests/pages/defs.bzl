"""Compare recorded pages in Kitesurf with pinned Chrome, a shard of pages for each action."""

load("@aspect_rules_js//js:defs.bzl", "js_run_binary", "js_test")
load("//bazel:executors.bzl", "WPT")
load("//bazel:paths.bzl", "bin_relative", "exec_path")

_CHROME = "@chrome_headless_shell//:chrome-headless-shell"
_LIBRARY = "@chrome_libs//:lib/libnss3.so"

def _shard(name, browser, archives, srcs, args, runs):
    js_run_binary(
        name = name,
        tool = ":shard",
        srcs = archives + srcs,
        copy_srcs_to_bin = False,
        out_dirs = [name + ".out"],
        args = [
            "--browser",
            browser,
            "--runs",
            str(runs),
            "--out",
            bin_relative("%s/%s.out" % (native.package_name(), name)),
        ] + args + [exec_path(archive) for archive in archives],
        exec_properties = WPT,
        mnemonic = "Pages" + browser.capitalize(),
        progress_message = "%s pages %%{label}" % browser,
        tags = ["manual"],
    )

def _compare(name, chrome, kitesurf, archives):
    js_run_binary(
        name = name,
        tool = ":compare",
        srcs = archives + [":" + chrome, ":" + kitesurf, ":commit"],
        copy_srcs_to_bin = False,
        outs = [name + ".json"],
        args = [
            "--chrome",
            bin_relative("%s/%s.out" % (native.package_name(), chrome)),
            "--kitesurf",
            bin_relative("%s/%s.out" % (native.package_name(), kitesurf)),
            "--out",
            bin_relative("%s/%s.json" % (native.package_name(), name)),
            "--commit-file",
            bin_relative("%s/commit.txt" % native.package_name()),
            "--expect",
            str(len(archives)),
        ] + [arg for archive in archives for arg in ["--archive", exec_path(archive)]],
        exec_properties = WPT,
        mnemonic = "PagesCompare",
        progress_message = "compare pages %{label}",
        tags = ["manual"],
    )

def _gate(name, reports, archives):
    js_test(
        name = name,
        size = "small",
        args = ["--gate", "--expect", str(len(archives))] + [
            arg
            for archive in archives
            for arg in ["--archive", "$(rootpath %s)" % archive]
        ] + [
            arg
            for report in reports
            for arg in ["--report", "$(rootpath :%s)" % report]
        ],
        data = [":capture"] + archives + [":" + report for report in reports],
        entry_point = "compare.mjs",
        tags = ["manual"],
    )

def page_shards(name, archives, pages_per_shard = 20, chrome_runs = 3, gate = "gate"):
    """Chrome's results do not depend on the engine, so an engine change replays only Kitesurf."""
    reports = []
    compares = []
    for start in range(0, len(archives), pages_per_shard):
        pages = archives[start:start + pages_per_shard]
        shard = "%s_%d" % (name, start // pages_per_shard)
        _shard(shard + "_chrome", "chrome", pages, [
            _CHROME,
            _LIBRARY,
            "@chrome_headless_shell//:files",
            "@chrome_libs//:files",
            "//packages/engine:fonts",
        ], [
            "--chrome",
            exec_path(_CHROME),
            "--chrome-library",
            exec_path(_LIBRARY),
            "--fonts",
            "../../../packages/engine/public/fonts",
        ], chrome_runs)
        _shard(shard + "_kitesurf", "kitesurf", pages, [
            "//packages/engine:assets",
            "//packages/engine:dist",
        ], [
            "--dist",
            bin_relative("packages/engine/dist"),
        ], 1)
        _compare(shard + "_compare", shard + "_chrome", shard + "_kitesurf", pages)
        compares.append(shard + "_compare")
        reports += [shard + "_chrome", shard + "_kitesurf"]
    _gate(gate, compares, archives)
    native.filegroup(name = name, srcs = reports, tags = ["manual"])
