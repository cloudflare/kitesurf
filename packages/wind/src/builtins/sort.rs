// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! V8 PowerSort and typed-array merge sort kernels over rooted JS values.

use core::cmp::Ordering;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::JsError;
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

/// Stable sort matching V8's `array-sort.tq` PowerSort comparator order.
pub(crate) fn power_sort_values<F>(values: &mut Vec<Value>, mut compare: F) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    let mut machine = machine::PowerSortMachine::new();
    let result = match machine.start(core::mem::take(values)) {
        None => Ok(()),
        Some((left, right)) => {
            let mut pair = [left, right];
            drive_power_sort(&mut machine, &mut compare, &mut pair)
        }
    };
    *values = machine.take_values();
    result
}

fn drive_power_sort<F>(
    machine: &mut machine::PowerSortMachine,
    compare: &mut F,
    pair: &mut [Value; 2],
) -> Result<(), JsError>
where
    F: FnMut(Value, Value) -> Result<Ordering, JsError>,
{
    loop {
        let less = compare(pair[0], pair[1])? == Ordering::Less;
        if !machine.step_into(less, pair) {
            return Ok(());
        }
    }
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

#[allow(dead_code)]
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

fn node_power(s1: usize, n1: usize, n2: usize, n: usize) -> u32 {
    let a = (2 * s1 + n1) as u64;
    let b = a + n1 as u64 + n2 as u64;
    let scaled_a = ((a << 30) / n as u64) as u32;
    let scaled_b = ((b << 30) / n as u64) as u32;
    (scaled_a ^ scaled_b).leading_zeros()
}

/// Sorts unboxed `i32` elements for `(a, b) => a - b` or `b - a` without JS frame overhead.
/// Uses `i32` order (matching exact `f64` difference) so `i32::MIN - i32::MAX` never overflows.
#[inline(never)]
pub(crate) fn sort_i32_numeric(data: &mut [i32], descending: bool) {
    data.sort_unstable();
    if descending {
        data.reverse();
    }
}

/// Stably sorts finite `f64` elements for `(a, b) => a - b` or `b - a`, preserving `-0`/`+0`.
/// Caller guarantees all values are finite so `NaN` and infinity stay on PowerSort like V8.
#[inline(never)]
pub(crate) fn sort_f64_numeric(data: &mut [f64], descending: bool) {
    debug_assert!(data.iter().all(|value| value.is_finite()));
    data.sort_by(|&left, &right| {
        let (a, b) = if descending {
            (right, left)
        } else {
            (left, right)
        };
        if a < b {
            Ordering::Less
        } else if a > b {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
}

/// Sorts boxed `i32` values in place without allocating scratch storage for `PackedValues`.
/// Every `is_i32` slot with the same value shares identical bits, so unstable sort is exact.
#[inline(never)]
pub(crate) fn sort_values_i32_numeric(data: &mut [Value], descending: bool) {
    debug_assert!(data.iter().all(|value| value.is_i32()));
    data.sort_unstable_by_key(|left| left.as_i32_unchecked());
    if descending {
        data.reverse();
    }
}

/// Stably sorts boxed finite numbers in place so `-0`/`+0` order and exact tags stay intact.
/// Caller rejects holes, non-numbers, `NaN`, and infinities so they keep V8 PowerSort order.
#[inline(never)]
pub(crate) fn sort_values_f64_numeric(data: &mut [Value], descending: bool) {
    debug_assert!(data.iter().all(|value| {
        value.is_i32() || (value.is_f64() && value.as_f64_unchecked().is_finite())
    }));
    data.sort_by(|&left, &right| {
        let (a, b) = if descending {
            (right.as_number_unchecked(), left.as_number_unchecked())
        } else {
            (left.as_number_unchecked(), right.as_number_unchecked())
        };
        if a < b {
            Ordering::Less
        } else if a > b {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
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
