// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.resolve(import.meta.dirname, "..");
const scriptPath = fileURLToPath(import.meta.url);

export const SPECS = [
  "dom",
  "html",
  "cssom",
  "cssom-view",
  "css-transitions",
  "css-animations",
  "uievents",
  "pointerevents",
  "selection-api",
  "geometry",
  "web-animations",
  "wai-aria",
  "xhr",
  "url",
  "urlpattern",
  "fetch",
  "encoding",
  "streams",
  "FileAPI",
  "user-timing",
  "performance-timeline",
  "observable",
  "webgl1",
  "webgl2",
];

export const CORE_TRAITS = [
  ["URL", "UrlIdl"],
  ["URLSearchParams", "UrlSearchParamsIdl"],
  ["TextDecoder", "TextDecoderIdl"],
  ["TextEncoder", "TextEncoderIdl"],
  ["DOMTokenList", "DomTokenListIdl"],
  ["Event", "EventIdl"],
  ["EventTarget", "EventTargetIdl"],
  ["Node", "NodeIdl"],
  ["Element", "ElementIdl"],
  ["Document", "DocumentIdl"],
  ["Window", "WindowScrollIdl"],
  ["CanvasRenderingContext2D", "CanvasRenderingContext2dIdl"],
  ["Headers", "HeadersIdl"],
  ["Response", "ResponseIdl"],
  ["Request", "RequestIdl"],
  ["XMLHttpRequest", "XmlHttpRequestIdl"],
  ["FormData", "FormDataIdl"],
  ["Blob", "BlobIdl"],
  ["Performance", "PerformanceIdl"],
  ["MutationObserver", "MutationObserverIdl"],
  ["URLPattern", "UrlPatternIdl"],
  ["Observable", "ObservableIdl"],
  ["WebGLRenderingContext", "WebGLRenderingContextIdl"],
  ["WebGL2RenderingContext", "WebGL2RenderingContextIdl"],
];

const PENDING_CORE = [
  ["AbortController", "network abort state still lives in installers"],
  ["AbortSignal", "network abort state still lives in installers"],
  ["Attr", "element attributes are not mirrored as Attr objects yet"],
  ["CharacterData", "text mutation methods still use untyped install helpers"],
  ["Comment", "text nodes use the shared untyped character-data bindings"],
  ["CSSStyleDeclaration", "CSSOM property access still uses the host-object path"],
  ["CustomElementRegistry", "custom element callbacks still use untyped native hooks"],
  ["CustomEvent", "event constructors still use untyped event-init helpers"],
  ["DocumentFragment", "fragment methods still use untyped install helpers"],
  ["DOMMatrix", "geometry bindings still return untyped objects"],
  ["DOMPoint", "geometry bindings still return untyped objects"],
  ["DOMRect", "geometry bindings still return untyped objects"],
  ["EventSource", "network event stream installer is untyped"],
  ["File", "FileAPI bindings still use untyped blob helpers"],
  ["FileList", "FileAPI bindings still use untyped blob helpers"],
  ["FileReader", "FileAPI bindings still use untyped blob helpers"],
  ["FocusEvent", "event subclasses still use untyped event-init helpers"],
  ["History", "history and location installers are untyped"],
  ["HTMLCollection", "collection bindings still return untyped arrays"],
  ["HTMLElement", "HTML element installers still use untyped table helpers"],
  ["InputEvent", "event subclasses still use untyped event-init helpers"],
  ["KeyboardEvent", "event subclasses still use untyped event-init helpers"],
  ["Location", "location and history installers are untyped"],
  ["MediaQueryList", "media query bindings still use untyped installers"],
  ["MessagePort", "messaging bindings still use untyped installers"],
  ["MouseEvent", "event subclasses still use untyped event-init helpers"],
  ["Navigator", "navigator bindings still use untyped installers"],
  ["NodeList", "collection bindings still return untyped arrays"],
  ["PerformanceObserver", "observability callbacks still use untyped installers"],
  ["PointerEvent", "event subclasses still use untyped event-init helpers"],
  ["Range", "range bindings still use untyped install helpers"],
  ["ReadableStream", "stream bindings still use untyped installers"],
  ["Screen", "screen bindings still use untyped installers"],
  ["Selection", "selection bindings still use untyped install helpers"],
  ["ShadowRoot", "shadow DOM installers still use untyped table helpers"],
  ["Storage", "storage installers still use untyped host-object callbacks"],
  ["Text", "text nodes use the shared untyped character-data bindings"],
  ["TransformStream", "stream bindings still use untyped installers"],
  ["UIEvent", "event subclasses still use untyped event-init helpers"],
  ["WebGLActiveInfo", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  ["WebGLBuffer", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  [
    "WebGLContextEvent",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  ["WebGLFramebuffer", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  ["WebGLProgram", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  ["WebGLQuery", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  [
    "WebGLRenderbuffer",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  ["WebGLSampler", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  ["WebGLShader", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  [
    "WebGLShaderPrecisionFormat",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  ["WebGLSync", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  ["WebGLTexture", "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs"],
  [
    "WebGLTransformFeedback",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  [
    "WebGLUniformLocation",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  [
    "WebGLVertexArrayObject",
    "opaque handle / metadata bindings live in packages/wave-wind/src/webgl.rs",
  ],
  ["Worker", "worker bindings still use untyped installers"],
  ["WritableStream", "stream bindings still use untyped installers"],
];

const RUNTIME_OUTPUT = "packages/wave-wind/src/idl/runtime.generated.rs";
const TYPES_OUTPUT = "packages/wave-wind/src/idl/types.generated.rs";
const GAPS_OUTPUT = "packages/wave-wind/src/idl/gaps.json";

const RUST_KEYWORDS = new Set([
  "abstract",
  "as",
  "async",
  "await",
  "become",
  "box",
  "break",
  "catch",
  "const",
  "continue",
  "crate",
  "default",
  "do",
  "dyn",
  "else",
  "enum",
  "extern",
  "false",
  "final",
  "fn",
  "for",
  "gen",
  "if",
  "impl",
  "in",
  "let",
  "loop",
  "macro",
  "match",
  "mod",
  "move",
  "mut",
  "override",
  "priv",
  "pub",
  "ref",
  "return",
  "self",
  "Self",
  "static",
  "struct",
  "super",
  "trait",
  "true",
  "try",
  "type",
  "typeof",
  "union",
  "unsafe",
  "unsized",
  "use",
  "virtual",
  "where",
  "while",
  "yield",
]);

const NON_RAW_KEYWORDS = new Set(["self", "Self", "super", "crate"]);

const STRING_TYPES = new Set(["DOMString", "USVString", "ByteString", "CSSOMString"]);

const NUMERIC_RUST = new Map([
  ["byte", "i8"],
  ["octet", "u8"],
  ["short", "i16"],
  ["unsigned short", "u16"],
  ["long", "i32"],
  ["unsigned long", "u32"],
  ["long long", "i64"],
  ["unsigned long long", "u64"],
  ["float", "f32"],
  ["unrestricted float", "f32"],
  ["double", "f64"],
  ["unrestricted double", "f64"],
]);

const INTEGER_IDL = new Set([
  "byte",
  "octet",
  "short",
  "unsigned short",
  "long",
  "unsigned long",
  "long long",
  "unsigned long long",
]);

const FLOAT_IDL = new Set(["float", "unrestricted float", "double", "unrestricted double"]);

const INTEGER_RUST = new Set(["i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64"]);

function compareNames(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

export function rustString(value) {
  let out = '"';
  for (const ch of value) {
    if (ch === "\\") out += "\\\\";
    else if (ch === '"') out += '\\"';
    else if (ch === "\n") out += "\\n";
    else if (ch === "\r") out += "\\r";
    else if (ch === "\t") out += "\\t";
    else if (ch < " ") out += `\\u{${ch.codePointAt(0).toString(16)}}`;
    else out += ch;
  }
  return `${out}"`;
}

function nonRawIdentifier(name) {
  let ident = name.replace(/[^A-Za-z0-9_]/g, "_");
  if (ident.length === 0 || /^[0-9]/.test(ident)) ident = `_${ident}`;
  return ident;
}

export function rustIdent(name) {
  const ident = nonRawIdentifier(name);
  if (NON_RAW_KEYWORDS.has(ident)) return `${ident}_`;
  if (RUST_KEYWORDS.has(ident)) return `r#${ident}`;
  return ident;
}

export function enumVariantName(value) {
  if (value === "") return "Empty";
  const parts = value.split(/[^A-Za-z0-9]+/).filter(Boolean);
  let name = parts.map((part) => part[0].toUpperCase() + part.slice(1)).join("");
  if (name.length === 0) name = "Empty";
  if (!/^[A-Za-z_]/.test(name)) name = `V${name}`;
  return name;
}

function uniqueIdent(rawName, used, prefix = "") {
  const base = nonRawIdentifier(rawName);
  if (prefix.length > 0) {
    let candidate = `${prefix}${base}`;
    if (!used.has(candidate)) {
      used.add(candidate);
      return candidate;
    }
    let index = 2;
    while (used.has(`${candidate}_${index}`)) index++;
    candidate = `${candidate}_${index}`;
    used.add(candidate);
    return candidate;
  }
  let candidate = rustIdent(base);
  if (!used.has(candidate)) {
    used.add(candidate);
    return candidate;
  }
  let index = 2;
  while (true) {
    candidate = rustIdent(`${base}_${index}`);
    if (!used.has(candidate)) {
      used.add(candidate);
      return candidate;
    }
    index++;
  }
}

function typeName(name) {
  if (/^[A-Za-z_][A-Za-z0-9_]*$/.test(name) && !RUST_KEYWORDS.has(name)) return name;
  return enumVariantName(name);
}

function extAttr(node, name) {
  return (node.extAttrs || []).find((attr) => attr.name === name);
}

function rhsNames(attr) {
  const rhs = attr.rhs;
  if (!rhs) return [];
  if (rhs.type === "*") return ["*"];
  if (Array.isArray(rhs.value)) return rhs.value.map((item) => item.value);
  return [rhs.value];
}

function exposedOnWindow(node, fallback) {
  const exposed = extAttr(node, "Exposed");
  if (!exposed) return fallback;
  const names = rhsNames(exposed);
  return names.includes("*") || names.includes("Window");
}

function requiredArguments(args) {
  return args.filter((arg) => !arg.optional && !arg.variadic).length;
}

function setMinimum(target, name, length) {
  const prior = target.get(name);
  target.set(name, prior === undefined ? length : Math.min(prior, length));
}

function constantValue(member) {
  const value = member.value;
  if (value.type === "boolean") return { kind: "Bool", value: !!value.value };
  if (value.type !== "number") {
    throw new Error(`unsupported constant value type ${value.type}`);
  }
  const idlType = typeof member.idlType === "string" ? member.idlType : member.idlType?.idlType;
  const raw = String(value.value);
  if (INTEGER_IDL.has(idlType)) {
    let parsed;
    try {
      parsed = BigInt(raw);
    } catch {
      parsed = BigInt(Math.trunc(Number(raw)));
    }
    return { kind: "Int", value: parsed };
  }
  if (FLOAT_IDL.has(idlType)) return { kind: "Float", value: Number(raw) };
  if (/^[+-]?(0[xX][0-9a-fA-F]+|[0-9]+)$/.test(raw)) {
    return { kind: "Int", value: BigInt(raw) };
  }
  return { kind: "Float", value: Number(raw) };
}

function newInterface(definition) {
  return {
    name: definition.name,
    parent: definition.inheritance ?? null,
    constructible: false,
    ctor_length: 0,
    ctor_lengths: [],
    window_aliases: extAttr(definition, "LegacyWindowAlias")
      ? rhsNames(extAttr(definition, "LegacyWindowAlias"))
      : [],
    constants: new Map(),
    methods: new Map(),
    static_methods: new Map(),
    unscopables: new Set(),
    put_forwards: new Map(),
    members: [],
  };
}

function addMembers(target, members) {
  for (const member of members) {
    if (!exposedOnWindow(member, true)) continue;
    switch (member.type) {
      case "constructor":
        target.ctor_lengths.push(requiredArguments(member.arguments));
        break;
      case "const":
        target.constants.set(member.name, constantValue(member));
        break;
      case "attribute": {
        const putForwards = extAttr(member, "PutForwards");
        if (putForwards) target.put_forwards.set(member.name, putForwards.rhs.value);
        if (member.special === "stringifier") setMinimum(target.methods, "toString", 0);
        if (member.special !== "static" && extAttr(member, "Unscopable")) {
          target.unscopables.add(member.name);
        }
        target.members.push(member);
        break;
      }
      case "operation": {
        const name = member.special === "stringifier" && !member.name ? "toString" : member.name;
        if (!name) break;
        const length = requiredArguments(member.arguments ?? []);
        const bucket = member.special === "static" ? target.static_methods : target.methods;
        setMinimum(bucket, name, length);
        if (member.special !== "static" && extAttr(member, "Unscopable")) {
          target.unscopables.add(name);
        }
        target.members.push(member);
        break;
      }
      case "iterable":
      case "async_iterable":
      case "setlike":
      case "maplike":
      case "field":
        break;
      default:
        throw new Error(`unsupported member type ${member.type} in ${target.name}`);
    }
  }
}

function resolveDictionaryFields(name, dictionaries, seen = new Set()) {
  if (seen.has(name)) throw new Error(`dictionary cycle at ${name}`);
  const entry = dictionaries.get(name);
  if (!entry) return [];
  const fields = new Map();
  if (entry.parent && dictionaries.has(entry.parent)) {
    for (const field of resolveDictionaryFields(entry.parent, dictionaries, new Set([...seen, name]))) {
      fields.set(field.name, field);
    }
  }
  for (const field of entry.members) fields.set(field.name, field);
  return [...fields.values()];
}

export function buildIdlModel(definitionLists) {
  const interfaces = new Map();
  const mixins = new Map();
  const partials = [];
  const partialMixins = [];
  const includes = [];
  const dictionaries = new Map();
  const enums = new Map();
  const typedefs = new Map();

  for (const definitions of definitionLists) {
    for (const definition of definitions) {
      switch (definition.type) {
        case "interface":
        case "callback interface": {
          if (definition.partial) {
            partials.push(definition);
            break;
          }
          if (
            definition.type === "callback interface" &&
            !definition.members.some((member) => member.type === "const")
          ) {
            break;
          }
          if (!exposedOnWindow(definition, false)) break;
          if (interfaces.has(definition.name)) {
            throw new Error(`duplicate interface ${definition.name}`);
          }
          const record = newInterface(definition);
          addMembers(record, definition.members);
          interfaces.set(definition.name, record);
          break;
        }
        case "interface mixin":
          if (definition.partial) partialMixins.push(definition);
          else mixins.set(definition.name, { definition, members: [...definition.members] });
          break;
        case "includes":
          includes.push(definition);
          break;
        case "dictionary": {
          let entry = dictionaries.get(definition.name);
          if (!entry) {
            entry = { name: definition.name, parent: null, members: [] };
            dictionaries.set(definition.name, entry);
          }
          if (!definition.partial) entry.parent = definition.inheritance ?? null;
          entry.members.push(...definition.members);
          break;
        }
        case "enum": {
          const values = definition.values.map((value) => value.value);
          const variants = new Map();
          const used = new Map();
          for (const value of values) {
            let variant = enumVariantName(value);
            const count = used.get(variant) ?? 0;
            used.set(variant, count + 1);
            if (count > 0) variant = `${variant}${count + 1}`;
            variants.set(value, variant);
          }
          enums.set(definition.name, { name: definition.name, values, variants });
          break;
        }
        case "typedef":
          typedefs.set(definition.name, definition.idlType);
          break;
        default:
          break;
      }
    }
  }

  for (const definition of partials) {
    if (!exposedOnWindow(definition, true)) continue;
    let target = interfaces.get(definition.name);
    if (!target) {
      target = newInterface(definition);
      interfaces.set(definition.name, target);
    }
    addMembers(target, definition.members);
  }
  for (const definition of partialMixins) {
    const mixin = mixins.get(definition.name);
    if (!mixin || !exposedOnWindow(definition, true)) continue;
    mixin.members.push(...definition.members);
  }
  for (const statement of includes) {
    const target = interfaces.get(statement.target);
    const mixin = mixins.get(statement.includes);
    if (!target || !mixin || !exposedOnWindow(mixin.definition, true)) continue;
    addMembers(target, mixin.members);
  }

  const interfaceList = [...interfaces.values()].map((record) => {
    record.constructible = record.ctor_lengths.length > 0;
    record.ctor_length = record.constructible ? Math.min(...record.ctor_lengths) : 0;
    record.constants = [...record.constants.entries()]
      .map(([name, value]) => ({ name, ...value }))
      .sort((a, b) => compareNames(a.name, b.name));
    record.methods = [...record.methods.entries()].sort((a, b) => compareNames(a[0], b[0]));
    record.static_methods = [...record.static_methods.entries()].sort((a, b) =>
      compareNames(a[0], b[0]),
    );
    record.unscopables = [...record.unscopables].sort(compareNames);
    record.put_forwards = [...record.put_forwards.entries()].sort((a, b) =>
      compareNames(a[0], b[0]),
    );
    record.window_aliases = [...new Set(record.window_aliases)].sort(compareNames);
    return record;
  });
  interfaceList.sort((a, b) => compareNames(a.name, b.name));

  const dictionaryList = [...dictionaries.values()]
    .map((entry) => {
      entry.fields = resolveDictionaryFields(entry.name, dictionaries);
      return entry;
    })
    .sort((a, b) => compareNames(a.name, b.name));

  const enumList = [...enums.values()].sort((a, b) => compareNames(a.name, b.name));

  return {
    interfaces: interfaceList,
    interfaceByName: new Map(interfaceList.map((record) => [record.name, record])),
    dictionaries: dictionaryList,
    dictionaryByName: new Map(dictionaryList.map((entry) => [entry.name, entry])),
    enums: enumList,
    enumByName: new Map(enumList.map((entry) => [entry.name, entry])),
    typedefs,
  };
}

function makeMapper(model) {
  function resolveSimple(name, seen) {
    if (STRING_TYPES.has(name)) return { kind: "string", rust: "String", nullable: false };
    if (name === "boolean") return { kind: "bool", rust: "bool", nullable: false };
    if (NUMERIC_RUST.has(name)) {
      const rust = NUMERIC_RUST.get(name);
      return { kind: INTEGER_RUST.has(rust) ? "int" : "float", rust, nullable: false };
    }
    if (name === "any" || name === "object") {
      return { kind: "value", rust: "Value", nullable: false };
    }
    if (model.enumByName.has(name)) {
      return { kind: "enum", rust: typeName(name), enumName: name, nullable: false };
    }
    if (model.dictionaryByName.has(name)) {
      return { kind: "dictionary", rust: typeName(name), dictName: name, nullable: false };
    }
    if (model.typedefs.has(name)) {
      if (seen.has(name)) return { kind: "value", rust: "Value", nullable: false };
      const info = mapBase(model.typedefs.get(name), new Set([...seen, name]));
      return { ...info, nullable: info.nullable };
    }
    return { kind: "value", rust: "Value", nullable: false };
  }

  function mapBase(idlType, seen = new Set()) {
    if (!idlType) return { kind: "value", rust: "Value", nullable: false };
    const nullable = !!idlType.nullable;
    if (idlType.union) return { kind: "value", rust: "Value", nullable };
    if (idlType.generic) return { kind: "value", rust: "Value", nullable };
    const resolved = resolveSimple(idlType.idlType, seen);
    return { ...resolved, nullable: nullable || resolved.nullable };
  }

  function traitTypeInfo(idlType, seen = new Set()) {
    if (!idlType) return { rust: "Value", nullable: false };
    const nullable = !!idlType.nullable;
    if (idlType.union) return { rust: "Value", nullable };
    if (idlType.generic) {
      if (
        idlType.generic === "sequence" ||
        idlType.generic === "FrozenArray" ||
        idlType.generic === "ObservableArray"
      ) {
        const inner = idlType.idlType?.[0];
        return { rust: `Vec<${traitRustType(inner, seen)}>`, nullable };
      }
      return { rust: "Value", nullable };
    }
    const name = idlType.idlType;
    if (name === "undefined" || name === "void") return { rust: "()", nullable: false };
    if (STRING_TYPES.has(name)) return { rust: "String", nullable };
    if (name === "boolean") return { rust: "bool", nullable };
    if (NUMERIC_RUST.has(name)) return { rust: NUMERIC_RUST.get(name), nullable };
    if (name === "any" || name === "object") return { rust: "Value", nullable };
    if (model.enumByName.has(name)) return { rust: typeName(name), nullable };
    if (model.dictionaryByName.has(name)) return { rust: typeName(name), nullable };
    if (model.typedefs.has(name)) {
      if (seen.has(name)) return { rust: "Value", nullable };
      const info = traitTypeInfo(model.typedefs.get(name), new Set([...seen, name]));
      return { rust: info.rust, nullable: nullable || info.nullable };
    }
    return { rust: "Value", nullable };
  }

  function traitRustType(idlType, seen = new Set()) {
    const info = traitTypeInfo(idlType, seen);
    if (info.rust === "()") return "()";
    if (info.nullable && !info.rust.startsWith("Option<")) return `Option<${info.rust}>`;
    return info.rust;
  }

  function returnType(idlType) {
    if (!idlType) return "()";
    return traitRustType(idlType);
  }

  function operationReturnType(member) {
    if (member.special === "stringifier" && !member.idlType) return "String";
    return returnType(member.idlType);
  }

  function argumentType(arg) {
    const base = traitRustType(arg.idlType);
    if (arg.variadic) return `&[${base}]`;
    if (arg.optional && !base.startsWith("Option<")) return `Option<${base}>`;
    return base;
  }

  return { mapBase, traitRustType, returnType, operationReturnType, argumentType };
}

function floatLiteral(raw) {
  const number = Number(raw);
  if (Number.isNaN(number)) return "f64::NAN";
  if (number === Infinity) return "f64::INFINITY";
  if (number === -Infinity) return "f64::NEG_INFINITY";
  if (Object.is(number, -0)) return "-0.0";
  const text = String(number);
  return /[.eE]/.test(text) ? text : `${text}.0`;
}

function numericLiteral(rustType, raw) {
  if (INTEGER_RUST.has(rustType)) return String(Math.trunc(Number(raw)));
  const literal = floatLiteral(raw);
  if (rustType === "f32") return literal.replace("f64::", "f32::");
  return literal;
}

function describeDictionaryField(mapper, model, field) {
  const info = mapper.mapBase(field.idlType, new Set());
  const hasDefault = field.default !== null && field.default !== undefined;
  const required = !!field.required;
  const nullable = info.nullable;
  let fieldType;
  let readKind;
  if (required) {
    fieldType = nullable ? `Option<${info.rust}>` : info.rust;
    readKind = nullable ? "required_nullish" : "required";
  } else if (hasDefault) {
    fieldType = nullable ? `Option<${info.rust}>` : info.rust;
    readKind = nullable ? "nullable_default" : "default";
  } else {
    fieldType = `Option<${info.rust}>`;
    readKind = nullable ? "opt_nullish" : "opt";
  }
  return {
    name: field.name,
    rustField: rustIdent(field.name),
    kind: info.kind,
    rustBase: info.rust,
    enumName: info.enumName,
    dictName: info.dictName,
    nullable,
    required,
    hasDefault,
    defaultAst: field.default,
    fieldType,
    readKind,
  };
}

function lazyDefaultExpr(field, usedHelpers) {
  const ast = field.defaultAst;
  if (!ast) throw new Error(`missing default for ${field.name}`);
  if (ast.type === "sequence") {
    usedHelpers.add("empty_array_value");
    return "empty_array_value";
  }
  if (ast.type === "dictionary") {
    usedHelpers.add("empty_object_value");
    return "empty_object_value";
  }
  throw new Error(`unsupported lazy default ${ast.type} for ${field.name}`);
}

function nonLazyDefaultExpr(field, model) {
  const ast = field.defaultAst;
  if (!ast) throw new Error(`missing default for ${field.name}`);
  if (ast.type === "null") {
    if (field.kind === "value") return "Value::NULL";
    return "None";
  }
  if (ast.type === "boolean") {
    const value = !!ast.value;
    if (field.kind === "value") return value ? "Value::TRUE" : "Value::FALSE";
    return value ? "true" : "false";
  }
  if (ast.type === "number") {
    if (field.kind === "value") return `Value::from_number(${floatLiteral(ast.value)})`;
    return numericLiteral(field.rustBase, ast.value);
  }
  if (ast.type === "string") {
    if (field.kind === "enum") {
      const enumEntry = model.enumByName.get(field.enumName);
      const variant = enumEntry?.variants.get(ast.value);
      if (!variant) throw new Error(`missing enum value ${ast.value} for ${field.enumName}`);
      return `${typeName(field.enumName)}::${variant}`;
    }
    if (field.kind === "string") return `${rustString(ast.value)}.to_owned()`;
    throw new Error(`unsupported string default for ${field.name}`);
  }
  if (ast.type === "dictionary") {
    if (field.kind === "dictionary") return `${typeName(field.dictName)}::default()`;
    throw new Error(`unsupported dictionary default for ${field.name}`);
  }
  throw new Error(`unsupported default ${ast.type} for ${field.name}`);
}

function defaultNeedsLazy(field) {
  const ast = field.defaultAst;
  if (!ast) return false;
  if (ast.type === "sequence") return true;
  if (ast.type === "dictionary") return field.kind !== "dictionary";
  if (ast.type === "string") return field.kind === "value";
  return false;
}

function dictionaryFieldCall(field, mapper, model, usedHelpers) {
  const key = rustString(field.name);
  const typeArg = `::<${field.rustBase}>`;
  if (field.readKind === "required") {
    usedHelpers.add("dict_prop_required");
    return {
      head: `dict_prop_required${typeArg}`,
      args: ["vm", "host", "value", key],
      suffix: "?",
    };
  }
  if (field.readKind === "required_nullish") {
    usedHelpers.add("dict_prop_required_nullish");
    return {
      head: `dict_prop_required_nullish${typeArg}`,
      args: ["vm", "host", "value", key],
      suffix: "?",
    };
  }
  if (field.readKind === "opt") {
    usedHelpers.add("dict_prop_opt");
    return {
      head: `dict_prop_opt${typeArg}`,
      args: ["vm", "host", "value", key],
      suffix: "?",
    };
  }
  if (field.readKind === "opt_nullish") {
    usedHelpers.add("dict_prop_opt_nullish");
    return {
      head: `dict_prop_opt_nullish${typeArg}`,
      args: ["vm", "host", "value", key],
      suffix: "?",
    };
  }
  if (field.readKind === "nullable_default") {
    if (defaultNeedsLazy(field)) {
      throw new Error(`lazy nullable default unsupported for ${field.name}`);
    }
    usedHelpers.add("dict_prop_nullable");
    const ast = field.defaultAst;
    const inner = ast.type === "null" ? null : nonLazyDefaultExpr(field, model);
    const defaultExpr = inner === null ? "None" : `Some(${inner})`;
    return {
      head: `dict_prop_nullable${typeArg}`,
      args: ["vm", "host", "value", key, defaultExpr],
      suffix: "?",
    };
  }
  if (field.readKind === "default") {
    if (defaultNeedsLazy(field)) {
      const ast = field.defaultAst;
      if (ast.type === "string") {
        usedHelpers.add("dict_prop_with_str");
        return {
          head: "dict_prop_with_str",
          args: ["vm", "host", "value", key, rustString(ast.value)],
          suffix: "?",
        };
      }
      usedHelpers.add("dict_prop_with");
      return {
        head: "dict_prop_with",
        args: ["vm", "host", "value", key, lazyDefaultExpr(field, usedHelpers)],
        suffix: "?",
      };
    }
    usedHelpers.add("dict_prop");
    return {
      head: `dict_prop${typeArg}`,
      args: ["vm", "host", "value", key, nonLazyDefaultExpr(field, model)],
      suffix: "?",
    };
  }
  throw new Error(`unknown read kind ${field.readKind}`);
}

function formatFieldCall(field, call, indent) {
  const pad = " ".repeat(indent);
  const joined = call.args.join(", ");
  const inline = `${pad}${field.rustField}: ${call.head}(${joined})${call.suffix},`;
  if (inline.length <= 100) return inline;
  const argPad = " ".repeat(indent + 4);
  return [
    `${pad}${field.rustField}: ${call.head}(`,
    ...call.args.map((arg) => `${argPad}${arg},`),
    `${pad})${call.suffix},`,
  ].join("\n");
}

function renderEnum(entry) {
  const lines = [];
  lines.push("#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]");
  lines.push(`pub enum ${typeName(entry.name)} {`);
  for (const value of entry.values) lines.push(`    ${entry.variants.get(value)},`);
  lines.push("}");
  lines.push("");
  lines.push(`impl Default for ${typeName(entry.name)} {`);
  lines.push("    fn default() -> Self {");
  lines.push(`        Self::${entry.variants.get(entry.values[0])}`);
  lines.push("    }");
  lines.push("}");
  lines.push("");
  lines.push(`impl ${typeName(entry.name)} {`);
  lines.push("    pub fn from_idl_str(s: &str) -> Option<Self> {");
  lines.push("        match s {");
  for (const value of entry.values) {
    lines.push(`            ${rustString(value)} => Some(Self::${entry.variants.get(value)}),`);
  }
  lines.push("            _ => None,");
  lines.push("        }");
  lines.push("    }");
  lines.push("");
  lines.push("    pub const fn as_idl_str(self) -> &'static str {");
  lines.push("        match self {");
  for (const value of entry.values) {
    lines.push(`            Self::${entry.variants.get(value)} => ${rustString(value)},`);
  }
  lines.push("        }");
  lines.push("    }");
  lines.push("}");
  lines.push("");
  lines.push(`impl FromJs for ${typeName(entry.name)} {`);
  lines.push(
    "    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {",
  );
  lines.push("        let text = crate::binding_macros::js_to_string(vm, host, value)?;");
  lines.push("        match Self::from_idl_str(&text) {");
  lines.push("            Some(value) => Ok(value),");
  const errorMessage = rustString(`invalid ${entry.name} value`);
  const errorCall = `crate::state::type_error(${errorMessage})`;
  if (errorCall.length <= 60) {
    lines.push(`            None => Err(${errorCall}),`);
  } else {
    lines.push("            None => Err(crate::state::type_error(");
    lines.push(`                ${errorMessage},`);
    lines.push("            )),");
  }
  lines.push("        }");
  lines.push("    }");
  lines.push("}");
  lines.push("");
  lines.push(`impl IntoJs for ${typeName(entry.name)} {`);
  lines.push(
    "    fn into_js(self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {",
  );
  lines.push("        self.as_idl_str().into_js(vm, host)");
  lines.push("    }");
  lines.push("}");
  return lines.join("\n");
}

function renderDictionary(entry, mapper, model, usedHelpers) {
  const fields = entry.fields.map((field) => describeDictionaryField(mapper, model, field));
  const lines = [];
  lines.push("#[derive(Clone, Debug, Default)]");
  if (fields.length === 0) {
    lines.push(`pub struct ${typeName(entry.name)} {}`);
  } else {
    lines.push(`pub struct ${typeName(entry.name)} {`);
    for (const field of fields) {
      lines.push(`    pub ${field.rustField}: ${field.fieldType},`);
    }
    lines.push("}");
  }
  lines.push("");
  lines.push(`impl FromJs for ${typeName(entry.name)} {`);
  lines.push(
    "    fn from_js(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Self, JsError> {",
  );
  lines.push("        if !value.is_object() && !value.is_nullish() {");
  lines.push("            return Err(crate::state::type_error(");
  lines.push('                "dictionary value is not an object",');
  lines.push("            ));");
  lines.push("        }");
  if (fields.length === 0) {
    lines.push("        Ok(Self {})");
  } else {
    lines.push("        Ok(Self {");
    for (const field of fields) {
      const call = dictionaryFieldCall(field, mapper, model, usedHelpers);
      lines.push(formatFieldCall(field, call, 12));
    }
    lines.push("        })");
  }
  lines.push("    }");
  lines.push("}");
  return lines.join("\n");
}

function formatTraitFn(name, params, returnType) {
  const suffix = ` -> Result<${returnType}, JsError>;`;
  const head = `    fn ${name}(${params.join(", ")})`;
  const inline = `${head}${suffix}`;
  if (inline.length < 100) return inline;
  if (inline.length === 100 && head.length < 100) {
    return `${head}\n    -> Result<${returnType}, JsError>;`;
  }
  return [
    `    fn ${name}(`,
    ...params.map((param) => `        ${param},`),
    `    ) -> Result<${returnType}, JsError>;`,
  ].join("\n");
}

function buildTraitDescriptors(record) {
  const descriptors = [];
  const seenAttrs = new Set();
  let hasToStringOp = false;
  let hasStringifierAttr = false;
  for (const member of record.members) {
    if (member.type === "attribute") {
      if (member.special === "stringifier") hasStringifierAttr = true;
      const key = `${member.special ?? ""}:${member.name}`;
      if (seenAttrs.has(key)) continue;
      seenAttrs.add(key);
      descriptors.push({ kind: "attr", member });
    } else if (member.type === "operation") {
      let name = member.name;
      if (member.special === "stringifier" && !name) name = "toString";
      if (!name) continue;
      if (name === "toString" && member.special !== "static") hasToStringOp = true;
      descriptors.push({ kind: "op", member, name });
    }
  }
  const opCounts = new Map();
  for (const descriptor of descriptors) {
    if (descriptor.kind !== "op") continue;
    const isStatic = descriptor.member.special === "static";
    const key = `${isStatic ? "s" : "i"}:${descriptor.name}`;
    opCounts.set(key, (opCounts.get(key) ?? 0) + 1);
  }
  if (hasStringifierAttr && !hasToStringOp) {
    descriptors.push({ kind: "stringifier_to_string" });
  }
  return { descriptors, opCounts };
}

function renderTrait(record, traitName, mapper) {
  const { descriptors, opCounts } = buildTraitDescriptors(record);
  const used = new Set();
  const emittedOps = new Set();
  const lines = [];
  for (const descriptor of descriptors) {
    if (descriptor.kind === "attr") {
      const member = descriptor.member;
      const isStatic = member.special === "static";
      const getterPrefix = isStatic ? "static_" : "";
      const getterName = uniqueIdent(member.name, used, getterPrefix);
      const params = isStatic ? [] : ["&self"];
      lines.push(formatTraitFn(getterName, params, mapper.returnType(member.idlType)));
      if (!member.readonly) {
        const setterPrefix = isStatic ? "static_set_" : "set_";
        const setterName = uniqueIdent(member.name, used, setterPrefix);
        const setterParams = isStatic
          ? [`value: ${mapper.traitRustType(member.idlType)}`]
          : ["&self", `value: ${mapper.traitRustType(member.idlType)}`];
        lines.push(formatTraitFn(setterName, setterParams, "()"));
      }
    } else if (descriptor.kind === "op") {
      const member = descriptor.member;
      const isStatic = member.special === "static";
      const key = `${isStatic ? "s" : "i"}:${descriptor.name}`;
      if (emittedOps.has(key)) continue;
      emittedOps.add(key);
      const isOverload = (opCounts.get(key) ?? 1) > 1;
      const methodName = uniqueIdent(descriptor.name, used, isStatic ? "static_" : "");
      const params = isStatic ? [] : ["&self"];
      let returnType;
      if (isOverload) {
        params.push("args: &[Value]");
        returnType = "Value";
      } else {
        for (const arg of member.arguments ?? []) {
          params.push(`${rustIdent(arg.name)}: ${mapper.argumentType(arg)}`);
        }
        returnType = mapper.operationReturnType(member);
      }
      lines.push(formatTraitFn(methodName, params, returnType));
    } else if (descriptor.kind === "stringifier_to_string") {
      const name = uniqueIdent("toString", used, "");
      lines.push(formatTraitFn(name, ["&self"], "String"));
    }
  }
  if (lines.length === 0) return `pub trait ${traitName} {}`;
  return [`pub trait ${traitName} {`, ...lines, "}"].join("\n");
}

function header(revision) {
  return [
    "// Copyright (c) 2026 Cloudflare, Inc.",
    "// Licensed under the Apache 2.0 license found in the LICENSE file or at:",
    "// https://opensource.org/licenses/Apache-2.0",
    "",
    "// Generated by scripts/webidl-rust-codegen.mjs from WPT WebIDL interfaces; do not edit.",
    `// WPT revision: ${revision}.`,
  ].join("\n");
}

function splitTupleParts(item) {
  if (!item.startsWith("(") || !item.endsWith(")")) return null;
  const body = item.slice(1, -1);
  const parts = [];
  let depth = 0;
  let inString = false;
  let escaped = false;
  let start = 0;
  for (let index = 0; index < body.length; index++) {
    const ch = body[index];
    if (inString) {
      if (escaped) escaped = false;
      else if (ch === "\\") escaped = true;
      else if (ch === '"') inString = false;
      continue;
    }
    if (ch === '"') {
      inString = true;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") depth--;
    else if (ch === "," && depth === 0) {
      parts.push(body.slice(start, index).trim());
      start = index + 1;
    }
  }
  parts.push(body.slice(start).trim());
  return parts;
}

function formatSliceItem(item, itemPad) {
  if (item.length <= 60) return `${itemPad}${item},`;
  const parts = splitTupleParts(item);
  if (!parts || parts.length < 2) return `${itemPad}${item},`;
  return [
    `${itemPad}(`,
    ...parts.map((part) => `${itemPad}    ${part},`),
    `${itemPad}),`,
  ].join("\n");
}

function rustSliceField(indent, fieldName, items) {
  const pad = " ".repeat(indent);
  if (items.length === 0) return `${pad}${fieldName}: &[],`;
  const joined = items.join(", ");
  const inline = `&[${joined}]`;
  const line = `${pad}${fieldName}: ${inline},`;
  if (joined.length <= 60 && line.length < 100) return line;
  const innerPad = " ".repeat(indent + 4);
  return [
    `${pad}${fieldName}: &[`,
    ...items.map((item) => formatSliceItem(item, innerPad)),
    `${pad}],`,
  ].join("\n");
}

function formatConstant(value) {
  if (value.kind === "Int") return value.value.toString();
  if (value.kind === "Float") return floatLiteral(value.value);
  return value.value ? "true" : "false";
}

export function renderRuntime(model, revision) {
  const lines = [];
  lines.push(header(revision));
  lines.push("");
  lines.push("#![allow(dead_code, non_camel_case_types, non_snake_case, clippy::all)]");
  lines.push("");
  lines.push("use super::{WebIdlConst, WebIdlInterfaceMeta};");
  lines.push("");
  lines.push("pub const WEBIDL_INTERFACES: &[WebIdlInterfaceMeta] = &[");
  for (const iface of model.interfaces) {
    lines.push("    WebIdlInterfaceMeta {");
    lines.push(`        name: ${rustString(iface.name)},`);
    lines.push(`        parent: ${iface.parent ? `Some(${rustString(iface.parent)})` : "None"},`);
    lines.push(`        constructible: ${iface.constructible},`);
    lines.push(`        ctor_length: ${iface.ctor_length},`);
    lines.push(
      rustSliceField(
        8,
        "constants",
        iface.constants.map(
          (constant) =>
            `(${rustString(constant.name)}, WebIdlConst::${constant.kind}(${formatConstant(constant)}))`,
        ),
      ),
    );
    lines.push(
      rustSliceField(
        8,
        "methods",
        iface.methods.map(([name, length]) => `(${rustString(name)}, ${length})`),
      ),
    );
    lines.push(
      rustSliceField(
        8,
        "static_methods",
        iface.static_methods.map(([name, length]) => `(${rustString(name)}, ${length})`),
      ),
    );
    lines.push(
      rustSliceField(
        8,
        "unscopables",
        iface.unscopables.map((name) => rustString(name)),
      ),
    );
    lines.push(
      rustSliceField(
        8,
        "put_forwards",
        iface.put_forwards.map(([name, target]) => `(${rustString(name)}, ${rustString(target)})`),
      ),
    );
    lines.push(
      rustSliceField(
        8,
        "window_aliases",
        iface.window_aliases.map((name) => rustString(name)),
      ),
    );
    lines.push("    },");
  }
  lines.push("];");
  return `${lines.join("\n")}\n`;
}

export function renderTypes(model, revision, options = {}) {
  const requireCore = options.requireCore ?? true;
  const mapper = makeMapper(model);
  const usedHelpers = new Set();
  const blocks = [];
  for (const entry of model.enums) blocks.push(renderEnum(entry));
  for (const entry of model.dictionaries) {
    blocks.push(renderDictionary(entry, mapper, model, usedHelpers));
  }
  for (const [interfaceName, traitName] of CORE_TRAITS) {
    const record = model.interfaceByName.get(interfaceName);
    if (!record) {
      if (requireCore) throw new Error(`core WebIDL interface ${interfaceName} is missing`);
      continue;
    }
    blocks.push(renderTrait(record, traitName, mapper));
  }
  const helperNames = [...usedHelpers].sort(compareNames);
  const lines = [];
  lines.push(header(revision));
  lines.push("");
  lines.push("#![allow(dead_code, non_camel_case_types, non_snake_case, clippy::all)]");
  lines.push("");
  lines.push("use crate::binding_macros::{FromJs, IntoJs};");
  if (helperNames.length > 0) {
    const importLine = `use crate::idl::{${helperNames.join(", ")}};`;
    if (importLine.length <= 100) {
      lines.push(importLine);
    } else {
      lines.push("use crate::idl::{");
      let current = "    ";
      for (const name of helperNames) {
        const candidate = current === "    " ? `${current}${name},` : `${current} ${name},`;
        if (candidate.length <= 99) {
          current = candidate;
        } else {
          lines.push(current);
          current = `    ${name},`;
        }
      }
      if (current.trim().length > 0) lines.push(current);
      lines.push("};");
    }
  }
  lines.push("use wind::error::JsError;");
  lines.push("use wind::host::HostHooks;");
  lines.push("use wind::value::Value;");
  lines.push("use wind::vm::Vm;");
  lines.push("");
  lines.push(blocks.join("\n\n"));
  return `${lines.join("\n")}\n`;
}

export function renderGaps(model) {
  const migrated = {};
  for (const [interfaceName, traitName] of [...CORE_TRAITS].sort((a, b) =>
    compareNames(a[0], b[0]),
  )) {
    if (!model.interfaceByName.has(interfaceName)) {
      throw new Error(`core WebIDL interface ${interfaceName} is missing`);
    }
    migrated[interfaceName] = traitName;
  }
  const pending = {};
  for (const [interfaceName, reason] of [...PENDING_CORE].sort((a, b) =>
    compareNames(a[0], b[0]),
  )) {
    if (model.interfaceByName.has(interfaceName)) pending[interfaceName] = reason;
  }
  const payload = {
    $comment:
      "Typed WebIDL trait migration ledger for wave-wind. The migrated map names the typed Rust trait emitted in types.generated.rs for each interface; pending lists exposed core interfaces that still lack a typed trait, with the reason. Regenerate with node scripts/webidl-rust-codegen.mjs.",
    migrated,
    pending,
  };
  return `${JSON.stringify(payload, null, 2)}\n`;
}

function findMainWorktreeRoot() {
  try {
    const commonDir = execFileSync(
      "git",
      ["rev-parse", "--path-format=absolute", "--git-common-dir"],
      { cwd: root, encoding: "utf8" },
    ).trim();
    const configPath = path.join(commonDir, "config");
    if (fs.existsSync(configPath)) {
      const config = fs.readFileSync(configPath, "utf8");
      const match = /^\s*worktree\s*=\s*(.+)$/m.exec(config);
      if (match) return path.resolve(commonDir, match[1].trim());
    }
  } catch {
    return null;
  }
  return null;
}

async function loadWebidl2() {
  try {
    return await import("webidl2");
  } catch {
    // Fall through to local checkout resolution when node_modules is absent.
  }
  try {
    const require = createRequire(import.meta.url);
    const resolved = require.resolve("webidl2");
    return await import(pathToFileURL(resolved).href);
  } catch {
    // Fall through to scanning candidate node_modules directories.
  }
  const candidates = [];
  const addBase = (base) => candidates.push(path.join(base, "node_modules", "webidl2", "index.js"));
  for (const entry of (process.env.NODE_PATH ?? "").split(path.delimiter)) {
    if (entry) addBase(entry);
  }
  for (let dir = process.cwd(); ; dir = path.dirname(dir)) {
    addBase(dir);
    if (path.dirname(dir) === dir) break;
  }
  const mainRoot = findMainWorktreeRoot();
  if (mainRoot) {
    for (let dir = mainRoot; ; dir = path.dirname(dir)) {
      addBase(dir);
      if (path.dirname(dir) === dir) break;
    }
  }
  for (const candidate of candidates) {
    if (!fs.existsSync(candidate)) continue;
    try {
      return await import(pathToFileURL(candidate).href);
    } catch {
      // Try the next candidate.
    }
  }
  throw new Error("webidl2 is not installed; run pnpm install");
}

const webidl2 = await loadWebidl2();
const parse = webidl2.parse;

export function parseIdl(source) {
  return parse(source);
}

export function resolveWptDir(argv = process.argv) {
  const wptDirArg = argv.indexOf("--wpt-dir");
  if (wptDirArg >= 0 && !argv[wptDirArg + 1]) {
    throw new Error("--wpt-dir requires a directory");
  }
  return path.resolve(
    wptDirArg < 0
      ? process.env.KITESURF_WPT_IDL
        ? path.join(process.env.TEST_SRCDIR ?? "", process.env.KITESURF_WPT_IDL)
        : (process.env.KITESURF_WPT_DIR ?? path.join(root, ".wpt"))
      : argv[wptDirArg + 1],
  );
}

export function findWptDirCandidatesForTests() {
  const candidates = [];
  const seen = new Set();
  const add = (dir) => {
    if (!dir) return;
    const resolved = path.resolve(dir);
    if (!seen.has(resolved)) {
      seen.add(resolved);
      candidates.push(resolved);
    }
  };
  if (process.env.KITESURF_WPT_DIR) add(process.env.KITESURF_WPT_DIR);
  if (process.env.KITESURF_WPT_IDL) {
    add(path.join(process.env.TEST_SRCDIR ?? "", process.env.KITESURF_WPT_IDL));
  }
  add(path.join(root, ".wpt"));
  const mainRoot = findMainWorktreeRoot();
  for (const start of [root, mainRoot]) {
    if (!start) continue;
    for (let dir = start; ; dir = path.dirname(dir)) {
      add(path.join(dir, ".wpt"));
      if (path.dirname(dir) === dir) break;
    }
  }
  return candidates.filter((candidate) =>
    fs.existsSync(path.join(candidate, "interfaces", "dom.idl")),
  );
}

export function findWptDirForTests() {
  return findWptDirCandidatesForTests()[0] ?? null;
}

export function parseSpecs(specs, wptDir) {
  return specs.map((spec) => {
    const input = path.join(wptDir, "interfaces", `${spec}.idl`);
    if (!fs.existsSync(input)) {
      throw new Error(`.wpt/interfaces/${spec}.idl is missing; run pnpm wpt:setup first`);
    }
    return parse(fs.readFileSync(input, "utf8"));
  });
}

function readRevision() {
  const revisionPath = path.join(root, "tests/wpt-revision.json");
  if (!fs.existsSync(revisionPath)) return "unknown";
  try {
    return JSON.parse(fs.readFileSync(revisionPath, "utf8")).revision ?? "unknown";
  } catch {
    return "unknown";
  }
}

async function main() {
  const argv = process.argv.slice(2);
  const check = argv.includes("--check");
  const wptDir = resolveWptDir(process.argv);
  const revision = readRevision();
  const model = buildIdlModel(parseSpecs(SPECS, wptDir));
  const outputs = [
    [RUNTIME_OUTPUT, renderRuntime(model, revision)],
    [TYPES_OUTPUT, renderTypes(model, revision)],
    [GAPS_OUTPUT, renderGaps(model)],
  ];
  let stale = false;
  for (const [output, generated] of outputs) {
    const outputPath = path.join(root, output);
    if (check) {
      if (!fs.existsSync(outputPath) || fs.readFileSync(outputPath, "utf8") !== generated) {
        console.error(`${output} is stale; run node scripts/webidl-rust-codegen.mjs`);
        stale = true;
      }
    } else {
      fs.mkdirSync(path.dirname(outputPath), { recursive: true });
      fs.writeFileSync(outputPath, generated);
      console.log(`generated ${output}`);
    }
  }
  if (stale) process.exitCode = 1;
}

const isMain = process.argv[1] !== undefined && path.resolve(process.argv[1]) === scriptPath;
if (isMain) await main();
