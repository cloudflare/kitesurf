// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CLI entrypoint for Backend B (`ts-aot-wasmgc`): compiles a TypeScript file into a
//! browser-universal `.gc.wasm` module using WasmGC + JS String Builtins.

use std::fs;
use std::path::Path;

use ts_aot_wasmgc::compile_ts_wasmgc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: ts_aot_wasmgc_cli <input.ts> <output.gc.wasm>");
        std::process::exit(1);
    }
    let in_path = &args[0];
    let out_path = &args[1];
    let ts_source = fs::read_to_string(in_path).unwrap_or_else(|e| {
        eprintln!("failed to read {in_path}: {e}");
        std::process::exit(1);
    });
    let file_name = Path::new(in_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(in_path);
    let art = compile_ts_wasmgc(file_name, &ts_source).unwrap_or_else(|e| {
        eprintln!("wasmgc compile failed: {e}");
        std::process::exit(1);
    });
    fs::write(out_path, &art.wasm).unwrap_or_else(|e| {
        eprintln!("failed to write {out_path}: {e}");
        std::process::exit(1);
    });
    println!(
        "{{\"wasm_bytes\":{},\"uses_js_strings\":{},\"structs\":{},\"exports\":{:?}}}",
        art.wasm.len(),
        art.uses_js_strings,
        art.struct_count,
        art.exported_fns
    );
}
