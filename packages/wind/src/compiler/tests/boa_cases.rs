// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiles and verifies all 19 `scripts/hotpath/boa-cases.mjs` benchmark sources.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::eprintln;

use super::super::{compile_script, verify_chunk};
use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkArena;
use crate::heap::Heap;
use crate::parser::parse_script;

fn cases_path() -> String {
    format!(
        "{}/../../scripts/hotpath/boa-cases.mjs",
        env!("CARGO_MANIFEST_DIR")
    )
}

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

fn compile_source(text: &str) -> Option<String> {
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
    let footer_text = footer
        .replace("${makers.join(\", \")}", &makers)
        .replace("${helpers.join(\", \")}", &helpers);
    out.push_str(&footer_text);
    Some(out)
}

pub(crate) fn extracted_sources() -> Option<Vec<(&'static str, String)>> {
    let text = std::fs::read_to_string(cases_path()).ok()?;
    let names = [
        ("numeric", "const numericSource = `"),
        ("crypto", "const cryptoSource = `"),
        ("oop", "const oopSource = `"),
        ("splay", "const splaySource = `"),
        ("spa", "const spaSource = `"),
        ("aquarium", "const aquariumSource = `"),
        ("rxjs", "const rxjsSource = `"),
        ("deltablue", "const deltaBlueSource = `"),
        ("raytrace", "const raytraceSource = `"),
        ("earley", "const earleySource = `"),
        ("regexp", "const regexpSource = `"),
        ("mapset", "const mapsetSource = `"),
        ("proxy", "const proxySource = `"),
        ("dict", "const dictSource = `"),
        ("binary", "const binarySource = `"),
        ("sort", "const sortSource = `"),
        ("class_try", "const classTrySource = `"),
        ("aquarium_tdl", "const aquariumTdlSource = `"),
    ];
    let mut sources = Vec::new();
    for (name, marker) in names {
        sources.push((name, extract_template(&text, marker)?));
    }
    sources.push(("compile", compile_source(&text)?));
    Some(sources)
}

#[test]
fn compiles_and_verifies_all_boa_sources() {
    let Some(sources) = extracted_sources() else {
        return;
    };
    assert_eq!(sources.len(), 19);
    for (name, source) in &sources {
        eprintln!("compiling boa.{name}");
        let mut atoms = AtomTable::new();
        let program = parse_script(source, &mut atoms, false)
            .unwrap_or_else(|err| panic!("parse boa.{name} failed: {err:?}"));
        let mut heap = Heap::new();
        let mut chunks = ChunkArena::new();
        let root = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)
            .unwrap_or_else(|err| panic!("compile boa.{name} failed: {err:?}"));
        let root_body = chunks
            .get(root)
            .and_then(|chunk| chunk.as_resident())
            .unwrap_or_else(|| panic!("boa.{name} root missing"));
        verify_chunk(root_body).unwrap_or_else(|err| panic!("verify boa.{name} failed: {err:?}"));
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero chunk id");
            let id = crate::value::ChunkId::new(raw);
            let body = chunks
                .get(id)
                .and_then(|chunk| chunk.as_resident())
                .unwrap_or_else(|| panic!("boa.{name} chunk {index} missing"));
            verify_chunk(body)
                .unwrap_or_else(|err| panic!("verify boa.{name} chunk {index} failed: {err:?}"));
        }
    }
}

#[test]
fn reports_instruction_counts_for_boa_kernels() {
    let Some(sources) = extracted_sources() else {
        return;
    };
    for (name, source) in &sources {
        eprintln!("compiling boa.{name}");
        let mut atoms = AtomTable::new();
        let Ok(program) = parse_script(source, &mut atoms, false) else {
            continue;
        };
        let mut heap = Heap::new();
        let mut chunks = ChunkArena::new();
        let Ok(root) = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false) else {
            continue;
        };
        let mut words = 0usize;
        let mut movs = 0usize;
        let mut funcs = 0usize;
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero chunk id");
            let id = crate::value::ChunkId::new(raw);
            if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
                words += body.code.len();
                funcs += 1;
                movs += body
                    .code
                    .iter()
                    .filter(|&&word| {
                        crate::compiler::bytecode::decode_op(word)
                            == crate::compiler::bytecode::Opcode::Mov
                    })
                    .count();
            }
        }
        let root_words = chunks
            .get(root)
            .and_then(|chunk| chunk.as_resident())
            .map_or(0, |body| body.code.len());
        eprintln!(
            "boa.{name}: bytes={} chunks={} words={} root_words={} movs={}",
            source.len(),
            funcs,
            words,
            root_words,
            movs
        );
    }
}
