"""Wraps a host rust_test so @crates third-party dependencies build at opt-level=2."""

_FLAGS = [
    "external/rules_rust++crate+crates__@-Copt-level=2",
    "external/rules_rust++crate+crates__@-Cdebug-assertions=on",
]

def _opt_deps_transition_impl(settings, _attr):
    if settings["//command_line_option:compilation_mode"] == "opt":
        return {}
    existing = list(settings["@rules_rust//rust/settings:per_crate_rustc_flag"])
    for flag in _FLAGS:
        if flag not in existing:
            existing.append(flag)
    return {"@rules_rust//rust/settings:per_crate_rustc_flag": existing}

_opt_deps_transition = transition(
    implementation = _opt_deps_transition_impl,
    inputs = [
        "//command_line_option:compilation_mode",
        "@rules_rust//rust/settings:per_crate_rustc_flag",
    ],
    outputs = ["@rules_rust//rust/settings:per_crate_rustc_flag"],
)

def _opt_deps_test_impl(ctx):
    dep = ctx.attr.test[0]
    src = dep[DefaultInfo].files_to_run.executable
    out = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.symlink(output = out, target_file = src, is_executable = True)
    runfiles = ctx.runfiles(files = [src]).merge(dep[DefaultInfo].default_runfiles)
    providers = [
        DefaultInfo(
            executable = out,
            runfiles = runfiles,
        ),
    ]
    if RunEnvironmentInfo in dep:
        providers.append(dep[RunEnvironmentInfo])
    return providers

opt_deps_test = rule(
    implementation = _opt_deps_test_impl,
    test = True,
    attrs = {
        "test": attr.label(
            cfg = _opt_deps_transition,
            executable = True,
            mandatory = True,
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)