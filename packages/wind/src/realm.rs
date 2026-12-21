// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Realm intrinsics, the prebuilt `RealmSnapshot`, and script evaluation.

use std::sync::OnceLock;

use crate::builtins::install_bootstrap_realm;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::{HostClassIds, Vm};

/// `TypedArrayData::kind` for `Int8Array`.
pub const TYPED_INT8: u8 = 0;
/// `TypedArrayData::kind` for `Uint8Array`.
pub const TYPED_UINT8: u8 = 1;
/// `TypedArrayData::kind` for `Uint8ClampedArray`.
pub const TYPED_UINT8_CLAMPED: u8 = 2;
/// `TypedArrayData::kind` for `Int16Array`.
pub const TYPED_INT16: u8 = 3;
/// `TypedArrayData::kind` for `Uint16Array`.
pub const TYPED_UINT16: u8 = 4;
/// `TypedArrayData::kind` for `Int32Array`.
pub const TYPED_INT32: u8 = 5;
/// `TypedArrayData::kind` for `Uint32Array`.
pub const TYPED_UINT32: u8 = 6;
/// `TypedArrayData::kind` for `Float32Array`.
pub const TYPED_FLOAT32: u8 = 7;
/// `TypedArrayData::kind` for `Float64Array`.
pub const TYPED_FLOAT64: u8 = 8;
/// `TypedArrayData::kind` for `Float16Array`.
pub const TYPED_FLOAT16: u8 = 9;
/// `TypedArrayData::kind` for `BigInt64Array`.
pub const TYPED_BIGINT64: u8 = 10;
/// `TypedArrayData::kind` for `BigUint64Array`.
pub const TYPED_BIGUINT64: u8 = 11;
/// `TypedArrayData::kind` sentinel for `DataView` objects.
pub const TYPED_DATA_VIEW: u8 = 255;

/// Returns the element width in bytes for a typed array kind, or 0 for `DataView`.
#[inline]
pub const fn typed_elem_size(kind: u8) -> usize {
    match kind {
        TYPED_INT8 | TYPED_UINT8 | TYPED_UINT8_CLAMPED => 1,
        TYPED_INT16 | TYPED_UINT16 | TYPED_FLOAT16 => 2,
        TYPED_INT32 | TYPED_UINT32 | TYPED_FLOAT32 => 4,
        TYPED_FLOAT64 | TYPED_BIGINT64 | TYPED_BIGUINT64 => 8,
        _ => 0,
    }
}

/// Coupling constants between the VM and its bootstrap realm.
/// The bootstrap installs core prototypes once; fresh realms clone the snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Intrinsics {
    pub object_proto: Option<ObjectId>,
    pub function_proto: Option<ObjectId>,
    pub array_proto: Option<ObjectId>,
    pub string_proto: Option<ObjectId>,
    pub number_proto: Option<ObjectId>,
    pub boolean_proto: Option<ObjectId>,
    pub error_proto: Option<ObjectId>,
    pub type_error_proto: Option<ObjectId>,
    pub range_error_proto: Option<ObjectId>,
    pub reference_error_proto: Option<ObjectId>,
    pub syntax_error_proto: Option<ObjectId>,
    pub eval_error_proto: Option<ObjectId>,
    pub uri_error_proto: Option<ObjectId>,
    pub regexp_proto: Option<ObjectId>,
    pub bigint_proto: Option<ObjectId>,
    pub array_buffer_proto: Option<ObjectId>,
    pub typed_array_proto: Option<ObjectId>,
    pub uint8_array_proto: Option<ObjectId>,
    pub uint32_array_proto: Option<ObjectId>,
    pub int32_array_proto: Option<ObjectId>,
    pub float64_array_proto: Option<ObjectId>,
    pub data_view_proto: Option<ObjectId>,
    pub host_classes: HostClassIds,
}

struct BootstrapHost;

impl HostHooks<Vm> for BootstrapHost {}

/// One live JavaScript realm: a VM with bootstrap intrinsics installed.
pub struct Realm {
    /// The register VM owning the heap, atoms, chunks, and globals.
    pub vm: Vm,
    /// Core prototype ids installed by the bootstrap.
    pub intrinsics: Intrinsics,
}

impl Realm {
    /// Builds a fresh realm from the shared snapshot.
    pub fn new() -> Result<Self, JsError> {
        Ok(RealmSnapshot::shared()?.instantiate())
    }

    /// Builds a fresh realm directly without caching a static snapshot copy.
    pub fn new_unshared() -> Result<Self, JsError> {
        let mut vm = Vm::new();
        let mut host = BootstrapHost;
        let intrinsics = install_bootstrap_realm(&mut vm, &mut host)?;
        vm.intrinsics = intrinsics;
        Ok(Self { vm, intrinsics })
    }

    /// Parses, compiles, and executes `src`, returning its completion value.
    pub fn eval_value(
        &mut self,
        src: &str,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.vm.eval_source(src, host)
    }
}

/// Prebuilt realm state cloned with one `memcpy` per owning buffer.
#[derive(Clone)]
pub struct RealmSnapshot {
    vm: Vm,
    intrinsics: Intrinsics,
}

static SHARED_SNAPSHOT: OnceLock<Result<RealmSnapshot, JsError>> = OnceLock::new();

impl RealmSnapshot {
    /// Builds a realm snapshot with the bootstrap builtins installed.
    pub fn build() -> Result<Self, JsError> {
        let mut vm = Vm::new();
        let mut host = BootstrapHost;
        let intrinsics = install_bootstrap_realm(&mut vm, &mut host)?;
        vm.intrinsics = intrinsics;
        shrink_snapshot(&mut vm);
        Ok(Self { vm, intrinsics })
    }

    /// Returns the process-wide lazily built snapshot.
    pub fn shared() -> Result<&'static Self, JsError> {
        match SHARED_SNAPSHOT.get_or_init(Self::build) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => Err(error.clone()),
        }
    }

    /// Clones the initialized VM state into an independent fresh realm.
    pub fn instantiate(&self) -> Realm {
        Realm {
            vm: self.vm.clone(),
            intrinsics: self.intrinsics,
        }
    }
}

fn shrink_snapshot(vm: &mut Vm) {
    vm.heap.cells.shrink_to_fit();
    vm.heap.page_class.shrink_to_fit();
    vm.globals.shrink_to_fit();
    vm.global_index.shrink_to_fit();
    vm.natives.shrink_to_fit();
    vm.native_objects.shrink_to_fit();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_instances_are_independent() {
        let snapshot = RealmSnapshot::build().expect("snapshot");
        let mut first = snapshot.instantiate();
        let mut second = snapshot.instantiate();
        let mut host = crate::DefaultHost;
        let value = first
            .eval_value("var x = 41; x + 1", &mut host)
            .expect("first eval");
        assert_eq!(value.as_i32(), Some(42));
        let error = second
            .eval_value("x", &mut host)
            .expect_err("isolated global");
        assert_eq!(error.kind, crate::error::ErrorKind::ReferenceError);
        assert_eq!(crate::eval_fresh("2 * 3").expect("fresh"), "6");
        assert_eq!(
            crate::eval_fresh("typeof missingName").expect("fresh"),
            "undefined"
        );
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn extract_template(text: &str, marker: &str) -> Option<String> {
        let idx = text.find(marker)?;
        let body_start = idx + marker.len();
        let bytes = text.as_bytes();
        let mut i = body_start;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'`' {
                return Some(unescape_template(&text[body_start..i]));
            }
            i += 1;
        }
        None
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn unescape_template(body: &str) -> String {
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('\\') | Some('`') | Some('$') => out.push(chars.next().unwrap_or('\\')),
                Some('\n') => {
                    chars.next();
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                    chars.next();
                }
                None => out.push('\\'),
            }
        }
        out
    }

    #[cfg(not(feature = "gc_zeal"))]
    fn compile_case_source(text: &str) -> Option<String> {
        let chunk = extract_template(text, "chunks.push(`")?;
        let footer = extract_template(text, "const footer = `")?;
        let mut out = String::new();
        for i in 0..80usize {
            let piece = chunk
                .replace("${i + 3}", &(i + 3).to_string())
                .replace("${i}", &i.to_string());
            out.push_str(&piece);
        }
        let makers = (0..80)
            .map(|i| format!("make{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let helpers = (0..80)
            .map(|i| format!("helper{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(
            &footer
                .replace("${makers.join(\", \")}", &makers)
                .replace("${helpers.join(\", \")}", &helpers),
        );
        Some(out)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[test]
    fn core_boa_cases_have_exact_output_parity() {
        let text = include_str!("../../../scripts/hotpath/boa-cases.mjs");
        let specs = [
            ("numeric", "const numericSource = `", "12171917"),
            ("crypto", "const cryptoSource = `", "759605511"),
            ("oop", "const oopSource = `", "2227002"),
            ("splay", "const splaySource = `", "53827"),
            ("compile", "const compile = compileSource();", "517780"),
            ("deltablue", "const deltaBlueSource = `", "27767"),
            ("raytrace", "const raytraceSource = `", "-1238481180"),
            ("binary", "const binarySource = `", "-1270328464"),
        ];
        for (name, marker, expected) in specs {
            let source = if name == "compile" {
                compile_case_source(text).expect("compile case")
            } else {
                extract_template(text, marker).expect("case source")
            };
            let got = crate::eval_fresh(&source).unwrap_or_else(|error| {
                panic!("boa.{name} failed: {error}");
            });
            assert_eq!(got, expected, "boa.{name}");
        }
        assert_eq!(crate::eval_fresh("1 + 1").expect("negative control"), "2");
    }
}
