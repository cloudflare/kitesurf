// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A visit with compiled code records where it guessed wrong, for the next build. The interpreter
//! records while it finishes the first calls that fell back at a place, so that the record gets the
//! types and paths that were missing.
use super::*;
use crate::vm::gale::profile::{FnFeedback, R_FAILED, R_GENERAL, Site, learned};

/// Fallbacks of one guard that are recorded.
const LOOKS: u32 = 6;
/// Wrong guesses of one kind at a place before the record gives up on it.
const PATIENCE: u32 = 3;

/// Whether a record of types, maps, targets and paths can express what failed.
fn is_about_types(why: &str) -> bool {
    !(why.contains("needs the interpreter")
        || why.contains("not cacheable")
        || why.contains("intercepts")
        || why.contains("no plain prototype")
        || why.starts_with("-x leaves")
        || why.starts_with("unsigned result")
        || why.starts_with("remainder")
        || why.starts_with("not a plain")
        || why.starts_with("no such"))
}
/// No other code would help.
fn is_hopeless(why: &str) -> bool {
    matches!(
        why,
        "stack nearly full" | "path not seen" | "instruction left to the interpreter" | "throw"
    )
}

impl Vm {
    /// Whether the interpreter should record the rest of this call.
    pub(super) fn gale_curious(&self, guard: u32) -> bool {
        let r = rt();
        let look = r.failures.get(guard as usize).is_some_and(|&n| n <= LOOKS);
        let look = look && r.curious > 0 && !r.stress;
        r.curious -= u32::from(look);
        look
    }
    /// Records the instruction that a guess did not fit, before the engine does it.
    #[cold]
    pub(super) fn gale_look(&mut self) {
        let r = rt();
        let g = &r.meta.guards[std::mem::take(&mut r.look) as usize - 1];
        let Some(chunk) = ChunkId::new_checked(r.fns[g.f as usize].chunk) else {
            return;
        };
        if self.gale_ready(chunk, Late::Fallback).is_err() {
            return; // The engine is about to find that out too.
        }
        let word = self
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .and_then(|b| b.code.get(g.pc as usize).copied());
        if let (Some(word), Some(base)) = (word, self.frames.last().map(|f| f.reg_base())) {
            self.gale_record(chunk, g.pc, word, base as usize);
        }
    }
    /// Puts what only compiled code knows into the record.
    pub(in crate::vm::gale) fn gale_note_failures(&mut self) {
        let r = rt();
        for (at, (g, &n)) in r.meta.guards.iter().zip(&r.failures).enumerate() {
            let back = r.came_back.get(at) == Some(&true);
            if n == 0 || is_hopeless(&g.why) {
                continue;
            }
            let bits = if n < PATIENCE {
                0
            } else if back {
                R_FAILED
            } else if g.again || !is_about_types(&g.why) {
                R_FAILED | R_GENERAL
            } else {
                R_FAILED
            };
            if let Some(f) = self.gale_feedback(r.fns[g.f as usize].chunk)
                && let Some(site) = f.sites.get_mut(g.pc as usize)
            {
                site.r |= bits;
            }
        }
        for f in &r.fns {
            if f.refused[Refused::Closure as usize] > 0
                && let Some(f) = self.gale_feedback(f.chunk)
            {
                f.multi = true;
            }
        }
    }
    fn gale_feedback(&self, chunk: u32) -> Option<&'static mut FnFeedback> {
        let body = self
            .chunks
            .get(ChunkId::new_checked(chunk)?)?
            .as_resident()?;
        let all = &mut learned().fns;
        if all.len() <= chunk as usize {
            all.resize_with(chunk as usize + 64, || None);
        }
        let f = all[chunk as usize].get_or_insert_default();
        f.sites
            .resize_with(body.code.len().max(f.sites.len()), Site::default);
        Some(f)
    }
}

/// The engine does the next instruction, because a guess about it was wrong.
#[unsafe(no_mangle)]
pub extern "C" fn h_failed(guard: u32) {
    let r = rt();
    r.slow_ways += 1;
    r.next_random_failure();
    if let Some(n) = r.failures.get_mut(guard as usize) {
        *n += 1;
    }
    if r.came_back.is_empty() {
        r.came_back = vec![false; r.failures.len()];
    }
    if let Some(back) = r.came_back.get_mut(guard as usize) {
        *back = true;
    }
    if vm().gale_curious(guard) {
        r.look = guard + 1;
    }
}
/// Whether the current look at a fallback still has instructions to record.
pub(in crate::vm::gale) fn keeps_watching() -> bool {
    let r = rt();
    r.watching = r.watching.saturating_sub(1);
    r.watching > 0
}
