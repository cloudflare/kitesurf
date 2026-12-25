// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const SCRIPT = fileURLToPath(new URL("./extract-cases.mjs", import.meta.url));

function writeFixture(root, path, text) {
  const full = join(root, path);
  mkdirSync(join(full, ".."), { recursive: true });
  writeFileSync(full, text);
}

test("extracts loops, arrays, helpers, duplicates and partial throws", () => {
  const root = mkdtempSync(join(tmpdir(), "wpt-extract-"));
  try {
    writeFixture(
      root,
      "support/helper.js",
      'const helperValues = ["alpha", "beta"];\n' +
        'function helperTest() { test_valid_value("display", helperValues[1], ["block"]); }\n',
    );
    writeFixture(
      root,
      "sample/loop.html",
      "<!doctype html><html><head><style>.a { color: red; }</style>\n" +
        '<script src="../support/helper.js"></script>\n' +
        "<script>\n" +
        'for (const v of ["1px", "2px"]) test_computed_value("width", v, ["3px", "4px"]);\n' +
        'test_valid_value("color", "red", ["rgb(255, 0, 0)", "red"]);\n' +
        'test_valid_value("color", "red", ["rgb(255, 0, 0)", "red"]);\n' +
        'test_invalid_value("width", "bogus");\n' +
        'test_valid_selector("div > p", ["div>p"]);\n' +
        'test_invalid_selector("div >> p");\n' +
        "helperTest();\n" +
        "</script></head><body><div id=\"target\"></div>" +
        "<script>window.ignored = 1;</script></body></html>\n",
    );
    writeFixture(
      root,
      "sample/throws.html",
      "<!doctype html><html><head><style>p { margin: 0; }</style></head><body>\n" +
        "<script>\n" +
        'test_computed_value("width", "1px");\n' +
        'throw new Error("boom");\n' +
        'test_computed_value("width", "2px");\n' +
        "</script></body></html>\n",
    );
    const outPath = join(root, "out.jsonl");
    const result = spawnSync(process.execPath, [SCRIPT, root, outPath], { encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stderr, /sample\/throws\.html: boom/);
    assert.match(result.stdout, /files: 2/);
    assert.match(result.stdout, /files that threw: 1/);
    const cases = readFileSync(outPath, "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
    const loop = cases.filter((item) => item.file === "sample/loop.html");
    assert.equal(loop.length, 7);
    const computed = loop.filter((item) => item.kind === "computed");
    assert.deepEqual(
      computed.map((item) => [item.property, item.value, item.expected]),
      [
        ["width", "1px", ["3px", "4px"]],
        ["width", "2px", ["3px", "4px"]],
      ],
    );
    assert.equal(loop.find((item) => item.kind === "valid").expected[1], "red");
    const helperCase = loop.find((item) => item.kind === "valid" && item.property === "display");
    assert.equal(helperCase.value, "beta");
    assert.equal(loop.find((item) => item.kind === "invalid").expected[0], "");
    assert.equal(loop.find((item) => item.kind === "valid-selector").property, undefined);
    assert.deepEqual(loop.find((item) => item.kind === "invalid-selector").expected, []);
    assert.equal(loop.find((item) => item.kind === "computed").css, ".a { color: red; }");
    assert.equal(loop.find((item) => item.kind === "computed").body, '<div id="target"></div>');
    const thrown = cases.filter((item) => item.file === "sample/throws.html");
    assert.deepEqual(
      thrown.map((item) => item.value),
      ["1px"],
    );
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
