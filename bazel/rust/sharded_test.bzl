"""Sharded Rust libtest wrapper preserving CrateInfo for clippy and rustfmt.
Builds the underlying rust_test as a private manual target and runs it via sharded_test.sh."""

load("@rules_rust//rust:defs.bzl", "rust_common", "rust_test")

def _sharded_rust_test_impl(ctx):
    target = ctx.attr.target
    binary = ctx.executable.target
    runner = ctx.file._runner
    launcher = ctx.actions.declare_file(ctx.label.name + ".sh")
    ctx.actions.write(
        output = launcher,
        is_executable = True,
        content = "#!/bin/sh\nexec bash './%s' './%s' \"$@\"\n" % (
            runner.short_path,
            binary.short_path,
        ),
    )
    runfiles = ctx.runfiles(files = [runner, binary]).merge(
        target[DefaultInfo].default_runfiles,
    )
    providers = [
        DefaultInfo(
            executable = launcher,
            files = depset([launcher]),
            runfiles = runfiles,
        ),
        target[rust_common.crate_info],
    ]
    if rust_common.dep_info in target:
        providers.append(target[rust_common.dep_info])
    if RunEnvironmentInfo in target:
        providers.append(target[RunEnvironmentInfo])
    return providers

_sharded_rust_test = rule(
    implementation = _sharded_rust_test_impl,
    attrs = {
        "target": attr.label(
            mandatory = True,
            executable = True,
            cfg = "target",
            providers = [rust_common.crate_info],
        ),
        "crate_features": attr.string_list(),
        "rustc_flags": attr.string_list(),
        "_runner": attr.label(
            default = Label("//bazel/rust:sharded_test.sh"),
            allow_single_file = True,
        ),
    },
    test = True,
)

def sharded_rust_test(name, shard_count, **kwargs):
    if shard_count < 1:
        fail("shard_count must be >= 1, got %d" % shard_count)
    if shard_count == 1:
        rust_test(name = name, **kwargs)
        return

    bin_name = name + "_bin"
    tags = list(kwargs.pop("tags", []))
    bin_tags = tags if "manual" in tags else tags + ["manual"]
    wrapper_kwargs = {
        "shard_count": shard_count,
        "tags": tags,
        "crate_features": kwargs.get("crate_features", []),
        "rustc_flags": kwargs.get("rustc_flags", []),
    }
    for attr_name in ("args", "flaky", "local", "size", "timeout", "visibility"):
        if attr_name in kwargs:
            wrapper_kwargs[attr_name] = kwargs.pop(attr_name)
    if "exec_properties" in kwargs:
        wrapper_kwargs["exec_properties"] = kwargs["exec_properties"]

    rust_test(
        name = bin_name,
        tags = bin_tags,
        visibility = ["//visibility:private"],
        **kwargs
    )
    _sharded_rust_test(
        name = name,
        target = ":" + bin_name,
        **wrapper_kwargs
    )
