"""Compare recorded pages in Kitesurf with pinned Chrome, a shard of pages for each action."""

load("@aspect_rules_js//js:defs.bzl", "js_run_binary")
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

def page_shards(name, archives, pages_per_shard = 20, chrome_runs = 3):
    """Chrome's results do not depend on the engine, so an engine change replays only Kitesurf."""
    reports = []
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
        reports += [shard + "_chrome", shard + "_kitesurf"]
    native.filegroup(name = name, srcs = reports, tags = ["manual"])
