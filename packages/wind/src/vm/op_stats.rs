// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Diagnosis only: counts executed instructions and slow paths. Never merge this file.

use rustc_hash::FxHashMap;

use crate::compiler::bytecode::Opcode;
use crate::value::Value;

use super::Vm;

#[derive(Clone)]
pub struct OpStats {
    ops: [u64; 64],
    pairs: Vec<u64>,
    last: usize,
    slow: FxHashMap<(&'static str, u32), u64>,
}

impl Default for OpStats {
    fn default() -> Self {
        Self { ops: [0; 64], pairs: vec![0; 4096], last: 63, slow: FxHashMap::default() }
    }
}

impl OpStats {
    #[inline(always)]
    pub(crate) fn op(&mut self, op: Opcode) {
        let code = op as usize & 63;
        self.ops[code] += 1;
        self.pairs[self.last * 64 + code] += 1;
        self.last = code;
    }
    pub(crate) fn slow(&mut self, name: &'static str, detail: u32) {
        *self.slow.entry((name, detail)).or_insert(0) += 1;
    }
}

pub(crate) fn describe(vm: &Vm, value: Value) -> u32 {
    let Some(id) = value.as_object() else {
        return if value.is_i32() { 1000 } else if value.is_number() { 1001 } else if value.is_string() { 1002 } else { 1003 };
    };
    let header = vm.heap.header(id);
    let dict = u32::from(header.shape == crate::value::ShapeId::DICT);
    header.kind as u32 * 2 + dict
}

impl Vm {
    pub fn stats_report(&self) -> String {
        let total: u64 = self.stats.ops.iter().sum();
        let name = |code: usize| format!("{:?}", Opcode::from_u8(code as u8));
        let share = |count: u64| 100.0 * count as f64 / total.max(1) as f64;
        let mut out = format!("STATS total {total}\nOPS");
        let mut ops: Vec<usize> = (0..64).collect();
        ops.sort_by_key(|&code| core::cmp::Reverse(self.stats.ops[code]));
        for code in ops.into_iter().take(26) {
            out += &format!(" {}={:.1}", name(code), share(self.stats.ops[code]));
        }
        out += "\nPAIRS";
        let mut pairs: Vec<usize> = (0..4096).collect();
        pairs.sort_by_key(|&code| core::cmp::Reverse(self.stats.pairs[code]));
        for code in pairs.into_iter().take(16) {
            out += &format!(" {}>{}={:.1}", name(code / 64), name(code % 64), share(self.stats.pairs[code]));
        }
        out += "\nSLOW";
        let mut slow: Vec<_> = self.stats.slow.iter().collect();
        slow.sort_by_key(|&(_, count)| core::cmp::Reverse(*count));
        for (&(site, detail), &count) in slow.into_iter().take(60) {
            let text = if site.ends_with("name") {
                self.atoms.resolve(crate::atom::Atom(detail)).unwrap_or("?").to_owned()
            } else {
                detail.to_string()
            };
            out += &format!(" {site}:{text}={:.2}", share(count));
        }
        out
    }
}
