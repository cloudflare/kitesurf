# The prebuilt pages that packages/wind-bench/pages.mjs loads.
exports_files(["LICENSE"])

filegroup(
    name = "files",
    srcs = glob(
        [
            "suites/charts/dist/**",
            "suites/editors/dist/**",
            "suites/newssite/news-next/dist/**",
            "suites/newssite/news-nuxt/dist/**",
            "suites/react-stockcharts/build/**",
            "suites/todomvc/architecture-examples/*/dist/**",
            "suites/todomvc/vanilla-examples/*/dist/**",
        ],
        exclude = [
            "**/*-complex/**",
            "**/*.map",
        ],
    ),
    visibility = ["//visibility:public"],
)
