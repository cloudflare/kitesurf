"""The files of each Octane benchmark after base.js, and the files in operations/.
JetStream's workloads are listed in packages/wind/bench/workloads.bzl."""

OCTANE = {
    "box2d": ["box2d.js"],
    "code-load": ["code-load.js"],
    "crypto": ["crypto.js"],
    "deltablue": ["deltablue.js"],
    "earley-boyer": ["earley-boyer.js"],
    "gameboy": [
        "gbemu-part1.js",
        "gbemu-part2.js",
    ],
    "mandreel": ["mandreel.js"],
    "navier-stokes": ["navier-stokes.js"],
    "pdfjs": ["pdfjs.js"],
    "raytrace": ["raytrace.js"],
    "regexp": ["regexp.js"],
    "richards": ["richards.js"],
    "splay": ["splay.js"],
    "typescript": [
        "typescript.js",
        "typescript-input.js",
        "typescript-compiler.js",
    ],
    "zlib": [
        "zlib.js",
        "zlib-data.js",
    ],
}

OPERATIONS = [
    "array",
    "async",
    "basic",
    "class",
    "collection",
    "compiled",
    "forin",
    "function",
    "iterate",
    "iterator",
    "json",
    "more",
    "number",
    "object",
    "once",
    "page",
    "prototype",
    "regexp",
    "shapes",
    "string",
]
