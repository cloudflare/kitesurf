"""Shard the pinned Test262 archive for Wind's runner."""

def _impl(ctx):
    python = ctx.attr._python[platform_common.ToolchainInfo].py3_runtime
    driver = ctx.file._driver
    revision = ctx.attr.revision
    runner = ctx.executable._runner
    shared = ctx.actions.declare_file(ctx.label.name + "/shared.zip")
    shards = [ctx.actions.declare_file("%s/%d.zip" % (ctx.label.name, i)) for i in range(ctx.attr.shards)]
    ctx.actions.run(
        executable = python.interpreter,
        inputs = depset([driver, ctx.file._archive], transitive = [python.files]),
        arguments = ["-I", driver.path, "split", revision, ctx.file._archive.path, shared.path] + [s.path for s in shards],
        outputs = [shared] + shards,
        mnemonic = "Test262Split",
        progress_message = "Partitioning Test262 into %d shards" % len(shards),
        toolchain = None,
    )

    reports = []
    for i, shard in enumerate(shards):
        out = ctx.actions.declare_file("%s/%d.json" % (ctx.label.name, i))
        ctx.actions.run(
            executable = python.interpreter,
            inputs = depset([driver, runner, shared, shard], transitive = [python.files]),
            arguments = ["-I", driver.path, "run", revision, runner.path, shared.path, shard.path, out.path],
            outputs = [out],
            mnemonic = "Test262Run",
            progress_message = "Test262 shard %d/%d" % (i + 1, len(shards)),
            toolchain = None,
        )
        reports.append(out)
    # Tests are spread over the shards by hash, so the first few are a fair sample of the suite.
    return [
        DefaultInfo(files = depset(reports)),
        OutputGroupInfo(quick = depset(reports[:ctx.attr.quick_shards])),
    ]

test262_results = rule(
    implementation = _impl,
    attrs = {
        "shards": attr.int(mandatory = True),
        "quick_shards": attr.int(mandatory = True),
        "revision": attr.string(mandatory = True),
        "_driver": attr.label(default = ":test262.py", allow_single_file = True),
        "_archive": attr.label(default = "@test262//file", allow_single_file = True),
        "_runner": attr.label(default = "//packages/wind:wind_test262", executable = True, cfg = "exec"),
        "_python": attr.label(default = "@rules_python//python:current_py_toolchain", cfg = "exec"),
    },
)
