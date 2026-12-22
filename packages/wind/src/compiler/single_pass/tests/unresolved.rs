// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::fmt::Write as _;

use crate::atom::AtomTable;
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::scope::small_collections::{reset_unresolved_name_probes, unresolved_name_probes};
use crate::compiler::single_pass::try_compile_script_single_pass;
use crate::heap::Heap;

#[test]
fn unresolved_names_grow_linearly() {
    const NAMES: usize = 20_000;
    let mut source = String::new();
    for index in 0..NAMES {
        write!(&mut source, "u{index};").expect("format source");
    }
    let mut atoms = AtomTable::new();
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    reset_unresolved_name_probes();
    let result = try_compile_script_single_pass(&source, &mut heap, &mut atoms, &mut chunks);
    assert!(matches!(result, Some(Ok(_))), "single-pass must compile");
    let probes = unresolved_name_probes();
    let bound = 4 * NAMES as u64;
    assert!(
        probes <= bound,
        "unresolved name probes {probes} for {NAMES} names"
    );
}
