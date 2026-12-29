"""Transitions a native rust_binary to release optimization with fat LTO so
benchmark binaries stay optimized even under default fastbuild builds."""

def _opt_lto_transition_impl(_settings, _attr):
    return {
        "//command_line_option:compilation_mode": "opt",
        "@rules_rust//rust/settings:codegen_units": 1,
        "@rules_rust//rust/settings:lto": "manual",
    }

_opt_lto_transition = transition(
    implementation = _opt_lto_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:compilation_mode",
        "@rules_rust//rust/settings:codegen_units",
        "@rules_rust//rust/settings:lto",
    ],
)

def _opt_rust_binary_impl(ctx):
    target = ctx.attr.binary[0]
    src = target[DefaultInfo].files_to_run.executable
    out = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.symlink(output = out, target_file = src, is_executable = True)
    runfiles = ctx.runfiles(files = [out]).merge(target[DefaultInfo].default_runfiles)
    return [
        DefaultInfo(
            executable = out,
            files = depset([out]),
            runfiles = runfiles,
        ),
    ]

opt_rust_binary = rule(
    implementation = _opt_rust_binary_impl,
    attrs = {
        "binary": attr.label(
            cfg = _opt_lto_transition,
            executable = True,
            mandatory = True,
        ),
    },
    executable = True,
)
