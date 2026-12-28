// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend A (`gale-wind-v1`): lowers backend-agnostic `ts_aot_ir::ModuleIr` into self-contained
//! `.gale.wasm` artifacts stamped with `ks.abi` (`KS_ABI_VERSION = 1`) and `ks.meta` custom
//! sections, paired with `app.js` fallback and `aot-report.json` agent diagnostics.

pub mod synth;
pub mod workloads;

use gale::{Hints, Options, Output};
use ts_aot_ir::{
    AotBackend, AotReport, ExternalTypes, KS_ABI_VERSION, ModuleIr, append_abi_section,
    append_meta_section, compile_to_ir,
};
use wind::vm::Vm;

/// Controls which Visit-0 Gale AOT backend features are enabled.
#[derive(Clone, Copy, Debug)]
pub struct AotConfig {
    /// Emit per-site Tier 1 soundness proofs (`gale::Hints`); false = static profile only.
    pub use_hints: bool,
    /// Gale compiler option bits (defaults to `15` = direct + facts + inline + alloc + objects).
    pub gale_bits: u32,
}

impl Default for AotConfig {
    fn default() -> Self {
        Self {
            use_hints: true,
            gale_bits: 15,
        }
    }
}

/// Complete output of the Gale-Wind AOT backend (`ks-abi-v1`).
pub struct AotArtifact {
    pub ir: ModuleIr,
    pub js: String,
    pub profile_text: String,
    pub hints: Hints,
    pub hints_text: String,
    pub report: AotReport,
    /// Self-contained `.gale.wasm` carrying both `ks.abi` and `ks.meta` custom sections.
    pub wasm: Vec<u8>,
    pub meta: Vec<u8>,
    pub log: String,
}

/// Gale-Wind AOT backend implementing `ts_aot_ir::AotBackend`.
#[derive(Clone, Copy, Debug, Default)]
pub struct GaleWindBackend {
    pub cfg: AotConfig,
}

impl AotBackend for GaleWindBackend {
    type Artifact = AotArtifact;

    fn name(&self) -> &'static str {
        "gale-wind-v1"
    }

    fn emit(&self, module: &ModuleIr) -> Result<Self::Artifact, String> {
        let mut realm = wind::realm::Realm::new_unshared().map_err(|e| format!("{e:?}"))?;
        let synth = synth::synthesize(&mut realm.vm, module)?;
        let profile_text = synth.profile_text.clone();
        let hints_text = synth.hints.to_text();

        let mut compile_realm = wind::realm::Realm::new_unshared().map_err(|e| format!("{e:?}"))?;
        let mut opt = Options::from_bits(self.cfg.gale_bits);
        opt.visits = None;
        let hints_arg = self.cfg.use_hints.then_some(&synth.hints);
        let Output {
            mut wasm,
            meta,
            log,
        } = compile_with_vm(
            &mut compile_realm.vm,
            &module.js_source,
            &profile_text,
            hints_arg,
            opt,
        )?;
        append_abi_section(&mut wasm, KS_ABI_VERSION);
        append_meta_section(&mut wasm, &meta);

        Ok(AotArtifact {
            ir: module.clone(),
            js: module.js_source.clone(),
            profile_text,
            hints: synth.hints,
            hints_text,
            report: synth.report,
            wasm,
            meta,
            log,
        })
    }
}

/// Lowers TypeScript to `ModuleIr` and emits `.gale.wasm` via `GaleWindBackend`.
pub fn compile_ts(file: &str, ts_source: &str, cfg: AotConfig) -> Result<AotArtifact, String> {
    compile_ts_with_external(file, ts_source, None, cfg)
}

/// Lowers TypeScript with optional `ExternalTypes` (from `tsrs`/`rolldown`) via `GaleWindBackend`.
pub fn compile_ts_with_external(
    file: &str,
    ts_source: &str,
    ext: Option<&ExternalTypes>,
    cfg: AotConfig,
) -> Result<AotArtifact, String> {
    let module = compile_to_ir(file, ts_source, ext);
    GaleWindBackend { cfg }.emit(&module)
}

fn compile_with_vm(
    vm: &mut Vm,
    js: &str,
    profile_text: &str,
    hints: Option<&Hints>,
    opt: Options,
) -> Result<Output, String> {
    let profile = wind::vm::gale::profile::Profile::parse(profile_text)
        .ok_or_else(|| "synthesized profile failed to parse".to_owned())?;
    gale::compile_profile(vm, &[js], profile, hints, opt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_aot_ir::{DowngradeReason, read_abi_version, read_meta_section};

    #[test]
    fn compiles_all_workloads_through_ir_backend_with_abi_and_meta() {
        let backend = GaleWindBackend::default();
        assert_eq!(backend.name(), "gale-wind-v1");
        for w in workloads::all() {
            let art = compile_ts(w.name, w.ts, AotConfig::default())
                .unwrap_or_else(|e| panic!("{} failed: {e}", w.name));
            assert_eq!(read_abi_version(&art.wasm), Some(KS_ABI_VERSION));
            assert_eq!(read_meta_section(&art.wasm), Some(art.meta.as_slice()));
            assert!(
                art.log.contains("0 not found in the source"),
                "{}: unexpected log: {}",
                w.name,
                art.log
            );
            assert!(
                art.report.tier1_sites > 0 || w.name == "hostile_casts",
                "{}: expected Tier 1 sites",
                w.name
            );
        }
    }

    #[test]
    fn hostile_casts_reports_downgrades_and_keeps_tier2_guards() {
        let w = workloads::by_name("hostile_casts").expect("hostile_casts workload");
        let art = compile_ts(w.name, w.ts, AotConfig::default()).expect("compile hostile_casts");
        let reasons: Vec<DowngradeReason> =
            art.report.diagnostics.iter().map(|d| d.reason).collect();
        assert!(reasons.contains(&DowngradeReason::UnsafeCast));
        assert!(reasons.contains(&DowngradeReason::JsonParseUnvalidated));
        assert!(reasons.contains(&DowngradeReason::UncheckedArrayIndex));
        let json = art.report.to_json();
        assert!(json.contains("UNSAFE_CAST"));
        assert!(json.contains("JSON_PARSE_UNVALIDATED"));
        assert!(json.contains("UNCHECKED_ARRAY_INDEX"));
    }

    #[test]
    fn hints_shrink_tier1_numeric_wasm() {
        let w = workloads::by_name("numeric_nbody").expect("numeric_nbody");
        let with_hints = compile_ts(
            w.name,
            w.ts,
            AotConfig {
                use_hints: true,
                gale_bits: 15,
            },
        )
        .expect("with hints");
        let without_hints = compile_ts(
            w.name,
            w.ts,
            AotConfig {
                use_hints: false,
                gale_bits: 15,
            },
        )
        .expect("without hints");
        assert!(
            with_hints.wasm.len() < without_hints.wasm.len(),
            "expected hints to shrink wasm: with={} without={}",
            with_hints.wasm.len(),
            without_hints.wasm.len()
        );
    }

    #[test]
    fn open_shape_escape_keeps_map_guards() {
        let ts = r#"
interface Boxed { x: number; }
function mutateAndRead(b: Boxed): number {
  delete b.x;
  return b.x;
}
mutateAndRead({ x: 1 });
"#;
        let art = compile_ts("open.ts", ts, AotConfig::default()).expect("compile open");
        assert!(!art.ir.shape("Boxed").expect("Boxed").closed);
        assert!(
            art.report
                .diagnostics
                .iter()
                .any(|d| d.reason == DowngradeReason::OpenObjectShape)
        );
    }

    #[test]
    fn cfg_branch_join_and_plain_array_never_emit_unsound_proofs() {
        let js = r#"
function branchMix(c) {
  let x = "hello";
  if (c) { x = 1; } else { return x + 1; }
  const a = [1, 2, 3];
  return a[0] + (x >>> 0);
}
branchMix(false);
"#;
        let art = compile_ts("sound.js", js, AotConfig::default()).expect("compile sound.js");
        assert_eq!(art.js, js);
        let f_idx = art
            .ir
            .functions
            .iter()
            .position(|f| f.name == "branchMix")
            .expect("branchMix");
        assert!(art.ir.functions[f_idx].has_unsafe_boundary);
        for fh in &art.hints.fns {
            assert!(
                fh.param_types.is_empty(),
                "untyped JS function must not emit param_types proofs"
            );
            for &flags in fh.sites.values() {
                assert_eq!(
                    flags & (gale::proof::ARRAY_KIND | gale::proof::NO_HOLE | gale::proof::BOUNDS),
                    0,
                    "plain JS array must never emit ARRAY_KIND/NO_HOLE/BOUNDS proofs"
                );
            }
        }
    }
}
