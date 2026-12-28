// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Diagnosis: why the interpreter still runs instructions in a visit with compiled code.
use super::*;

/// In `Rt::why_at`: a fallback after guard `n - FELL_BACK`, else a `Refused` plus one, else 0.
pub(super) const FELL_BACK: u32 = 16;

impl Vm {
    /// Counts one instruction for the reason that its frame is interpreted.
    #[inline(never)]
    pub(in crate::vm::gale) fn gale_count(&mut self, chunk: ChunkId, pc: u32) {
        let depth = self.frames.len();
        let r = rt();
        if r.why_at.len() <= depth {
            r.why_at.resize(depth + 1, 0);
        }
        let known = self.gale.chunk(chunk);
        if known < 2 {
            r.why_at[depth] = 0;
        } else if pc == 0 {
            let (m, s) = (&r.meta.fns[known as usize - 2], &r.fns[known as usize - 2]);
            let closure = self.frames.last().map_or(0, |f| f.closure().raw());
            let why = if m.entry == u32::MAX {
                Refused::NotBuilt
            } else if s.off {
                Refused::Off
            } else if m.single && unsafe { peek32(m.env + 4) } != closure {
                Refused::Closure
            } else if depth >= DEPTH_LIMIT {
                Refused::Deep
            } else {
                Refused::This
            };
            r.why_at[depth] = why as u32 + 1;
        }
        *r.work.entry((chunk.0.get(), r.why_at[depth])).or_default() += 1;
    }

    pub(super) fn gale_work(&self) -> String {
        let mut out = String::new();
        for (&(outer, guard), n) in &rt().blame {
            let (m, g) = (
                &rt().meta.fns[outer as usize],
                &rt().meta.guards[guard as usize],
            );
            let at = &rt().meta.fns[g.f as usize];
            let (from, to) = (at.start, at.end);
            out.push_str(&format!(
                "blame {n} [{}..{}] {} in {}[{from}..{to}]@{}\n",
                m.start, m.end, g.why, at.name, g.pc
            ));
        }
        for (&(chunk, why), n) in &rt().work {
            let id = ChunkId::new_checked(chunk);
            let place = id.and_then(|id| vm::place_of(self, id)).unwrap_or_default();
            let name = id
                .and_then(|id| self.chunks.get(id))
                .and_then(|c| self.atoms.resolve(c.name()))
                .unwrap_or("")
                .replace(char::is_whitespace, "_");
            let reason = match why {
                0 => "not compiled".to_owned(),
                n if n >= FELL_BACK => {
                    let g = &rt().meta.guards[(n - FELL_BACK) as usize];
                    format!("fell back: {}@{}", g.why, g.pc)
                }
                1 => "refused: NotBuilt".to_owned(),
                2 => "refused: Off".to_owned(),
                3 => "refused: Deep".to_owned(),
                4 => "refused: Closure".to_owned(),
                5 => "refused: This".to_owned(),
                _ => "refused: Arguments".to_owned(),
            };
            out.push_str(&format!(
                "work {n} {name}[{}..{}] {reason}\n",
                place.0, place.1
            ));
        }
        out
    }
}
