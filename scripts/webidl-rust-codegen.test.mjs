// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import path from "node:path";
import { test } from "node:test";

import {
  CORE_TRAITS,
  SPECS,
  buildIdlModel,
  enumVariantName,
  findWptDirCandidatesForTests,
  parseIdl,
  parseSpecs,
  renderGaps,
  renderRuntime,
  renderTypes,
  rustIdent,
} from "./webidl-rust-codegen.mjs";

const root = path.resolve(import.meta.dirname, "..");
const scriptPath = path.join(import.meta.dirname, "webidl-rust-codegen.mjs");
const wptDirCandidates = findWptDirCandidatesForTests();

test("rust identifiers escape keywords and raw identifier exceptions", () => {
  assert.equal(rustIdent("type"), "r#type");
  assert.equal(rustIdent("match"), "r#match");
  assert.equal(rustIdent("ref"), "r#ref");
  assert.equal(rustIdent("in"), "r#in");
  assert.equal(rustIdent("async"), "r#async");
  assert.equal(rustIdent("loop"), "r#loop");
  assert.equal(rustIdent("move"), "r#move");
  assert.equal(rustIdent("mut"), "r#mut");
  assert.equal(rustIdent("where"), "r#where");
  assert.equal(rustIdent("override"), "r#override");
  assert.equal(rustIdent("abstract"), "r#abstract");
  assert.equal(rustIdent("final"), "r#final");
  assert.equal(rustIdent("try"), "r#try");
  assert.equal(rustIdent("yield"), "r#yield");
  assert.equal(rustIdent("box"), "r#box");
  assert.equal(rustIdent("enum"), "r#enum");
  assert.equal(rustIdent("fn"), "r#fn");
  assert.equal(rustIdent("mod"), "r#mod");
  assert.equal(rustIdent("pub"), "r#pub");
  assert.equal(rustIdent("static"), "r#static");
  assert.equal(rustIdent("struct"), "r#struct");
  assert.equal(rustIdent("trait"), "r#trait");
  assert.equal(rustIdent("use"), "r#use");
  assert.equal(rustIdent("as"), "r#as");
  assert.equal(rustIdent("continue"), "r#continue");
  assert.equal(rustIdent("default"), "r#default");
  assert.equal(rustIdent("extern"), "r#extern");
  assert.equal(rustIdent("self"), "self_");
  assert.equal(rustIdent("Self"), "Self_");
  assert.equal(rustIdent("super"), "super_");
  assert.equal(rustIdent("crate"), "crate_");
  assert.equal(rustIdent("getElementById"), "getElementById");
  assert.equal(rustIdent("margin-top"), "margin_top");
});

test("enum variant names handle empty, digit, and punctuation values", () => {
  assert.equal(enumVariantName("auto"), "Auto");
  assert.equal(enumVariantName("2d"), "V2d");
  assert.equal(enumVariantName("text/html"), "TextHtml");
  assert.equal(enumVariantName("rgba-unorm8"), "RgbaUnorm8");
  assert.equal(enumVariantName("optimizeSpeed"), "OptimizeSpeed");
  assert.equal(enumVariantName(""), "Empty");
});

test("enum rendering emits typed conversions and string validation", () => {
  const model = buildIdlModel([
    parseIdl(`
      enum ScrollBehavior { "auto", "instant", "smooth" };
      enum Weird { "", "2d", "text/html" };
    `),
  ]);
  const output = renderTypes(model, "test-revision", { requireCore: false });
  assert.match(output, /pub enum ScrollBehavior \{/);
  assert.match(output, /pub fn from_idl_str\(s: &str\) -> Option<Self> \{/);
  assert.match(output, /"auto" => Some\(Self::Auto\),/);
  assert.match(output, /pub const fn as_idl_str\(self\) -> &'static str \{/);
  assert.match(output, /impl FromJs for ScrollBehavior \{/);
  assert.match(output, /impl IntoJs for ScrollBehavior \{/);
  assert.match(output, /Self::Empty => "",/);
  assert.match(output, /Self::V2d => "2d",/);
  assert.match(output, /Self::TextHtml => "text\/html",/);
  assert.match(output, /crate::state::type_error\(/);
});

test("dictionary rendering reads properties with defaults, enums, and required keys", () => {
  const model = buildIdlModel([
    parseIdl(`
      enum ScrollBehavior { "auto", "instant", "smooth" };
      enum CSSBoxType { "margin", "border", "padding", "content" };
      dictionary ScrollOptions {
        ScrollBehavior behavior = "auto";
        boolean passive;
        long count = 3;
        double? offset = null;
        sequence<DOMString> items = [];
        any detail = null;
        DOMString type;
        CSSBoxType box = "border";
      };
      dictionary RequiredOptions {
        required DOMString type;
        required DOMString? nullable;
        record<DOMString, DOMString> headers;
      };
    `),
  ]);
  const output = renderTypes(model, "test-revision", { requireCore: false });
  assert.match(output, /#\[derive\(Clone, Debug, Default\)\]/);
  assert.match(output, /pub struct ScrollOptions \{/);
  assert.match(output, /pub r#box: CSSBoxType,/);
  assert.match(output, /pub r#type: Option<String>,/);
  assert.match(output, /pub behavior: ScrollBehavior,/);
  assert.match(output, /dict_prop::<ScrollBehavior>\(/);
  assert.match(output, /ScrollBehavior::Auto/);
  assert.match(output, /dict_prop_opt::<bool>\(/);
  assert.match(output, /dict_prop::<i32>\(/);
  assert.match(output, /dict_prop_nullable::<f64>\(/);
  assert.match(output, /dict_prop_with\(/);
  assert.match(output, /empty_array_value/);
  assert.match(output, /dict_prop::<Value>\(/);
  assert.match(output, /Value::NULL/);
  assert.match(output, /pub struct RequiredOptions \{/);
  assert.match(output, /pub r#type: String,/);
  assert.match(output, /pub nullable: Option<String>,/);
  assert.match(output, /pub headers: Option<Value>,/);
  assert.match(output, /dict_prop_required::<String>\(/);
  assert.match(output, /dict_prop_required_nullish::<String>\(/);
  assert.match(output, /impl FromJs for ScrollOptions \{/);
});

test("trait rendering maps typed parameters, overloads, variadics, and stringifiers", () => {
  const model = buildIdlModel([
    parseIdl(`
      [Exposed=Window]
      interface URL {
        constructor(USVString url, optional USVString base);
        static URL? parse(USVString url, optional USVString base);
        stringifier attribute USVString href;
        readonly attribute USVString origin;
        attribute DOMString type;
        undefined open(ByteString method, USVString url);
        undefined open(ByteString method, USVString url, boolean async);
        undefined add(DOMString... tokens);
        attribute (DOMString or long) mixed;
      };
    `),
  ]);
  const output = renderTypes(model, "test-revision", { requireCore: false });
  assert.match(output, /pub trait UrlIdl \{/);
  assert.match(
    output,
    /fn static_parse\(url: String, base: Option<String>\) -> Result<Option<Value>, JsError>;/,
  );
  assert.match(output, /fn href\(&self\) -> Result<String, JsError>;/);
  assert.match(output, /fn set_href\(&self, value: String\) -> Result<\(\), JsError>;/);
  assert.match(output, /fn r#type\(&self\) -> Result<String, JsError>;/);
  assert.match(output, /fn set_type\(&self, value: String\) -> Result<\(\), JsError>;/);
  assert.match(output, /fn open\(&self, args: &\[Value\]\) -> Result<Value, JsError>;/);
  assert.equal(output.match(/fn open\(/g)?.length, 1);
  assert.match(output, /fn add\(&self, tokens: &\[String\]\) -> Result<\(\), JsError>;/);
  assert.match(output, /fn mixed\(&self\) -> Result<Value, JsError>;/);
  assert.match(output, /fn toString\(&self\) -> Result<String, JsError>;/);
});

test("runtime metadata renders constants, lengths, unscopables, put-forwards, and aliases", () => {
  const model = buildIdlModel([
    parseIdl(`
      [Exposed=Window]
      interface Bar {
        constructor(long x, optional long y = 0);
      };
      [Exposed=(Window,Worker), LegacyWindowAlias=(webkitFoo, FooAlias)]
      interface Foo : Bar {
        const unsigned short KIND = 0x10;
        const double RATIO = 1.5;
        const boolean ENABLED = true;
        [Unscopable] readonly attribute DOMString hidden;
        [Unscopable] undefined before();
        [PutForwards=value] readonly attribute DOMTokenList classList;
        undefined op(long a);
        undefined op(long a, long b);
      };
    `),
  ]);
  const output = renderRuntime(model, "test-revision");
  const barIndex = output.indexOf('name: "Bar"');
  const fooIndex = output.indexOf('name: "Foo"');
  assert.ok(barIndex >= 0 && fooIndex > barIndex);
  assert.match(output, /constructible: true,\n        ctor_length: 1,/);
  assert.match(output, /name: "Foo",\n        parent: Some\("Bar"\),/);
  assert.match(output, /constructible: false,\n        ctor_length: 0,/);
  assert.match(output, /\("ENABLED", WebIdlConst::Bool\(true\)\)/);
  assert.match(output, /\("KIND", WebIdlConst::Int\(16\)\)/);
  assert.match(output, /\("RATIO", WebIdlConst::Float\(1\.5\)\)/);
  assert.match(output, /\("before", 0\)/);
  assert.match(output, /\("op", 1\)/);
  assert.match(output, /unscopables: &\["before", "hidden"\],/);
  assert.match(output, /put_forwards: &\[\("classList", "value"\)\],/);
  assert.match(output, /window_aliases: &\["FooAlias", "webkitFoo"\],/);
});

test("lookup table covers key interfaces and matches checked-in outputs", {
  skip: wptDirCandidates.length === 0,
}, () => {
  let wptDir = null;
  for (const candidate of wptDirCandidates) {
    try {
      execFileSync(process.execPath, [scriptPath, "--check", "--wpt-dir", candidate], {
        cwd: root,
        encoding: "utf8",
        stdio: "pipe",
      });
      wptDir = candidate;
      break;
    } catch {
      // Try the next local WPT checkout.
    }
  }
  assert.ok(wptDir, "checked-in generated files do not match any local WPT checkout");

  const definitions = parseSpecs(SPECS, wptDir);
  const model = buildIdlModel(definitions);
  const keyInterfaces = [
    "Element",
    "Node",
    "URL",
    "URLPattern",
    "Response",
    "CanvasRenderingContext2D",
    "Observable",
  ];
  for (const name of keyInterfaces) {
    assert.ok(model.interfaceByName.has(name), `missing interface ${name}`);
  }
  const names = model.interfaces.map((entry) => entry.name);
  assert.deepEqual(names, [...names].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0)));

  const runtime = renderRuntime(model, "test-revision");
  for (const name of keyInterfaces) {
    assert.match(runtime, new RegExp(`name: "${name}",`));
  }
  const types = renderTypes(model, "test-revision");
  for (const [interfaceName, traitName] of CORE_TRAITS) {
    assert.match(runtime, new RegExp(`name: "${interfaceName}",`));
    assert.ok(types.includes(`pub trait ${traitName} {`), `missing trait ${traitName}`);
  }
  for (const needle of [
    "pub enum ScrollBehavior",
    "pub struct EventInit",
    "pub struct AddEventListenerOptions",
    "pub struct RequestInit",
    "pub struct ResponseInit",
    "pub struct URLPatternInit",
  ]) {
    assert.ok(types.includes(needle), `missing ${needle}`);
  }

  const element = model.interfaceByName.get("Element");
  assert.deepEqual(element.put_forwards, [["classList", "value"]]);
  assert.ok(element.unscopables.includes("before"));
  assert.ok(element.unscopables.includes("append"));
  assert.ok(element.unscopables.includes("slot"));
  const node = model.interfaceByName.get("Node");
  assert.ok(node.constants.some((constant) => constant.name === "ELEMENT_NODE"));
  const url = model.interfaceByName.get("URL");
  assert.equal(url.constructible, true);
  assert.equal(url.ctor_length, 1);
  assert.ok(url.window_aliases.includes("webkitURL"));
  const matrix = model.interfaceByName.get("DOMMatrix");
  assert.ok(matrix.window_aliases.includes("WebKitCSSMatrix"));

  const gaps = JSON.parse(renderGaps(model));
  assert.equal(Object.keys(gaps.migrated).length, CORE_TRAITS.length);
  assert.equal(gaps.migrated.Element, "ElementIdl");
  assert.equal(gaps.migrated.Window, "WindowScrollIdl");
  assert.ok(Object.hasOwn(gaps.pending, "HTMLElement"));

  const again = buildIdlModel(parseSpecs(SPECS, wptDir));
  assert.equal(renderRuntime(again, "test-revision"), runtime);
  assert.equal(renderTypes(again, "test-revision"), types);
  assert.equal(renderGaps(again), renderGaps(model));

  execFileSync(process.execPath, [scriptPath, "--check", "--wpt-dir", wptDir], {
    cwd: root,
    encoding: "utf8",
    stdio: "pipe",
  });
  execFileSync(process.execPath, [scriptPath, "--check", "--wpt-dir", wptDir], {
    cwd: root,
    encoding: "utf8",
    stdio: "pipe",
  });
});
