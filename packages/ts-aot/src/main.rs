// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CLI entrypoint for `ts-aot`: `--compile` for Rolldown/Vite, `--synth-js`/`--synth-batch`
//! for Visit-0 JS synthesis, and default mode for `bench/bench.mjs` workloads JSON.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use ts_aot::{AotConfig, compile_ts, compile_ts_with_external, synth, workloads};
use ts_aot_ir::{ExternalTypes, compile_to_ir, json_escape, read_abi_version};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--compile") => {
            if let Err(err) = run_compile(&args[1..]) {
                eprintln!("ts-aot: {err}");
                std::process::exit(1);
            }
        }
        Some("--synth-js") => {
            if let Err(err) = run_synth_js(&args[1..]) {
                eprintln!("ts-aot: {err}");
                std::process::exit(1);
            }
        }
        Some("--synth-batch") => {
            if let Err(err) = run_synth_batch() {
                eprintln!("ts-aot: {err}");
                std::process::exit(1);
            }
        }
        other => emit_workloads_json(other),
    }
}

struct SynthOut {
    js: String,
    profile: String,
    hints: String,
    report: String,
    tier1: usize,
    tier2: usize,
    tier3: usize,
}

fn synth_one(
    realm: &mut wind::realm::Realm,
    id: &str,
    source: &str,
    ext: Option<&ExternalTypes>,
) -> (String, Result<SynthOut, String>) {
    let module = compile_to_ir(id, source, ext);
    let js = module.js_source.clone();
    match synth::synthesize(&mut realm.vm, &module) {
        Ok(res) => (
            js.clone(),
            Ok(SynthOut {
                js,
                profile: res.profile_text,
                hints: res.hints.to_text(),
                report: res.report.to_json(),
                tier1: res.report.tier1_sites,
                tier2: res.report.tier2_sites,
                tier3: res.report.tier3_sites,
            }),
        ),
        Err(err) => (js, Err(err)),
    }
}

fn format_synth_line(id: &str, js: &str, result: Result<SynthOut, String>) -> String {
    match result {
        Ok(out) => format!(
            "{{\"id\":\"{}\",\"ok\":true,\"js\":\"{}\",\"profile\":\"{}\",\"hints\":\"{}\",\"report\":{},\"tier1\":{},\"tier2\":{},\"tier3\":{}}}",
            json_escape(id),
            json_escape(&out.js),
            json_escape(&out.profile),
            json_escape(&out.hints),
            out.report,
            out.tier1,
            out.tier2,
            out.tier3,
        ),
        Err(err) => format!(
            "{{\"id\":\"{}\",\"ok\":false,\"js\":\"{}\",\"error\":\"{}\"}}",
            json_escape(id),
            json_escape(js),
            json_escape(&err),
        ),
    }
}

fn run_synth_js(args: &[String]) -> Result<(), String> {
    let mut path: Option<&str> = None;
    let mut ext_path: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--external-types" => {
                i += 1;
                ext_path = Some(args.get(i).ok_or("--external-types requires a path")?);
            }
            other if path.is_none() => path = Some(other),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    let path = path.ok_or("missing input JS file")?;
    let source = fs::read_to_string(path).map_err(|e| format!("failed to read {path}: {e}"))?;
    let ext = match ext_path {
        Some(p) => {
            let raw = fs::read_to_string(p).map_err(|e| format!("failed to read {p}: {e}"))?;
            Some(ExternalTypes::from_json(&raw)?)
        }
        None => None,
    };
    let mut realm = wind::realm::Realm::new_unshared().map_err(|e| format!("{e:?}"))?;
    let (js, res) = synth_one(&mut realm, path, &source, ext.as_ref());
    println!("{}", format_synth_line(path, &js, res));
    Ok(())
}

/// Framed batch synthesizer: reads `<id>\t<byte_len>\n<utf8 bytes>` on stdin, writes JSONL.
fn run_synth_batch() -> Result<(), String> {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    let mut realm = wind::realm::Realm::new_unshared().map_err(|e| format!("{e:?}"))?;
    let mut header = String::new();
    loop {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .map_err(|e| format!("stdin read error: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = header.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let Some((id, len_str)) = trimmed.rsplit_once('\t') else {
            return Err(format!("invalid batch header: {trimmed}"));
        };
        let byte_len: usize = len_str
            .parse()
            .map_err(|e| format!("invalid byte length `{len_str}`: {e}"))?;
        let mut buf = vec![0u8; byte_len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("short read for `{id}`: {e}"))?;
        let source = String::from_utf8_lossy(&buf).into_owned();
        let (js, res) = match catch_unwind(AssertUnwindSafe(|| {
            synth_one(&mut realm, id, &source, None)
        })) {
            Ok(pair) => pair,
            Err(_) => {
                realm = wind::realm::Realm::new_unshared().map_err(|e| format!("{e:?}"))?;
                (String::new(), Err("panic during synthesis".to_owned()))
            }
        };
        let line = format_synth_line(id, &js, res);
        writeln!(writer, "{line}").map_err(|e| format!("stdout write error: {e}"))?;
    }
    writer
        .flush()
        .map_err(|e| format!("stdout flush error: {e}"))
}

fn run_compile(args: &[String]) -> Result<(), String> {
    let mut input: Option<&str> = None;
    let mut out_js: Option<&str> = None;
    let mut out_wasm: Option<&str> = None;
    let mut out_report: Option<&str> = None;
    let mut ext_types_path: Option<&str> = None;
    let mut use_hints = true;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-js" => {
                out_js = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--out-wasm" => {
                out_wasm = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--out-report" => {
                out_report = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--external-types" => {
                ext_types_path = args.get(i + 1).map(String::as_str);
                i += 2;
            }
            "--no-hints" => {
                use_hints = false;
                i += 1;
            }
            other if input.is_none() => {
                input = Some(other);
                i += 1;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let input_path = input.ok_or("missing input TypeScript file")?;
    let ts_source =
        fs::read_to_string(input_path).map_err(|e| format!("failed to read {input_path}: {e}"))?;
    let ext_types = match ext_types_path {
        Some(path) => {
            let raw = fs::read_to_string(path)
                .map_err(|e| format!("failed to read external types {path}: {e}"))?;
            Some(ExternalTypes::from_json(&raw)?)
        }
        None => None,
    };
    let file_name = Path::new(input_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(input_path);
    let art = compile_ts_with_external(
        file_name,
        &ts_source,
        ext_types.as_ref(),
        AotConfig {
            use_hints,
            gale_bits: 15,
        },
    )?;
    if let Some(p) = out_js {
        fs::write(p, &art.js).map_err(|e| format!("failed to write {p}: {e}"))?;
    }
    if let Some(p) = out_wasm {
        fs::write(p, &art.wasm).map_err(|e| format!("failed to write {p}: {e}"))?;
    }
    if let Some(p) = out_report {
        fs::write(p, art.report.to_json()).map_err(|e| format!("failed to write {p}: {e}"))?;
    }
    println!(
        "{{\"abi\":{},\"wasm_bytes\":{},\"meta_bytes\":{},\"tier1_sites\":{},\"tier2_sites\":{},\"tier3_sites\":{},\"diagnostics\":{}}}",
        read_abi_version(&art.wasm).unwrap_or(0),
        art.wasm.len(),
        art.meta.len(),
        art.report.tier1_sites,
        art.report.tier2_sites,
        art.report.tier3_sites,
        art.report.diagnostics.len(),
    );
    Ok(())
}

fn emit_workloads_json(filter: Option<&str>) {
    let mut out = String::from("[");
    let mut first = true;
    for w in workloads::all() {
        if let Some(f) = filter
            && !w.name.contains(f)
        {
            continue;
        }
        let with_hints = compile_ts(
            w.name,
            w.ts,
            AotConfig {
                use_hints: true,
                gale_bits: 15,
            },
        )
        .unwrap_or_else(|e| panic!("{} (hints) failed: {e}", w.name));
        let profile_only = compile_ts(
            w.name,
            w.ts,
            AotConfig {
                use_hints: false,
                gale_bits: 15,
            },
        )
        .unwrap_or_else(|e| panic!("{} (profile-only) failed: {e}", w.name));
        let untyped_js = compile_ts(
            w.name,
            &with_hints.js,
            AotConfig {
                use_hints: false,
                gale_bits: 15,
            },
        )
        .unwrap_or_else(|e| panic!("{} (untyped-js) failed: {e}", w.name));

        if !first {
            out.push(',');
        }
        first = false;
        let abi = read_abi_version(&with_hints.wasm).unwrap_or(0);
        let _ = write!(
            out,
            "{{\"name\":\"{}\",\"category\":\"{}\",\"js\":\"{}\",\"profile\":\"{}\",\"hints\":\"{}\",\"untyped_profile\":\"{}\",\"report\":{},\"abi\":{},\"wasm_bytes_hints\":{},\"wasm_bytes_profile_only\":{},\"log_hints\":\"{}\"}}",
            json_escape(w.name),
            json_escape(w.category),
            json_escape(&with_hints.js),
            json_escape(&with_hints.profile_text),
            json_escape(&with_hints.hints_text),
            json_escape(&untyped_js.profile_text),
            with_hints.report.to_json(),
            abi,
            with_hints.wasm.len(),
            profile_only.wasm.len(),
            json_escape(&with_hints.log),
        );
    }
    out.push(']');
    println!("{out}");
}
