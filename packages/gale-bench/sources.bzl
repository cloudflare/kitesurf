"""Benchmark sources from GitHub, at a pinned commit and with a pinned hash per file."""

_URL = "https://raw.githubusercontent.com/{repository}/{commit}/{path}"

_BUILD = """
filegroup(
    name = "files",
    srcs = glob(["**"], exclude = ["*.bazel"]),
    visibility = ["//visibility:public"],
)
"""

def _impl(ctx):
    for path, sha256 in ctx.attr.files.items():
        ctx.download(
            output = path,
            sha256 = sha256,
            url = _URL.format(
                commit = ctx.attr.commit,
                path = ctx.attr.prefix + path,
                repository = ctx.attr.repository,
            ),
        )
    ctx.file("BUILD.bazel", _BUILD)

github_files = repository_rule(
    attrs = {
        "commit": attr.string(mandatory = True),
        "files": attr.string_dict(mandatory = True),
        "prefix": attr.string(),
        "repository": attr.string(mandatory = True),
    },
    implementation = _impl,
)
