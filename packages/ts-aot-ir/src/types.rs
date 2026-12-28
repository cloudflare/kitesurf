// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend-agnostic static types, 3-tier soundness classification, closed object shapes, and
//! structured JSON agent diagnostics (`aot-report.json`). Completely independent of Wind/Gale.

use std::fmt::Write as _;

/// Stable identifier of a closed object shape within a `ModuleIr`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ShapeId(pub u32);

/// TypedArray element kinds (`0..=8`, aligned with ECMAScript TypedArray variants).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TypedArrayKind {
    Int8 = 0,
    Uint8 = 1,
    Uint8Clamped = 2,
    Int16 = 3,
    Uint16 = 4,
    Int32 = 5,
    Uint32 = 6,
    Float32 = 7,
    Float64 = 8,
}

impl TypedArrayKind {
    /// Parses a TypeScript TypedArray type name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Int8Array" => Some(Self::Int8),
            "Uint8Array" => Some(Self::Uint8),
            "Uint8ClampedArray" => Some(Self::Uint8Clamped),
            "Int16Array" => Some(Self::Int16),
            "Uint16Array" => Some(Self::Uint16),
            "Int32Array" => Some(Self::Int32),
            "Uint32Array" => Some(Self::Uint32),
            "Float32Array" => Some(Self::Float32),
            "Float64Array" => Some(Self::Float64),
            _ => None,
        }
    }

    /// Element IR type produced when reading from this TypedArray.
    pub fn elem_type(self) -> IrType {
        match self {
            Self::Int8
            | Self::Uint8
            | Self::Uint8Clamped
            | Self::Int16
            | Self::Uint16
            | Self::Int32 => IrType::I32,
            Self::Uint32 | Self::Float32 | Self::Float64 => IrType::F64,
        }
    }
}

/// Backend-agnostic static type in `ts-aot-ir`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IrType {
    /// Proven 32-bit signed integer (`i32`).
    I32,
    /// IEEE-754 double-precision `number` (`f64`).
    F64,
    Bool,
    Str,
    Null,
    Undef,
    /// Closed or open object shape referenced by `ShapeId` or name.
    Struct(String),
    /// Dense JS array with known element type.
    Array(Box<IrType>),
    TypedArray(TypedArrayKind),
    Any,
    Unknown,
}

impl IrType {
    /// Whether this type carries concrete static information (neither `any` nor `unknown`).
    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Any | Self::Unknown)
    }

    /// Whether this type is numeric (`I32` or `F64`).
    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::I32 | Self::F64)
    }
}

/// Closed object shape descriptor (e.g. from an `interface` or closed object literal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeDef {
    pub id: ShapeId,
    pub name: String,
    pub fields: Vec<(String, IrType)>,
    /// True until escape analysis sees `delete`, dynamic key writes, or prototype mutation.
    pub closed: bool,
}

/// 3-tier soundness classification for every value and instruction.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Tier {
    /// Proven sound: unboxed codegen with zero redundant checks or deopt guards.
    Tier1Proven,
    /// Speculative guarded: known static type across an untrusted boundary; deopts cleanly.
    Tier2Guarded,
    /// Dynamic: untyped (`any`/`unknown`/megamorphic); stays on dynamic fallback path.
    Tier3Dynamic,
}

impl Tier {
    /// Stable label used in `aot-report.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tier1Proven => "tier1-proven",
            Self::Tier2Guarded => "tier2-guarded",
            Self::Tier3Dynamic => "tier3-dynamic",
        }
    }
}

/// Structured downgrade reason codes emitted in `aot-report.json`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DowngradeReason {
    UncheckedArrayIndex,
    UnsafeCast,
    AnyEscape,
    JsonParseUnvalidated,
    OpenObjectShape,
    UntypedNpmDep,
    DynamicPropertyKey,
    MutableArrayCovariance,
}

impl DowngradeReason {
    /// Stable code matching the `aot-report.json` schema.
    pub fn code(self) -> &'static str {
        match self {
            Self::UncheckedArrayIndex => "UNCHECKED_ARRAY_INDEX",
            Self::UnsafeCast => "UNSAFE_CAST",
            Self::AnyEscape => "ANY_ESCAPE",
            Self::JsonParseUnvalidated => "JSON_PARSE_UNVALIDATED",
            Self::OpenObjectShape => "OPEN_OBJECT_SHAPE",
            Self::UntypedNpmDep => "UNTYPED_NPM_DEP",
            Self::DynamicPropertyKey => "DYNAMIC_PROPERTY_KEY",
            Self::MutableArrayCovariance => "MUTABLE_ARRAY_COVARIANCE",
        }
    }
}

/// Source location attached to IR instructions and diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub file: String,
    pub line: u32,
    pub col: u32,
}

/// Actionable downgrade diagnostic aimed at agents tightening TypeScript for AOT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub function: String,
    pub tier: Tier,
    pub reason: DowngradeReason,
    pub impact: String,
    pub hint: String,
}

/// Structured AOT compilation report emitted alongside `.gale.wasm` / `.gc.wasm`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AotReport {
    pub tier1_sites: usize,
    pub tier2_sites: usize,
    pub tier3_sites: usize,
    pub guards_eliminated: usize,
    pub diagnostics: Vec<Diagnostic>,
}

impl AotReport {
    /// Serializes the report as compact JSON without external serializer dependencies.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        let _ = write!(
            out,
            "\"summary\":{{\"tier1_sites\":{},\"tier2_sites\":{},\"tier3_sites\":{},\"guards_eliminated\":{}}},\"diagnostics\":[",
            self.tier1_sites, self.tier2_sites, self.tier3_sites, self.guards_eliminated
        );
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"file\":\"{}\",\"line\":{},\"col\":{},\"function\":\"{}\",\"tier\":\"{}\",\"reason\":\"{}\",\"impact\":\"{}\",\"hint\":\"{}\"}}",
                json_escape(&d.file),
                d.line,
                d.col,
                json_escape(&d.function),
                d.tier.as_str(),
                d.reason.code(),
                json_escape(&d.impact),
                json_escape(&d.hint),
            );
        }
        out.push_str("]}");
        out
    }
}

/// Escapes a string for JSON embedding.
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}
