// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! V8 PowerSort and typed-array merge sort kernels over rooted JS values.

use core::cmp::Ordering;

use crate::error::{ErrorKind, JsError};
use crate::value::Value;

pub(crate) mod machine;

const K_MIN_GALLOP_WINS: usize = 7;
const K_MAX_BINARY_INSERTION_SORT_LENGTH: usize = 16;
const MAX_RUN_STACK: usize = 64;
const UNUSED_POWER_SLOT: u32 = u32::MAX;

/// Result of one sort comparison, returned in a machine register instead of a multi-word
/// `Result`. On `Error`, the caller inspects its out-of-band `Option<JsError>` slot.
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderStep {
    Less = -1,
    NotLess = 0,
    Error = 1,
}

#[inline(always)]
fn checked(order: OrderStep) -> Option<OrderStep> {
    (order != OrderStep::Error).then_some(order)
}

/// Stable sort matching V8's `array-sort.tq` PowerSort comparator order.
pub(crate) fn power_sort_values<F>(values: &mut [Value], mut compare: F) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    let mut error = None;
    let sorted = power_sort_steps(values, |left, right| match compare(left, right) {
        Ok(Ordering::Less) => OrderStep::Less,
        Ok(_) => OrderStep::NotLess,
        Err(err) => {
            error = Some(err);
            OrderStep::Error
        }
    });
    if sorted {
        return Ok(());
    }
    Err(error.unwrap_or_else(|| JsError::new(ErrorKind::InternalError, "sort comparator failed")))
}

pub(crate) fn power_sort_steps<F>(values: &mut [Value], mut compare: F) -> bool
where
    F: FnMut(Value, Value) -> OrderStep,
{
    let len = values.len();
    if len < K_MAX_BINARY_INSERTION_SORT_LENGTH {
        return binary_insertion_sort(values, 0, 0, len, &mut compare);
    }
    let mut state = PowerSort {
        values,
        temp: vec![Value::UNDEFINED; len / 2],
        compare,
        bases: [0; MAX_RUN_STACK],
        lengths: [0; MAX_RUN_STACK],
        powers: [UNUSED_POWER_SLOT; MAX_RUN_STACK],
        size: 0,
        min_gallop: K_MIN_GALLOP_WINS,
    };
    state.run(len)
}

/// Stable merge sort matching V8's `typed-array-sort.tq` comparator order.
pub(crate) fn merge_sort_values<F>(values: &mut [Value], mut compare: F) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    if values.len() < 2 {
        return Ok(());
    }
    let mut temp = vec![Value::UNDEFINED; values.len()];
    merge_sort_rec(values, &mut temp, &mut compare)
}

fn merge_sort_rec<F>(
    values: &mut [Value],
    temp: &mut [Value],
    compare: &mut F,
) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    let len = values.len();
    if len <= 1 {
        return Ok(());
    }
    let middle = len / 2;
    merge_sort_rec(&mut values[..middle], &mut temp[..middle], &mut *compare)?;
    merge_sort_rec(&mut values[middle..], &mut temp[middle..], &mut *compare)?;
    let mut left = 0;
    let mut right = middle;
    let mut out = 0;
    while left < middle && right < len {
        let left_value = values[left];
        let right_value = values[right];
        if compare(left_value, right_value)? != Ordering::Greater {
            temp[out] = left_value;
            left += 1;
        } else {
            temp[out] = right_value;
            right += 1;
        }
        out += 1;
    }
    while left < middle {
        temp[out] = values[left];
        left += 1;
        out += 1;
    }
    while right < len {
        temp[out] = values[right];
        right += 1;
        out += 1;
    }
    values.copy_from_slice(&temp[..len]);
    Ok(())
}

fn binary_insertion_sort<F>(
    values: &mut [Value],
    low: usize,
    start_arg: usize,
    high: usize,
    compare: &mut F,
) -> bool
where
    F: FnMut(Value, Value) -> OrderStep,
{
    let mut start = if low == start_arg {
        start_arg + 1
    } else {
        start_arg
    };
    while start < high {
        let pivot = values[start];
        let mut left = low;
        let mut right = start;
        while left < right {
            let middle = left + ((right - left) >> 1);
            let middle_value = values[middle];
            let order = compare(pivot, middle_value);
            if order == OrderStep::Error {
                return false;
            }
            if order == OrderStep::Less {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        let mut position = start;
        while position > left {
            values[position] = values[position - 1];
            position -= 1;
        }
        values[left] = pivot;
        start += 1;
    }
    true
}

fn reverse_range(values: &mut [Value], from: usize, to: usize) {
    if to <= from {
        return;
    }
    let mut low = from;
    let mut high = to - 1;
    while low < high {
        values.swap(low, high);
        low += 1;
        high -= 1;
    }
}

fn count_and_make_run<F>(
    values: &mut [Value],
    low_arg: usize,
    high: usize,
    compare: &mut F,
) -> Option<usize>
where
    F: FnMut(Value, Value) -> OrderStep,
{
    let low = low_arg + 1;
    if low == high {
        return Some(1);
    }
    let mut run_length = 2;
    let mut previous = values[low];
    let order = checked(compare(previous, values[low - 1]))?;
    let descending = order == OrderStep::Less;
    let mut index = low + 1;
    while index < high {
        let current = values[index];
        let order = checked(compare(current, previous))?;
        if descending {
            if order != OrderStep::Less {
                break;
            }
        } else if order == OrderStep::Less {
            break;
        }
        previous = current;
        run_length += 1;
        index += 1;
    }
    if descending {
        reverse_range(values, low_arg, low_arg + run_length);
    }
    Some(run_length)
}

fn node_power(s1: usize, n1: usize, n2: usize, n: usize) -> u32 {
    let a = (2 * s1 + n1) as u64;
    let b = a + n1 as u64 + n2 as u64;
    let scaled_a = ((a << 30) / n as u64) as u32;
    let scaled_b = ((b << 30) / n as u64) as u32;
    (scaled_a ^ scaled_b).leading_zeros()
}

fn gallop_left<F>(
    values: &[Value],
    key: Value,
    base: usize,
    length: usize,
    hint: usize,
    compare: &mut F,
) -> Option<usize>
where
    F: FnMut(Value, Value) -> OrderStep,
{
    let mut last_ofs: isize = 0;
    let mut offset: isize = 1;
    let mut order = checked(compare(values[base + hint], key))?;
    if order == OrderStep::Less {
        let max_ofs = (length - hint) as isize;
        while offset < max_ofs {
            let offset_value = values[base + hint + offset as usize];
            order = checked(compare(offset_value, key))?;
            if order != OrderStep::Less {
                break;
            }
            last_ofs = offset;
            offset = (offset << 1) + 1;
            if offset <= 0 {
                offset = max_ofs;
            }
        }
        if offset > max_ofs {
            offset = max_ofs;
        }
        last_ofs += hint as isize;
        offset += hint as isize;
    } else {
        let max_ofs = (hint + 1) as isize;
        while offset < max_ofs {
            let offset_value = values[base + hint - offset as usize];
            order = checked(compare(offset_value, key))?;
            if order == OrderStep::Less {
                break;
            }
            last_ofs = offset;
            offset = (offset << 1) + 1;
            if offset <= 0 {
                offset = max_ofs;
            }
        }
        if offset > max_ofs {
            offset = max_ofs;
        }
        let tmp = last_ofs;
        last_ofs = hint as isize - offset;
        offset = hint as isize - tmp;
    }
    last_ofs += 1;
    while last_ofs < offset {
        let middle = last_ofs + ((offset - last_ofs) >> 1);
        order = checked(compare(values[base + middle as usize], key))?;
        if order == OrderStep::Less {
            last_ofs = middle + 1;
        } else {
            offset = middle;
        }
    }
    Some(offset as usize)
}

fn gallop_right<F>(
    values: &[Value],
    key: Value,
    base: usize,
    length: usize,
    hint: usize,
    compare: &mut F,
) -> Option<usize>
where
    F: FnMut(Value, Value) -> OrderStep,
{
    let mut last_ofs: isize = 0;
    let mut offset: isize = 1;
    let mut order = checked(compare(key, values[base + hint]))?;
    if order == OrderStep::Less {
        let max_ofs = (hint + 1) as isize;
        while offset < max_ofs {
            let offset_value = values[base + hint - offset as usize];
            order = checked(compare(key, offset_value))?;
            if order != OrderStep::Less {
                break;
            }
            last_ofs = offset;
            offset = (offset << 1) + 1;
            if offset <= 0 {
                offset = max_ofs;
            }
        }
        if offset > max_ofs {
            offset = max_ofs;
        }
        let tmp = last_ofs;
        last_ofs = hint as isize - offset;
        offset = hint as isize - tmp;
    } else {
        let max_ofs = (length - hint) as isize;
        while offset < max_ofs {
            let offset_value = values[base + hint + offset as usize];
            order = checked(compare(key, offset_value))?;
            if order == OrderStep::Less {
                break;
            }
            last_ofs = offset;
            offset = (offset << 1) + 1;
            if offset <= 0 {
                offset = max_ofs;
            }
        }
        if offset > max_ofs {
            offset = max_ofs;
        }
        last_ofs += hint as isize;
        offset += hint as isize;
    }
    last_ofs += 1;
    while last_ofs < offset {
        let middle = last_ofs + ((offset - last_ofs) >> 1);
        order = checked(compare(key, values[base + middle as usize]))?;
        if order == OrderStep::Less {
            offset = middle;
        } else {
            last_ofs = middle + 1;
        }
    }
    Some(offset as usize)
}

struct PowerSort<'a, F> {
    values: &'a mut [Value],
    temp: Vec<Value>,
    compare: F,
    bases: [usize; MAX_RUN_STACK],
    lengths: [usize; MAX_RUN_STACK],
    powers: [u32; MAX_RUN_STACK],
    size: usize,
    min_gallop: usize,
}

impl<'a, F> PowerSort<'a, F>
where
    F: FnMut(Value, Value) -> OrderStep,
{
    fn push_run(&mut self, base: usize, length: usize) {
        let size = self.size;
        self.bases[size] = base;
        self.lengths[size] = length;
        self.size = size + 1;
    }

    fn run(&mut self, length: usize) -> bool {
        let mut remaining = length;
        let mut mr_step = length;
        let mut mr_mask = 0usize;
        while mr_step >= 64 {
            mr_step >>= 1;
            mr_mask = (mr_mask << 1) | 1;
        }
        let mr_remainder = length & mr_mask;
        let mr_threshold = mr_mask + 1;
        let mut mr_accum = 0usize;
        let mut low = 0usize;
        while remaining != 0 {
            mr_accum += mr_remainder;
            let mut min_run_length = mr_step;
            if mr_accum >= mr_threshold {
                mr_accum -= mr_threshold;
                min_run_length += 1;
            }
            let run = count_and_make_run(self.values, low, low + remaining, &mut self.compare);
            let Some(mut current_run_length) = run else {
                return false;
            };
            if current_run_length < min_run_length {
                let forced_run_length = min_run_length.min(remaining);
                if !binary_insertion_sort(
                    self.values,
                    low,
                    low + current_run_length,
                    low + forced_run_length,
                    &mut self.compare,
                ) {
                    return false;
                }
                current_run_length = forced_run_length;
            }
            if self.size == 0 {
                self.push_run(low, current_run_length);
            } else {
                let prev_base = self.bases[self.size - 1];
                let prev_len = self.lengths[self.size - 1];
                let power = node_power(prev_base, prev_len, current_run_length, length);
                while self.size > 1 && self.powers[self.size - 2] > power {
                    if !self.merge_at(self.size - 2) {
                        return false;
                    }
                }
                let slot = self.size - 1;
                self.powers[slot] = power;
                self.push_run(low, current_run_length);
            }
            low += current_run_length;
            remaining -= current_run_length;
        }
        while self.size > 1 {
            let mut index = self.size - 2;
            if index > 0 && self.lengths[index - 1] < self.lengths[index + 1] {
                index -= 1;
            }
            if !self.merge_at(index) {
                return false;
            }
        }
        true
    }

    fn merge_at(&mut self, index: usize) -> bool {
        let stack_size = self.size;
        let mut base_a = self.bases[index];
        let mut length_a = self.lengths[index];
        let base_b = self.bases[index + 1];
        let length_b = self.lengths[index + 1];
        self.lengths[index] = length_a + length_b;
        if stack_size >= 3 && index == stack_size - 3 {
            self.bases[index + 1] = self.bases[index + 2];
            self.lengths[index + 1] = self.lengths[index + 2];
        }
        self.size = stack_size - 1;

        let key_right = self.values[base_b];
        let Some(skipped) = gallop_right(
            self.values,
            key_right,
            base_a,
            length_a,
            0,
            &mut self.compare,
        ) else {
            return false;
        };
        base_a += skipped;
        length_a -= skipped;
        if length_a == 0 {
            return true;
        }
        let key_left = self.values[base_a + length_a - 1];
        let Some(length_b) = gallop_left(
            self.values,
            key_left,
            base_b,
            length_b,
            length_b - 1,
            &mut self.compare,
        ) else {
            return false;
        };
        if length_b == 0 {
            return true;
        }
        if length_a <= length_b {
            self.merge_low(base_a, length_a, base_b, length_b)
        } else {
            self.merge_high(base_a, length_a, base_b, length_b)
        }
    }

    fn merge_low(
        &mut self,
        base_a: usize,
        length_a_arg: usize,
        base_b: usize,
        length_b_arg: usize,
    ) -> bool {
        enum Finish {
            Loop,
            Succeed,
            CopyB,
        }
        let mut length_a = length_a_arg;
        let mut length_b = length_b_arg;
        let temp_len = length_a;
        self.temp[..temp_len].copy_from_slice(&self.values[base_a..base_a + length_a]);
        let mut dest = base_a;
        let mut cursor_temp = 0usize;
        let mut cursor_b = base_b;
        self.values[dest] = self.values[cursor_b];
        dest += 1;
        cursor_b += 1;
        length_b -= 1;
        let mut finish = if length_b == 0 {
            Finish::Succeed
        } else if length_a == 1 {
            Finish::CopyB
        } else {
            Finish::Loop
        };
        let mut min_gallop = self.min_gallop;
        let values = &mut *self.values;
        let temp = &self.temp[..temp_len];
        let compare = &mut self.compare;
        while let Finish::Loop = finish {
            let mut wins_a = 0usize;
            let mut wins_b = 0usize;
            loop {
                let order = compare(values[cursor_b], temp[cursor_temp]);
                if order == OrderStep::Error {
                    return false;
                }
                if order == OrderStep::Less {
                    values[dest] = values[cursor_b];
                    dest += 1;
                    cursor_b += 1;
                    wins_b += 1;
                    length_b -= 1;
                    wins_a = 0;
                    if length_b == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                    if wins_b >= min_gallop {
                        break;
                    }
                } else {
                    values[dest] = temp[cursor_temp];
                    dest += 1;
                    cursor_temp += 1;
                    wins_a += 1;
                    length_a -= 1;
                    wins_b = 0;
                    if length_a == 1 {
                        finish = Finish::CopyB;
                        break;
                    }
                    if wins_a >= min_gallop {
                        break;
                    }
                }
            }
            if !matches!(finish, Finish::Loop) {
                break;
            }
            min_gallop += 1;
            let mut first_iteration = true;
            while wins_a >= K_MIN_GALLOP_WINS || wins_b >= K_MIN_GALLOP_WINS || first_iteration {
                first_iteration = false;
                min_gallop = min_gallop.saturating_sub(1).max(1);
                self.min_gallop = min_gallop;
                let key = values[cursor_b];
                let Some(new_wins_a) = gallop_right(temp, key, cursor_temp, length_a, 0, compare)
                else {
                    return false;
                };
                wins_a = new_wins_a;
                if wins_a > 0 {
                    values[dest..dest + wins_a]
                        .copy_from_slice(&temp[cursor_temp..cursor_temp + wins_a]);
                    dest += wins_a;
                    cursor_temp += wins_a;
                    length_a -= wins_a;
                    if length_a == 1 {
                        finish = Finish::CopyB;
                        break;
                    }
                    if length_a == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                }
                values[dest] = values[cursor_b];
                dest += 1;
                cursor_b += 1;
                length_b -= 1;
                if length_b == 0 {
                    finish = Finish::Succeed;
                    break;
                }
                let key = temp[cursor_temp];
                let Some(new_wins_b) = gallop_left(values, key, cursor_b, length_b, 0, compare)
                else {
                    return false;
                };
                wins_b = new_wins_b;
                if wins_b > 0 {
                    values.copy_within(cursor_b..cursor_b + wins_b, dest);
                    dest += wins_b;
                    cursor_b += wins_b;
                    length_b -= wins_b;
                    if length_b == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                }
                values[dest] = temp[cursor_temp];
                dest += 1;
                cursor_temp += 1;
                length_a -= 1;
                if length_a == 1 {
                    finish = Finish::CopyB;
                    break;
                }
            }
            if !matches!(finish, Finish::Loop) {
                break;
            }
            min_gallop += 1;
            self.min_gallop = min_gallop;
        }
        match finish {
            Finish::Succeed => {
                if length_a > 0 {
                    values[dest..dest + length_a]
                        .copy_from_slice(&temp[cursor_temp..cursor_temp + length_a]);
                }
            }
            Finish::CopyB => {
                values.copy_within(cursor_b..cursor_b + length_b, dest);
                values[dest + length_b] = temp[cursor_temp];
            }
            Finish::Loop => {}
        }
        true
    }

    fn merge_high(
        &mut self,
        base_a: usize,
        length_a_arg: usize,
        base_b: usize,
        length_b_arg: usize,
    ) -> bool {
        enum Finish {
            Loop,
            Succeed,
            CopyA,
        }
        let mut length_a = length_a_arg;
        let mut length_b = length_b_arg;
        let temp_len = length_b;
        self.temp[..temp_len].copy_from_slice(&self.values[base_b..base_b + length_b]);
        let mut dest = (base_b + length_b - 1) as isize;
        let mut cursor_temp = (length_b - 1) as isize;
        let mut cursor_a = (base_a + length_a - 1) as isize;
        self.values[dest as usize] = self.values[cursor_a as usize];
        dest -= 1;
        cursor_a -= 1;
        length_a -= 1;
        let mut finish = if length_a == 0 {
            Finish::Succeed
        } else if length_b == 1 {
            Finish::CopyA
        } else {
            Finish::Loop
        };
        let mut min_gallop = self.min_gallop;
        let values = &mut *self.values;
        let temp = &self.temp[..temp_len];
        let compare = &mut self.compare;
        while let Finish::Loop = finish {
            let mut wins_a = 0usize;
            let mut wins_b = 0usize;
            loop {
                let order = compare(temp[cursor_temp as usize], values[cursor_a as usize]);
                if order == OrderStep::Error {
                    return false;
                }
                if order == OrderStep::Less {
                    values[dest as usize] = values[cursor_a as usize];
                    dest -= 1;
                    cursor_a -= 1;
                    wins_a += 1;
                    length_a -= 1;
                    wins_b = 0;
                    if length_a == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                    if wins_a >= min_gallop {
                        break;
                    }
                } else {
                    values[dest as usize] = temp[cursor_temp as usize];
                    dest -= 1;
                    cursor_temp -= 1;
                    wins_b += 1;
                    length_b -= 1;
                    wins_a = 0;
                    if length_b == 1 {
                        finish = Finish::CopyA;
                        break;
                    }
                    if wins_b >= min_gallop {
                        break;
                    }
                }
            }
            if !matches!(finish, Finish::Loop) {
                break;
            }
            min_gallop += 1;
            let mut first_iteration = true;
            while wins_a >= K_MIN_GALLOP_WINS || wins_b >= K_MIN_GALLOP_WINS || first_iteration {
                first_iteration = false;
                min_gallop = min_gallop.saturating_sub(1).max(1);
                self.min_gallop = min_gallop;
                let key = temp[cursor_temp as usize];
                let Some(positioned) =
                    gallop_right(values, key, base_a, length_a, length_a - 1, compare)
                else {
                    return false;
                };
                wins_a = length_a - positioned;
                if wins_a > 0 {
                    dest -= wins_a as isize;
                    cursor_a -= wins_a as isize;
                    let source = (cursor_a + 1) as usize;
                    values.copy_within(source..source + wins_a, (dest + 1) as usize);
                    length_a -= wins_a;
                    if length_a == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                }
                values[dest as usize] = temp[cursor_temp as usize];
                dest -= 1;
                cursor_temp -= 1;
                length_b -= 1;
                if length_b == 1 {
                    finish = Finish::CopyA;
                    break;
                }
                let key = values[cursor_a as usize];
                let Some(positioned) = gallop_left(temp, key, 0, length_b, length_b - 1, compare)
                else {
                    return false;
                };
                wins_b = length_b - positioned;
                if wins_b > 0 {
                    dest -= wins_b as isize;
                    cursor_temp -= wins_b as isize;
                    let temp_start = (cursor_temp + 1) as usize;
                    let dest_start = (dest + 1) as usize;
                    values[dest_start..dest_start + wins_b]
                        .copy_from_slice(&temp[temp_start..temp_start + wins_b]);
                    length_b -= wins_b;
                    if length_b == 1 {
                        finish = Finish::CopyA;
                        break;
                    }
                    if length_b == 0 {
                        finish = Finish::Succeed;
                        break;
                    }
                }
                values[dest as usize] = values[cursor_a as usize];
                dest -= 1;
                cursor_a -= 1;
                length_a -= 1;
                if length_a == 0 {
                    finish = Finish::Succeed;
                    break;
                }
            }
            if !matches!(finish, Finish::Loop) {
                break;
            }
            min_gallop += 1;
            self.min_gallop = min_gallop;
        }
        match finish {
            Finish::Succeed => {
                if length_b > 0 {
                    let start = (dest - (length_b as isize - 1)) as usize;
                    values[start..start + length_b].copy_from_slice(&temp[..length_b]);
                }
            }
            Finish::CopyA => {
                let dest = dest - length_a as isize;
                let cursor_a = cursor_a - length_a as isize;
                let source = (cursor_a + 1) as usize;
                values.copy_within(source..source + length_a, (dest + 1) as usize);
                values[dest as usize] = temp[cursor_temp as usize];
            }
            Finish::Loop => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    fn numbers(values: &[i32]) -> Vec<Value> {
        values.iter().map(|&value| Value::from_i32(value)).collect()
    }

    fn ints(values: &[Value]) -> Vec<i32> {
        values.iter().map(|value| value.as_i32().unwrap()).collect()
    }

    fn log_sort(values: &[i32]) -> (Vec<i32>, Vec<(i32, i32)>) {
        let mut items = numbers(values);
        let mut calls = Vec::new();
        power_sort_values(&mut items, |left, right| {
            let l = left.as_i32().unwrap();
            let r = right.as_i32().unwrap();
            calls.push((l, r));
            Ok(if l < r {
                Ordering::Less
            } else if l > r {
                Ordering::Greater
            } else {
                Ordering::Equal
            })
        })
        .unwrap();
        (ints(&items), calls)
    }

    #[test]
    fn array_sort_and_to_sorted_match_v8_behavior() {
        let cases = [
            (
                r#"(function(){var t;try{[Symbol(),1].sort()}catch(e){t=e.name}return [[Symbol()].sort().length,[undefined,Symbol()].sort().length,t].join()})()"#,
                "1,2,TypeError",
            ),
            (
                r#"(function(){var o=[];var L=[5,3,9,1,1,8,2,7];o.push([3,1,2].sort((a,b)=>a>b).join(""),L.slice().sort((a,b)=>a>b).join(""),L.slice().sort(()=>1).join(""),L.slice().sort(()=>-1).join(""),L.slice().sort((a,b)=>a<b?-1:1).join(""),L.slice().sort((a,b)=>a<b?1:0).join(""));var c=[];[4,2,3,1,5].sort((a,b)=>{c.push(a+""+b);return a-b});o.push(c.join());return o.join("|");})()"#,
                "312|53911827|53911827|72811935|11235789|53911827|24,34,32,13,12,53,54",
            ),
            (
                r#"(function(){var log=[];var a=[5,1,4,2,3].map(function(v){return {toString:function(){log.push(String(v));return String(v)}}});a.sort();return log.join(",");})()"#,
                "1,5,4,5,4,1,2,4,2,1,3,4,3,2",
            ),
            (
                r#"(function(){var a=[3,,undefined,1,,2];a.sort((x,y)=>x-y);return [Object.keys(a).join(","),a.length,String(a[3]),4 in a,5 in a].join("|");})()"#,
                "0,1,2,3|6|undefined|false|false",
            ),
            (
                r#"(function(){var b=[3,,undefined,1,,2];var r=b.toSorted((x,y)=>x-y);return [r.length,0 in r,4 in r,String(r[3]),String(r[4]),String(r[5])].join("|");})()"#,
                "6|true|true|undefined|undefined|undefined",
            ),
            (
                r#"(function(){var d=[5,3,1,4,2];var lg=[];try{d.sort((x,y)=>{lg.push(x+","+y);if(lg.length===3)throw new Error("boom");return x-y;});}catch(e){}return lg.join(" ")+"|"+d.join(",");})()"#,
                "3,5 1,5 1,3|5,3,1,4,2",
            ),
            (
                r#"(function(){var e=[5,3,1,4,2];var lg=[];e.sort((x,y)=>{lg.push(x+","+y);if(lg.length===1){e.push(99);e[3]=100;}return x-y;});return e.join(",")+"|"+lg.join(" ");})()"#,
                "1,2,3,4,5,99|3,5 1,5 1,3 4,3 4,5 2,4 2,3 2,1",
            ),
            (
                r#"(function(){var a=new Int32Array([5,3,1,4,2]);var lg=[];a.sort(function(x,y){lg.push(x+","+y);if(lg.length===1)a[3]=100;return x-y;});return Array.from(a).join(",")+"|"+lg.join(" ");})()"#,
                "1,2,3,4,5|5,3 4,2 1,2 3,1 3,2 3,4 5,4",
            ),
            (
                r#"(function(){var b=new Int32Array([5,3,1,4,2]);var lg=[];try{b.sort(function(x,y){lg.push(x+","+y);if(lg.length===2)throw new Error("x");return x-y;});}catch(e){}return Array.from(b).join(",")+"|"+lg.join(" ");})()"#,
                "5,3,1,4,2|5,3 4,2",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(
                crate::eval_fresh(source).expect(source),
                expected,
                "{source}"
            );
        }
    }

    #[test]
    fn small_arrays_use_binary_insertion_sort_order() {
        let (sorted, calls) = log_sort(&[3, 1, 2]);
        assert_eq!(sorted, vec![1, 2, 3]);
        assert_eq!(calls, vec![(1, 3), (2, 3), (2, 1)]);
    }

    #[test]
    fn power_sort_matches_v8_comparator_order_on_checked_case() {
        let input = [10, 3, 7, 1, 9, 2, 8, 4, 6, 5, 11, 20, 19, 18, 17, 16];
        let (sorted, calls) = log_sort(&input);
        assert_eq!(
            sorted,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 16, 17, 18, 19, 20]
        );
        let expected = vec![
            (3, 10),
            (7, 3),
            (7, 10),
            (7, 3),
            (1, 7),
            (1, 3),
            (9, 7),
            (9, 10),
            (2, 7),
            (2, 3),
            (2, 1),
            (8, 7),
            (8, 10),
            (8, 9),
            (4, 7),
            (4, 2),
            (4, 3),
            (6, 7),
            (6, 3),
            (6, 4),
            (5, 6),
            (5, 3),
            (5, 4),
            (11, 6),
            (11, 9),
            (11, 10),
            (20, 6),
            (20, 9),
            (20, 11),
            (19, 7),
            (19, 10),
            (19, 20),
            (19, 11),
            (18, 7),
            (18, 11),
            (18, 20),
            (18, 19),
            (17, 8),
            (17, 18),
            (17, 10),
            (17, 11),
            (16, 8),
            (16, 17),
            (16, 10),
            (16, 11),
        ];
        assert_eq!(calls, expected);
    }

    #[test]
    fn throw_propagates_and_typed_sort_is_stable_in_comparator_order() {
        let mut values = numbers(&[5, 3, 1, 4, 2]);
        let error = power_sort_values(&mut values, |_, _| {
            Err(JsError::new(ErrorKind::TypeError, "boom"))
        })
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::TypeError);

        let mut typed = numbers(&[5, 3, 1, 4, 2]);
        let mut calls = Vec::new();
        merge_sort_values(&mut typed, |left, right| {
            let l = left.as_i32().unwrap();
            let r = right.as_i32().unwrap();
            calls.push((l, r));
            Ok(l.cmp(&r))
        })
        .unwrap();
        assert_eq!(ints(&typed), vec![1, 2, 3, 4, 5]);
        assert_eq!(
            calls,
            vec![(5, 3), (4, 2), (1, 2), (3, 1), (3, 2), (3, 4), (5, 4)]
        );
    }
}
