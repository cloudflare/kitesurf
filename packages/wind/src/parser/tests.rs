// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parser, lexer, early-error and `importScripts` tests.

mod boa_cases;
mod cases;
mod classes_modules;
mod early_errors;
mod import_scripts;
mod lazy_metadata;
mod lexer_cases;
mod slice_boundaries;
mod using_decls;

use super::*;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;

pub(crate) fn parse_program(source: &str, strict: bool) -> Result<(Program, AtomTable), JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, strict)?;
    Ok((program, atoms))
}

pub(crate) fn parse_ok(source: &str) {
    if let Err(err) = parse_program(source, false) {
        panic!("expected parse success for {source:?}, got {err:?}");
    }
}

pub(crate) fn parse_err(source: &str) {
    if parse_program(source, false).is_ok() {
        panic!("expected SyntaxError for {source:?}");
    }
}

pub(crate) fn parse_ok_strict(source: &str) {
    if let Err(err) = parse_program(source, true) {
        panic!("expected strict parse success for {source:?}, got {err:?}");
    }
}

pub(crate) fn parse_module_ok(source: &str) {
    let mut atoms = AtomTable::new();
    if let Err(err) = parse_module(source, &mut atoms) {
        panic!("expected module parse success for {source:?}, got {err:?}");
    }
}

pub(crate) fn parse_module_err(source: &str) {
    let mut atoms = AtomTable::new();
    if parse_module(source, &mut atoms).is_ok() {
        panic!("expected module SyntaxError for {source:?}");
    }
}

pub(crate) fn urls(source: &str) -> Vec<String> {
    import_scripts_literals(source)
}
