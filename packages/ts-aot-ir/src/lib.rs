// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend-agnostic Typed SSA IR, 3-tier soundness analysis, agent diagnostics (`aot-report.json`),
//! and backend seam (`AotBackend`) shared by Gale-Wind AOT and future WasmGC backends.

pub mod backend;
pub mod frontend;
pub mod ir;
pub mod soundness;
pub mod typed_hir;
pub mod types;

pub use backend::{
    AotBackend, KS_ABI_SECTION, KS_ABI_VERSION, KS_META_SECTION, append_abi_section,
    append_custom_section, append_meta_section, read_abi_version, read_custom_section,
    read_meta_section,
};
pub use frontend::{ExternalTypes, lower_ts_to_ir};
pub use ir::{BlockId, BlockIr, FnId, FnIr, GuardKind, Inst, InstKind, ModuleIr, Terminator, ValueId};
pub use soundness::analyze_and_optimize;
pub use typed_hir::{ExprKind, HirContext, TypedBody, TypedExpr, TypedStmt, lower_body};
pub use types::{
    AotReport, Diagnostic, DowngradeReason, IrType, ShapeDef, ShapeId, Span, Tier, TypedArrayKind,
    json_escape,
};

/// Parses TypeScript source, runs soundness & escape analysis + guard optimization, and returns
/// the validated `ModuleIr` ready for any `AotBackend`.
pub fn compile_to_ir(file: &str, ts: &str, ext: Option<&ExternalTypes>) -> ModuleIr {
    let mut module = lower_ts_to_ir(file, ts, ext);
    analyze_and_optimize(&mut module);
    module
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_all_eight_downgrade_reasons() {
        let ts = r#"
import { foo } from "untyped-pkg";
interface OpenRec {
  [key: string]: number;
}
interface ClosedBox {
  x: number;
}
export function mixed(
  a: any,
  arr: number[],
  idx: number,
  box: ClosedBox,
  dynKey: string
): number {
  delete box.x;
  const parsed = JSON.parse("{}") as ClosedBox;
  const castVal = (a as number) + 1;
  arr.push(a);
  const v = arr[idx];
  const d = box[dynKey];
  return castVal + parsed.x + v + d;
}
"#;
        let module = compile_to_ir("mixed.ts", ts, None);
        let reasons: Vec<DowngradeReason> =
            module.report.diagnostics.iter().map(|d| d.reason).collect();
        for want in [
            DowngradeReason::UntypedNpmDep,
            DowngradeReason::OpenObjectShape,
            DowngradeReason::AnyEscape,
            DowngradeReason::JsonParseUnvalidated,
            DowngradeReason::UnsafeCast,
            DowngradeReason::MutableArrayCovariance,
            DowngradeReason::UncheckedArrayIndex,
            DowngradeReason::DynamicPropertyKey,
        ] {
            assert!(
                reasons.contains(&want),
                "missing {:?} in {:?}",
                want,
                reasons
            );
        }
        assert!(
            !module.shape("ClosedBox").expect("ClosedBox").closed,
            "ClosedBox should be marked open after delete/dynamic key escape"
        );
        let json = module.report.to_json();
        assert!(json.contains("UNCHECKED_ARRAY_INDEX"));
        assert!(json.contains("MUTABLE_ARRAY_COVARIANCE"));
        assert!(json.contains("DYNAMIC_PROPERTY_KEY"));
        assert!(json.contains("UNTYPED_NPM_DEP"));
    }

    #[test]
    fn eliminates_duplicate_guards_and_dumps_ir() {
        let mut module = compile_to_ir(
            "clean.ts",
            "export function add(a: number, b: number): number { return a + b; }",
            None,
        );
        let bb = &mut module.functions[0].blocks[0];
        let dup = bb.insts[1].clone();
        bb.insts.push(dup);
        analyze_and_optimize(&mut module);
        assert!(module.report.guards_eliminated >= 1);
        let dump = module.dump_ir();
        assert!(dump.contains("export fn @add"));
    }

    #[test]
    fn custom_wasm_abi_and_meta_sections_roundtrip() {
        let mut wasm = b"\0asm\x01\x00\x00\x00".to_vec();
        append_abi_section(&mut wasm, KS_ABI_VERSION);
        append_meta_section(&mut wasm, b"gale-link-bytes");
        assert_eq!(read_abi_version(&wasm), Some(KS_ABI_VERSION));
        assert_eq!(read_meta_section(&wasm), Some(&b"gale-link-bytes"[..]));
    }

    #[test]
    fn parses_external_types_json_and_lowers_typed_body() {
        let ext_json = r#"{
            "typed_packages": ["@cloudflare/typed-math"],
            "fn_returns": { "extDot": "number" },
            "shapes": { "Point": { "x": "number", "y": "number" } }
        }"#;
        let ext = ExternalTypes::from_json(ext_json).expect("parse ExternalTypes JSON");
        assert_eq!(ext.typed_packages, vec!["@cloudflare/typed-math"]);
        assert_eq!(ext.fn_returns.get("extDot"), Some(&IrType::F64));
        assert_eq!(ext.shapes.get("Point").map(Vec::len), Some(2));

        let ts = r#"
import { extDot } from "@cloudflare/typed-math";
function distSq(a: Point, b: Point): number {
  const dx: number = a.x - b.x;
  const dy: number = a.y - b.y;
  return dx * dx + dy * dy;
}
"#;
        let module = compile_to_ir("geom.ts", ts, Some(&ext));
        assert!(
            module.report.diagnostics.is_empty(),
            "unexpected diags: {:?}",
            module.report.diagnostics
        );
        let f = module.function("distSq").expect("distSq");
        assert!(f.typed_body.is_some(), "expected structured typed_body");
    }

    #[test]
    fn preserves_plain_js_contextual_keywords_regex_templates_and_utf8() {
        let js = r#"
var interface = 1;
var type = 2;
var as = 3;
function check(e, y = e ? type : as, { z } = { z: interface }) {
  if (e && e.type === 'cast') return y + z;
  const rx = /a"b'c\/interface foo {/;
  const tpl = `head ${`nested ${e.type}`} tail`;
  let ℘ = as + type;
  return rx.test(tpl) ? ℘ : 0;
}
"#;
        let module = compile_to_ir("sloppy.js", js, None);
        assert_eq!(
            module.js_source, js,
            "plain JS must survive TS stripping byte-for-byte"
        );
    }
}
