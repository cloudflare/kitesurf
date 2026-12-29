// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Steppable V8 PowerSort state machine driven in-loop from `finish_invoked`.
//! Produces the exact comparison sequence of `sort.rs` with hot merge states inline.

use alloc::vec::Vec;

use crate::value::Value;

use super::{
    K_MAX_BINARY_INSERTION_SORT_LENGTH, K_MIN_GALLOP_WINS, MAX_RUN_STACK, UNUSED_POWER_SLOT,
    node_power, reverse_range,
};

const MAX_RETAINED_TEMP: usize = 512;

/// Reusable scratch box held on `Vm` for in-loop comparator sorting.
/// `frame_depth == 0` marks an idle slot ready to reuse without allocation.
pub(crate) struct ActiveSort {
    pub(crate) machine: PowerSortMachine,
    pub(crate) frame_depth: usize,
    pub(crate) reg_base: usize,
    pub(crate) extra_params: u16,
}

impl ActiveSort {
    pub(crate) fn new() -> Self {
        Self {
            machine: PowerSortMachine::new(),
            frame_depth: 0,
            reg_base: 0,
            extra_params: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn is_active(&self) -> bool {
        self.frame_depth != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    MergeLowLoop,
    MergeHighLoop,
    BinaryInsert,
    CountRunInit,
    CountRunLoop,
    GallopInit,
    GallopSearch,
    GallopBinary,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BiAfter {
    SmallSortDone,
    RunExtended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GallopAfter {
    MergeAtSkipA,
    MergeAtTrimB,
    MergeLowWinsA,
    MergeLowWinsB,
    MergeHighWinsA,
    MergeHighWinsB,
}

struct GallopTarget {
    right: bool,
    in_temp: bool,
    key: Value,
    base: usize,
    len: usize,
    hint: usize,
    after: GallopAfter,
}

/// Coroutine-free PowerSort state producing the exact comparison sequence of `sort.rs`.
/// Hot merge and binary-insertion states stay inline; transitions live out of line.
pub(crate) struct PowerSortMachine {
    values: Vec<Value>,
    temp: Vec<Value>,
    bases: [usize; MAX_RUN_STACK],
    lengths: [usize; MAX_RUN_STACK],
    powers: [u32; MAX_RUN_STACK],
    size: usize,
    min_gallop: usize,
    total_len: usize,
    remaining: usize,
    mr_step: usize,
    mr_remainder: usize,
    mr_threshold: usize,
    mr_accum: usize,
    low: usize,
    min_run_length: usize,
    pending_power: u32,
    pending_run_len: usize,
    collapsing_final: bool,
    phase: Phase,
    bi_low: usize,
    bi_start: usize,
    bi_high: usize,
    bi_left: usize,
    bi_right: usize,
    bi_middle: usize,
    bi_pivot: Value,
    bi_after: BiAfter,
    cr_low_arg: usize,
    cr_high: usize,
    cr_index: usize,
    cr_run_len: usize,
    cr_prev: Value,
    cr_descending: bool,
    m_base_a: usize,
    m_len_a: usize,
    m_base_b: usize,
    m_len_b: usize,
    m_dest: isize,
    m_cursor_temp: isize,
    m_cursor_other: isize,
    m_wins_a: usize,
    m_wins_b: usize,
    m_first_gallop_iter: bool,
    g_right: bool,
    g_in_temp: bool,
    g_key: Value,
    g_base: usize,
    g_len: usize,
    g_hint: usize,
    g_last_ofs: isize,
    g_offset: isize,
    g_max_ofs: isize,
    g_up: bool,
    g_after: GallopAfter,
}

#[inline(always)]
fn write_pair(out: &mut [Value; 2], pair: Option<(Value, Value)>) -> bool {
    pair.is_some_and(|(left, right)| {
        *out = [left, right];
        true
    })
}

impl PowerSortMachine {
    pub(crate) fn new() -> Self {
        Self {
            values: Vec::new(),
            temp: Vec::new(),
            bases: [0; MAX_RUN_STACK],
            lengths: [0; MAX_RUN_STACK],
            powers: [UNUSED_POWER_SLOT; MAX_RUN_STACK],
            size: 0,
            min_gallop: K_MIN_GALLOP_WINS,
            total_len: 0,
            remaining: 0,
            mr_step: 0,
            mr_remainder: 0,
            mr_threshold: 0,
            mr_accum: 0,
            low: 0,
            min_run_length: 0,
            pending_power: 0,
            pending_run_len: 0,
            collapsing_final: false,
            phase: Phase::Done,
            bi_low: 0,
            bi_start: 0,
            bi_high: 0,
            bi_left: 0,
            bi_right: 0,
            bi_middle: 0,
            bi_pivot: Value::UNDEFINED,
            bi_after: BiAfter::SmallSortDone,
            cr_low_arg: 0,
            cr_high: 0,
            cr_index: 0,
            cr_run_len: 0,
            cr_prev: Value::UNDEFINED,
            cr_descending: false,
            m_base_a: 0,
            m_len_a: 0,
            m_base_b: 0,
            m_len_b: 0,
            m_dest: 0,
            m_cursor_temp: 0,
            m_cursor_other: 0,
            m_wins_a: 0,
            m_wins_b: 0,
            m_first_gallop_iter: false,
            g_right: false,
            g_in_temp: false,
            g_key: Value::UNDEFINED,
            g_base: 0,
            g_len: 0,
            g_hint: 0,
            g_last_ofs: 0,
            g_offset: 0,
            g_max_ofs: 0,
            g_up: false,
            g_after: GallopAfter::MergeAtSkipA,
        }
    }
    #[inline(always)]
    pub(crate) fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }
    pub(crate) fn take_values(&mut self) -> Vec<Value> {
        core::mem::take(&mut self.values)
    }
    pub(crate) fn release_buffers(&mut self) {
        self.values = Vec::new();
        self.phase = Phase::Done;
        if self.temp.capacity() > MAX_RETAINED_TEMP {
            self.temp = Vec::new();
        }
    }
    pub(crate) fn start(&mut self, values: Vec<Value>) -> Option<(Value, Value)> {
        let len = values.len();
        self.values = values;
        if len < 2 {
            self.phase = Phase::Done;
            return None;
        }
        if len < K_MAX_BINARY_INSERTION_SORT_LENGTH {
            return self.start_binary_insertion(0, 0, len, BiAfter::SmallSortDone);
        }
        let need_temp = len / 2;
        if self.temp.len() < need_temp {
            self.temp.resize(need_temp, Value::UNDEFINED);
        }
        let mut mr_step = len;
        let mut mr_mask = 0usize;
        while mr_step >= 64 {
            mr_step >>= 1;
            mr_mask = (mr_mask << 1) | 1;
        }
        self.total_len = len;
        self.remaining = len;
        self.mr_step = mr_step;
        self.mr_remainder = len & mr_mask;
        self.mr_threshold = mr_mask + 1;
        self.mr_accum = 0;
        self.low = 0;
        self.size = 0;
        self.min_gallop = K_MIN_GALLOP_WINS;
        self.collapsing_final = false;
        self.begin_next_run()
    }
    #[inline(always)]
    pub(crate) fn step_into(&mut self, less: bool, out: &mut [Value; 2]) -> bool {
        match self.phase {
            Phase::MergeLowLoop => self.step_merge_low_hot(less, out),
            Phase::MergeHighLoop => self.step_merge_high_hot(less, out),
            Phase::BinaryInsert => self.step_binary_insert_hot(less, out),
            _ => self.step_cold_into(less, out),
        }
    }
    #[inline(always)]
    fn step_merge_low_hot(&mut self, less: bool, out: &mut [Value; 2]) -> bool {
        let dest = self.m_dest as usize;
        let cursor_b = self.m_cursor_other as usize;
        let cursor_temp = self.m_cursor_temp as usize;
        let (values, temp) = (self.values.as_mut_slice(), self.temp.as_slice());
        if less {
            values[dest] = values[cursor_b];
            let next_b = cursor_b + 1;
            self.m_dest = (dest + 1) as isize;
            self.m_cursor_other = next_b as isize;
            self.m_wins_b += 1;
            self.m_len_b -= 1;
            self.m_wins_a = 0;
            if self.m_len_b != 0 && self.m_wins_b < self.min_gallop {
                *out = [values[next_b], temp[cursor_temp]];
                return true;
            }
            return self.merge_low_after_b(out);
        }
        values[dest] = temp[cursor_temp];
        let next_t = cursor_temp + 1;
        self.m_dest = (dest + 1) as isize;
        self.m_cursor_temp = next_t as isize;
        self.m_wins_a += 1;
        self.m_len_a -= 1;
        self.m_wins_b = 0;
        if self.m_len_a != 1 && self.m_wins_a < self.min_gallop {
            *out = [values[cursor_b], temp[next_t]];
            return true;
        }
        self.merge_low_after_a(out)
    }
    #[inline(always)]
    fn step_merge_high_hot(&mut self, less: bool, out: &mut [Value; 2]) -> bool {
        let dest = self.m_dest;
        let cursor_a = self.m_cursor_other;
        let cursor_temp = self.m_cursor_temp;
        let (values, temp) = (self.values.as_mut_slice(), self.temp.as_slice());
        if less {
            values[dest as usize] = values[cursor_a as usize];
            let next_a = cursor_a - 1;
            self.m_dest = dest - 1;
            self.m_cursor_other = next_a;
            self.m_wins_a += 1;
            self.m_len_a -= 1;
            self.m_wins_b = 0;
            if self.m_len_a != 0 && self.m_wins_a < self.min_gallop {
                *out = [temp[cursor_temp as usize], values[next_a as usize]];
                return true;
            }
            return self.merge_high_after_a(out);
        }
        values[dest as usize] = temp[cursor_temp as usize];
        let next_t = cursor_temp - 1;
        self.m_dest = dest - 1;
        self.m_cursor_temp = next_t;
        self.m_wins_b += 1;
        self.m_len_b -= 1;
        self.m_wins_a = 0;
        if self.m_len_b != 1 && self.m_wins_b < self.min_gallop {
            *out = [temp[next_t as usize], values[cursor_a as usize]];
            return true;
        }
        self.merge_high_after_b(out)
    }
    #[inline(always)]
    fn step_binary_insert_hot(&mut self, less: bool, out: &mut [Value; 2]) -> bool {
        if less {
            self.bi_right = self.bi_middle;
        } else {
            self.bi_left = self.bi_middle + 1;
        }
        if self.bi_left < self.bi_right {
            let mid = self.bi_left + ((self.bi_right - self.bi_left) >> 1);
            self.bi_middle = mid;
            *out = [self.bi_pivot, self.values[mid]];
            return true;
        }
        self.binary_insert_place(out)
    }
    #[inline(never)]
    fn step_cold_into(&mut self, less: bool, out: &mut [Value; 2]) -> bool {
        let next = match self.phase {
            Phase::CountRunInit => self.step_count_run_init(less),
            Phase::CountRunLoop => self.step_count_run_loop(less),
            Phase::GallopInit => self.step_gallop_init(less),
            Phase::GallopSearch => self.step_gallop_search(less),
            Phase::GallopBinary => self.step_gallop_binary(less),
            _ => None,
        };
        write_pair(out, next)
    }
    #[inline(never)]
    fn binary_insert_place(&mut self, out: &mut [Value; 2]) -> bool {
        let (left, start) = (self.bi_left, self.bi_start);
        if start > left {
            self.values.copy_within(left..start, left + 1);
        }
        self.values[left] = self.bi_pivot;
        self.bi_start = start + 1;
        if start + 1 < self.bi_high {
            return write_pair(out, self.begin_bi_element());
        }
        let next = match self.bi_after {
            BiAfter::SmallSortDone => {
                self.phase = Phase::Done;
                None
            }
            BiAfter::RunExtended => self.after_run_ready(self.pending_run_len),
        };
        write_pair(out, next)
    }
    fn start_binary_insertion(
        &mut self,
        low: usize,
        start_arg: usize,
        high: usize,
        after: BiAfter,
    ) -> Option<(Value, Value)> {
        let start = if low == start_arg {
            start_arg + 1
        } else {
            start_arg
        };
        if start >= high {
            return match after {
                BiAfter::SmallSortDone => {
                    self.phase = Phase::Done;
                    None
                }
                BiAfter::RunExtended => self.after_run_ready(self.pending_run_len),
            };
        }
        self.bi_low = low;
        self.bi_start = start;
        self.bi_high = high;
        self.bi_after = after;
        self.begin_bi_element()
    }
    fn begin_bi_element(&mut self) -> Option<(Value, Value)> {
        self.bi_pivot = self.values[self.bi_start];
        self.bi_left = self.bi_low;
        self.bi_right = self.bi_start;
        let mid = self.bi_left + ((self.bi_right - self.bi_left) >> 1);
        self.bi_middle = mid;
        self.phase = Phase::BinaryInsert;
        Some((self.bi_pivot, self.values[mid]))
    }
    fn push_run(&mut self, base: usize, length: usize) {
        let size = self.size;
        self.bases[size] = base;
        self.lengths[size] = length;
        self.size = size + 1;
    }
    fn begin_next_run(&mut self) -> Option<(Value, Value)> {
        while self.remaining != 0 {
            self.mr_accum += self.mr_remainder;
            let mut min_run_length = self.mr_step;
            if self.mr_accum >= self.mr_threshold {
                self.mr_accum -= self.mr_threshold;
                min_run_length += 1;
            }
            self.min_run_length = min_run_length;
            let low_arg = self.low;
            let high = low_arg + self.remaining;
            let low = low_arg + 1;
            if low == high {
                if let Some(pair) = self.finish_counted_run(1) {
                    return Some(pair);
                }
                continue;
            }
            self.cr_low_arg = low_arg;
            self.cr_high = high;
            self.cr_run_len = 2;
            self.cr_prev = self.values[low];
            self.phase = Phase::CountRunInit;
            return Some((self.cr_prev, self.values[low_arg]));
        }
        self.begin_final_merges()
    }
    fn step_count_run_init(&mut self, less: bool) -> Option<(Value, Value)> {
        self.cr_descending = less;
        self.cr_index = self.cr_low_arg + 2;
        if self.cr_index < self.cr_high {
            self.phase = Phase::CountRunLoop;
            return Some((self.values[self.cr_index], self.cr_prev));
        }
        if self.cr_descending {
            reverse_range(
                &mut self.values,
                self.cr_low_arg,
                self.cr_low_arg + self.cr_run_len,
            );
        }
        self.finish_counted_run(self.cr_run_len)
    }
    fn step_count_run_loop(&mut self, less: bool) -> Option<(Value, Value)> {
        let stop = if self.cr_descending { !less } else { less };
        if !stop {
            self.cr_prev = self.values[self.cr_index];
            self.cr_run_len += 1;
            self.cr_index += 1;
            if self.cr_index < self.cr_high {
                return Some((self.values[self.cr_index], self.cr_prev));
            }
        }
        if self.cr_descending {
            reverse_range(
                &mut self.values,
                self.cr_low_arg,
                self.cr_low_arg + self.cr_run_len,
            );
        }
        self.finish_counted_run(self.cr_run_len)
    }
    fn finish_counted_run(&mut self, current_run_length: usize) -> Option<(Value, Value)> {
        if current_run_length < self.min_run_length {
            let forced = self.min_run_length.min(self.remaining);
            self.pending_run_len = forced;
            if current_run_length < forced {
                return self.start_binary_insertion(
                    self.low,
                    self.low + current_run_length,
                    self.low + forced,
                    BiAfter::RunExtended,
                );
            }
            return self.after_run_ready(forced);
        }
        self.after_run_ready(current_run_length)
    }
    fn after_run_ready(&mut self, current_run_length: usize) -> Option<(Value, Value)> {
        if self.size == 0 {
            self.push_run(self.low, current_run_length);
            self.low += current_run_length;
            self.remaining -= current_run_length;
            return self.begin_next_run();
        }
        let prev_base = self.bases[self.size - 1];
        let prev_len = self.lengths[self.size - 1];
        self.pending_power = node_power(prev_base, prev_len, current_run_length, self.total_len);
        self.pending_run_len = current_run_length;
        self.continue_power_collapse()
    }
    fn continue_power_collapse(&mut self) -> Option<(Value, Value)> {
        while self.size > 1 && self.powers[self.size - 2] > self.pending_power {
            if let Some(pair) = self.start_merge_at(self.size - 2) {
                return Some(pair);
            }
        }
        let slot = self.size - 1;
        self.powers[slot] = self.pending_power;
        self.push_run(self.low, self.pending_run_len);
        self.low += self.pending_run_len;
        self.remaining -= self.pending_run_len;
        self.begin_next_run()
    }
    fn begin_final_merges(&mut self) -> Option<(Value, Value)> {
        self.collapsing_final = true;
        self.continue_final_merges()
    }
    fn continue_final_merges(&mut self) -> Option<(Value, Value)> {
        while self.size > 1 {
            let mut index = self.size - 2;
            if index > 0 && self.lengths[index - 1] < self.lengths[index + 1] {
                index -= 1;
            }
            if let Some(pair) = self.start_merge_at(index) {
                return Some(pair);
            }
        }
        self.phase = Phase::Done;
        None
    }
    fn after_merge_done(&mut self) -> Option<(Value, Value)> {
        if self.collapsing_final {
            self.continue_final_merges()
        } else {
            self.continue_power_collapse()
        }
    }
    fn start_merge_at(&mut self, index: usize) -> Option<(Value, Value)> {
        let stack_size = self.size;
        let base_a = self.bases[index];
        let length_a = self.lengths[index];
        let base_b = self.bases[index + 1];
        let length_b = self.lengths[index + 1];
        self.lengths[index] = length_a + length_b;
        if stack_size >= 3 && index == stack_size - 3 {
            self.bases[index + 1] = self.bases[index + 2];
            self.lengths[index + 1] = self.lengths[index + 2];
        }
        self.size = stack_size - 1;
        self.m_base_a = base_a;
        self.m_len_a = length_a;
        self.m_base_b = base_b;
        self.m_len_b = length_b;
        let key_right = self.values[base_b];
        self.start_gallop(GallopTarget {
            right: true,
            in_temp: false,
            key: key_right,
            base: base_a,
            len: length_a,
            hint: 0,
            after: GallopAfter::MergeAtSkipA,
        })
    }
    fn gallop_pair(&self, idx: usize) -> (Value, Value) {
        let elem = if self.g_in_temp {
            self.temp[idx]
        } else {
            self.values[idx]
        };
        if self.g_right {
            (self.g_key, elem)
        } else {
            (elem, self.g_key)
        }
    }
    fn start_gallop(&mut self, target: GallopTarget) -> Option<(Value, Value)> {
        self.g_right = target.right;
        self.g_in_temp = target.in_temp;
        self.g_key = target.key;
        self.g_base = target.base;
        self.g_len = target.len;
        self.g_hint = target.hint;
        self.g_last_ofs = 0;
        self.g_offset = 1;
        self.g_after = target.after;
        self.phase = Phase::GallopInit;
        Some(self.gallop_pair(target.base + target.hint))
    }
    fn step_gallop_init(&mut self, less: bool) -> Option<(Value, Value)> {
        self.g_up = less != self.g_right;
        self.g_max_ofs = if self.g_up {
            (self.g_len - self.g_hint) as isize
        } else {
            (self.g_hint + 1) as isize
        };
        if self.g_offset < self.g_max_ofs {
            self.phase = Phase::GallopSearch;
            let idx = self.gallop_search_index();
            return Some(self.gallop_pair(idx));
        }
        self.finish_gallop_search()
    }
    fn gallop_search_index(&self) -> usize {
        if self.g_up {
            self.g_base + self.g_hint + self.g_offset as usize
        } else {
            self.g_base + self.g_hint - self.g_offset as usize
        }
    }
    fn step_gallop_search(&mut self, less: bool) -> Option<(Value, Value)> {
        let init_less = self.g_up != self.g_right;
        if less == init_less {
            self.g_last_ofs = self.g_offset;
            self.g_offset = (self.g_offset << 1) + 1;
            if self.g_offset <= 0 {
                self.g_offset = self.g_max_ofs;
            }
            if self.g_offset < self.g_max_ofs {
                let idx = self.gallop_search_index();
                return Some(self.gallop_pair(idx));
            }
        }
        self.finish_gallop_search()
    }
    fn finish_gallop_search(&mut self) -> Option<(Value, Value)> {
        if self.g_offset > self.g_max_ofs {
            self.g_offset = self.g_max_ofs;
        }
        let hint = self.g_hint as isize;
        if self.g_up {
            self.g_last_ofs += hint;
            self.g_offset += hint;
        } else {
            let tmp = self.g_last_ofs;
            self.g_last_ofs = hint - self.g_offset;
            self.g_offset = hint - tmp;
        }
        self.g_last_ofs += 1;
        if self.g_last_ofs < self.g_offset {
            let middle = self.g_last_ofs + ((self.g_offset - self.g_last_ofs) >> 1);
            self.phase = Phase::GallopBinary;
            return Some(self.gallop_pair(self.g_base + middle as usize));
        }
        self.after_gallop(self.g_offset as usize)
    }
    fn step_gallop_binary(&mut self, less: bool) -> Option<(Value, Value)> {
        let middle = self.g_last_ofs + ((self.g_offset - self.g_last_ofs) >> 1);
        if less == self.g_right {
            self.g_offset = middle;
        } else {
            self.g_last_ofs = middle + 1;
        }
        if self.g_last_ofs < self.g_offset {
            let next_mid = self.g_last_ofs + ((self.g_offset - self.g_last_ofs) >> 1);
            return Some(self.gallop_pair(self.g_base + next_mid as usize));
        }
        self.after_gallop(self.g_offset as usize)
    }
    fn after_gallop(&mut self, offset: usize) -> Option<(Value, Value)> {
        match self.g_after {
            GallopAfter::MergeAtSkipA => self.after_merge_at_skip_a(offset),
            GallopAfter::MergeAtTrimB => self.after_merge_at_trim_b(offset),
            GallopAfter::MergeLowWinsA => self.after_merge_low_wins_a(offset),
            GallopAfter::MergeLowWinsB => self.after_merge_low_wins_b(offset),
            GallopAfter::MergeHighWinsA => self.after_merge_high_wins_a(offset),
            GallopAfter::MergeHighWinsB => self.after_merge_high_wins_b(offset),
        }
    }
    fn after_merge_at_skip_a(&mut self, skipped: usize) -> Option<(Value, Value)> {
        self.m_base_a += skipped;
        self.m_len_a -= skipped;
        if self.m_len_a == 0 {
            return self.after_merge_done();
        }
        let key_left = self.values[self.m_base_a + self.m_len_a - 1];
        self.start_gallop(GallopTarget {
            right: false,
            in_temp: false,
            key: key_left,
            base: self.m_base_b,
            len: self.m_len_b,
            hint: self.m_len_b - 1,
            after: GallopAfter::MergeAtTrimB,
        })
    }
    fn after_merge_at_trim_b(&mut self, new_len_b: usize) -> Option<(Value, Value)> {
        self.m_len_b = new_len_b;
        if new_len_b == 0 {
            return self.after_merge_done();
        }
        if self.m_len_a <= self.m_len_b {
            self.start_merge_low()
        } else {
            self.start_merge_high()
        }
    }
    fn start_merge_low(&mut self) -> Option<(Value, Value)> {
        let length_a = self.m_len_a;
        let length_b = self.m_len_b;
        let base_a = self.m_base_a;
        let base_b = self.m_base_b;
        self.temp[..length_a].copy_from_slice(&self.values[base_a..base_a + length_a]);
        self.values[base_a] = self.values[base_b];
        self.m_dest = (base_a + 1) as isize;
        self.m_cursor_temp = 0;
        self.m_cursor_other = (base_b + 1) as isize;
        self.m_len_b = length_b - 1;
        if self.m_len_b == 0 {
            return self.finish_merge_low_succeed();
        }
        if self.m_len_a == 1 {
            return self.finish_merge_low_copy_b();
        }
        self.m_wins_a = 0;
        self.m_wins_b = 0;
        self.phase = Phase::MergeLowLoop;
        Some((self.values[base_b + 1], self.temp[0]))
    }
    #[inline(never)]
    fn merge_low_after_b(&mut self, out: &mut [Value; 2]) -> bool {
        if self.m_len_b == 0 {
            return write_pair(out, self.finish_merge_low_succeed());
        }
        self.min_gallop += 1;
        self.m_first_gallop_iter = true;
        write_pair(out, self.enter_merge_low_gallop())
    }
    #[inline(never)]
    fn merge_low_after_a(&mut self, out: &mut [Value; 2]) -> bool {
        if self.m_len_a == 1 {
            return write_pair(out, self.finish_merge_low_copy_b());
        }
        self.min_gallop += 1;
        self.m_first_gallop_iter = true;
        write_pair(out, self.enter_merge_low_gallop())
    }
    fn enter_merge_low_gallop(&mut self) -> Option<(Value, Value)> {
        if self.m_wins_a >= K_MIN_GALLOP_WINS
            || self.m_wins_b >= K_MIN_GALLOP_WINS
            || self.m_first_gallop_iter
        {
            self.m_first_gallop_iter = false;
            self.min_gallop = self.min_gallop.saturating_sub(1).max(1);
            let key = self.values[self.m_cursor_other as usize];
            return self.start_gallop(GallopTarget {
                right: true,
                in_temp: true,
                key,
                base: self.m_cursor_temp as usize,
                len: self.m_len_a,
                hint: 0,
                after: GallopAfter::MergeLowWinsA,
            });
        }
        self.min_gallop += 1;
        self.m_wins_a = 0;
        self.m_wins_b = 0;
        self.phase = Phase::MergeLowLoop;
        Some((
            self.values[self.m_cursor_other as usize],
            self.temp[self.m_cursor_temp as usize],
        ))
    }
    fn after_merge_low_wins_a(&mut self, wins_a: usize) -> Option<(Value, Value)> {
        self.m_wins_a = wins_a;
        if wins_a > 0 {
            let dest = self.m_dest as usize;
            let ct = self.m_cursor_temp as usize;
            self.values[dest..dest + wins_a].copy_from_slice(&self.temp[ct..ct + wins_a]);
            self.m_dest = (dest + wins_a) as isize;
            self.m_cursor_temp = (ct + wins_a) as isize;
            self.m_len_a -= wins_a;
            if self.m_len_a == 1 {
                return self.finish_merge_low_copy_b();
            }
            if self.m_len_a == 0 {
                return self.finish_merge_low_succeed();
            }
        }
        let dest = self.m_dest as usize;
        let cb = self.m_cursor_other as usize;
        self.values[dest] = self.values[cb];
        self.m_dest = (dest + 1) as isize;
        self.m_cursor_other = (cb + 1) as isize;
        self.m_len_b -= 1;
        if self.m_len_b == 0 {
            return self.finish_merge_low_succeed();
        }
        let key = self.temp[self.m_cursor_temp as usize];
        self.start_gallop(GallopTarget {
            right: false,
            in_temp: false,
            key,
            base: self.m_cursor_other as usize,
            len: self.m_len_b,
            hint: 0,
            after: GallopAfter::MergeLowWinsB,
        })
    }
    fn after_merge_low_wins_b(&mut self, wins_b: usize) -> Option<(Value, Value)> {
        self.m_wins_b = wins_b;
        if wins_b > 0 {
            let dest = self.m_dest as usize;
            let cb = self.m_cursor_other as usize;
            self.values.copy_within(cb..cb + wins_b, dest);
            self.m_dest = (dest + wins_b) as isize;
            self.m_cursor_other = (cb + wins_b) as isize;
            self.m_len_b -= wins_b;
            if self.m_len_b == 0 {
                return self.finish_merge_low_succeed();
            }
        }
        let dest = self.m_dest as usize;
        let ct = self.m_cursor_temp as usize;
        self.values[dest] = self.temp[ct];
        self.m_dest = (dest + 1) as isize;
        self.m_cursor_temp = (ct + 1) as isize;
        self.m_len_a -= 1;
        if self.m_len_a == 1 {
            return self.finish_merge_low_copy_b();
        }
        self.enter_merge_low_gallop()
    }
    fn finish_merge_low_succeed(&mut self) -> Option<(Value, Value)> {
        if self.m_len_a > 0 {
            let dest = self.m_dest as usize;
            let ct = self.m_cursor_temp as usize;
            self.values[dest..dest + self.m_len_a]
                .copy_from_slice(&self.temp[ct..ct + self.m_len_a]);
        }
        self.after_merge_done()
    }
    fn finish_merge_low_copy_b(&mut self) -> Option<(Value, Value)> {
        let dest = self.m_dest as usize;
        let cb = self.m_cursor_other as usize;
        self.values.copy_within(cb..cb + self.m_len_b, dest);
        self.values[dest + self.m_len_b] = self.temp[self.m_cursor_temp as usize];
        self.after_merge_done()
    }
    fn start_merge_high(&mut self) -> Option<(Value, Value)> {
        let length_a = self.m_len_a;
        let length_b = self.m_len_b;
        let base_a = self.m_base_a;
        let base_b = self.m_base_b;
        self.temp[..length_b].copy_from_slice(&self.values[base_b..base_b + length_b]);
        let dest = (base_b + length_b - 1) as isize;
        let cursor_temp = (length_b - 1) as isize;
        let cursor_a = (base_a + length_a - 1) as isize;
        self.values[dest as usize] = self.values[cursor_a as usize];
        self.m_dest = dest - 1;
        self.m_cursor_temp = cursor_temp;
        self.m_cursor_other = cursor_a - 1;
        self.m_len_a = length_a - 1;
        if self.m_len_a == 0 {
            return self.finish_merge_high_succeed();
        }
        if self.m_len_b == 1 {
            return self.finish_merge_high_copy_a();
        }
        self.m_wins_a = 0;
        self.m_wins_b = 0;
        self.phase = Phase::MergeHighLoop;
        Some((
            self.temp[cursor_temp as usize],
            self.values[(cursor_a - 1) as usize],
        ))
    }
    #[inline(never)]
    fn merge_high_after_a(&mut self, out: &mut [Value; 2]) -> bool {
        if self.m_len_a == 0 {
            return write_pair(out, self.finish_merge_high_succeed());
        }
        self.min_gallop += 1;
        self.m_first_gallop_iter = true;
        write_pair(out, self.enter_merge_high_gallop())
    }
    #[inline(never)]
    fn merge_high_after_b(&mut self, out: &mut [Value; 2]) -> bool {
        if self.m_len_b == 1 {
            return write_pair(out, self.finish_merge_high_copy_a());
        }
        self.min_gallop += 1;
        self.m_first_gallop_iter = true;
        write_pair(out, self.enter_merge_high_gallop())
    }
    fn enter_merge_high_gallop(&mut self) -> Option<(Value, Value)> {
        if self.m_wins_a >= K_MIN_GALLOP_WINS
            || self.m_wins_b >= K_MIN_GALLOP_WINS
            || self.m_first_gallop_iter
        {
            self.m_first_gallop_iter = false;
            self.min_gallop = self.min_gallop.saturating_sub(1).max(1);
            let key = self.temp[self.m_cursor_temp as usize];
            return self.start_gallop(GallopTarget {
                right: true,
                in_temp: false,
                key,
                base: self.m_base_a,
                len: self.m_len_a,
                hint: self.m_len_a - 1,
                after: GallopAfter::MergeHighWinsA,
            });
        }
        self.min_gallop += 1;
        self.m_wins_a = 0;
        self.m_wins_b = 0;
        self.phase = Phase::MergeHighLoop;
        Some((
            self.temp[self.m_cursor_temp as usize],
            self.values[self.m_cursor_other as usize],
        ))
    }
    fn after_merge_high_wins_a(&mut self, positioned: usize) -> Option<(Value, Value)> {
        let wins_a = self.m_len_a - positioned;
        self.m_wins_a = wins_a;
        if wins_a > 0 {
            self.m_dest -= wins_a as isize;
            self.m_cursor_other -= wins_a as isize;
            let source = (self.m_cursor_other + 1) as usize;
            self.values
                .copy_within(source..source + wins_a, (self.m_dest + 1) as usize);
            self.m_len_a -= wins_a;
            if self.m_len_a == 0 {
                return self.finish_merge_high_succeed();
            }
        }
        self.values[self.m_dest as usize] = self.temp[self.m_cursor_temp as usize];
        self.m_dest -= 1;
        self.m_cursor_temp -= 1;
        self.m_len_b -= 1;
        if self.m_len_b == 1 {
            return self.finish_merge_high_copy_a();
        }
        let key = self.values[self.m_cursor_other as usize];
        self.start_gallop(GallopTarget {
            right: false,
            in_temp: true,
            key,
            base: 0,
            len: self.m_len_b,
            hint: self.m_len_b - 1,
            after: GallopAfter::MergeHighWinsB,
        })
    }
    fn after_merge_high_wins_b(&mut self, positioned: usize) -> Option<(Value, Value)> {
        let wins_b = self.m_len_b - positioned;
        self.m_wins_b = wins_b;
        if wins_b > 0 {
            self.m_dest -= wins_b as isize;
            self.m_cursor_temp -= wins_b as isize;
            let temp_start = (self.m_cursor_temp + 1) as usize;
            let dest_start = (self.m_dest + 1) as usize;
            self.values[dest_start..dest_start + wins_b]
                .copy_from_slice(&self.temp[temp_start..temp_start + wins_b]);
            self.m_len_b -= wins_b;
            if self.m_len_b == 1 {
                return self.finish_merge_high_copy_a();
            }
            if self.m_len_b == 0 {
                return self.finish_merge_high_succeed();
            }
        }
        self.values[self.m_dest as usize] = self.values[self.m_cursor_other as usize];
        self.m_dest -= 1;
        self.m_cursor_other -= 1;
        self.m_len_a -= 1;
        if self.m_len_a == 0 {
            return self.finish_merge_high_succeed();
        }
        self.enter_merge_high_gallop()
    }
    fn finish_merge_high_succeed(&mut self) -> Option<(Value, Value)> {
        if self.m_len_b > 0 {
            let start = (self.m_dest - (self.m_len_b as isize - 1)) as usize;
            self.values[start..start + self.m_len_b].copy_from_slice(&self.temp[..self.m_len_b]);
        }
        self.after_merge_done()
    }
    fn finish_merge_high_copy_a(&mut self) -> Option<(Value, Value)> {
        let dest = self.m_dest - self.m_len_a as isize;
        let cursor_a = self.m_cursor_other - self.m_len_a as isize;
        let source = (cursor_a + 1) as usize;
        self.values
            .copy_within(source..source + self.m_len_a, (dest + 1) as usize);
        self.values[dest as usize] = self.temp[self.m_cursor_temp as usize];
        self.after_merge_done()
    }
}
#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;
