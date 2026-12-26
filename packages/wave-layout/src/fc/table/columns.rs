// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the cells and the `<col>` elements ask of the columns of a table with automatic layout,
//! and how its width is shared out among them.

/// A preferred width no table reaches, for one whose percentages leave its other columns no room.
const UNBOUNDED: f32 = 1_000_000.0;

#[derive(Clone, Default)]
pub(crate) struct Columns {
    pub min: Vec<f32>,
    pub max: Vec<f32>,
    /// Columns with a set length.
    pub fixed: Vec<bool>,
    /// The part of the table that a column asks for.
    pub percent: Vec<Option<f32>>,
}

impl Columns {
    pub fn new(count: usize) -> Self {
        Self {
            min: vec![0.0; count],
            max: vec![0.0; count],
            fixed: vec![false; count],
            percent: vec![None; count],
        }
    }

    pub fn ask_percent(&mut self, column: usize, percent: f32) {
        let own = self.percent[column].get_or_insert(0.0);
        *own = own.max(percent.max(0.0));
    }

    /// Spread the percentage of a cell over the columns it spans that have none of their own.
    pub fn ask_percent_across(&mut self, span: std::ops::Range<usize>, percent: f32) {
        let own: f32 = self.percent[span.clone()].iter().flatten().sum();
        let free: Vec<usize> = span.filter(|&i| self.percent[i].is_none()).collect();
        let sum: f32 = free.iter().map(|&i| self.max[i]).sum();
        let rest = percent - own;
        if rest <= 0.0 {
            return;
        }
        for &i in &free {
            let part = if sum > 0.0 {
                self.max[i] / sum
            } else {
                1.0 / free.len() as f32
            };
            self.percent[i] = Some(rest * part);
        }
    }

    /// Widen the columns under a cell that spans them. They share its width like those of a table.
    /// If each has a width or a percentage, only `min` or the set width of the cell widens them.
    pub fn ask_across(&mut self, span: std::ops::Range<usize>, min: f32, max: f32, is_fixed: bool) {
        let part = Self {
            min: self.min[span.clone()].to_vec(),
            max: self.max[span.clone()].to_vec(),
            fixed: self.fixed[span.clone()].to_vec(),
            percent: self.percent[span.clone()].to_vec(),
        };
        let has_auto = (0..part.min.len()).any(|i| part.percent[i].is_none() && !part.fixed[i]);
        let mins = part.widths(min);
        let maxes = (has_auto || is_fixed).then(|| part.widths(max));
        for (offset, column) in span.enumerate() {
            self.min[column] = self.min[column].max(mins[offset]);
            let asked = maxes.as_ref().map_or(0.0, |widths| widths[offset]);
            self.max[column] = self.max[column].max(asked).max(self.min[column]);
        }
    }

    /// Percentages past the whole table are lost, the last columns first.
    pub fn finish(&mut self) {
        let mut left = 1.0f32;
        for percent in self.percent.iter_mut().flatten() {
            *percent = percent.min(left);
            left -= *percent;
        }
        for (max, min) in self.max.iter_mut().zip(&self.min) {
            *max = max.max(*min);
        }
    }

    pub fn min_sum(&self) -> f32 {
        self.min.iter().sum()
    }

    /// The width of the content, without the room that percentages ask for.
    pub fn content_sum(&self) -> f32 {
        self.max.iter().sum()
    }

    /// The width at which no column is narrower than its content or its percentage asks.
    pub fn max_sum(&self) -> f32 {
        let (mut widest, mut percents, mut others) = (0.0f32, 0.0f32, 0.0f32);
        for (max, percent) in self.max.iter().zip(&self.percent) {
            match *percent {
                Some(percent) if percent > 0.0 => {
                    widest = widest.max(max / percent);
                    percents += percent;
                }
                _ => others += max,
            }
        }
        if others > 0.0 && percents > 0.0 {
            let rest = 1.0 - percents;
            widest = widest.max(if rest > 1e-4 {
                others / rest
            } else {
                UNBOUNDED
            });
        }
        widest.max(self.content_sum()).min(UNBOUNDED)
    }

    /// Share `available` out: first to the percentages, then to the set lengths, then to the rest.
    pub fn widths(&self, available: f32) -> Vec<f32> {
        let mut widths = self.min.clone();
        let mut left = available - self.min_sum();
        let is_fixed = |i: usize| self.percent[i].is_none() && self.fixed[i];
        let is_auto = |i: usize| self.percent[i].is_none() && !self.fixed[i];
        let share = |i: usize| self.percent[i].map_or(0.0, |percent| percent * available);
        let steps: [&dyn Fn(usize) -> f32; 3] = [
            &share,
            &|i| if is_fixed(i) { self.max[i] } else { 0.0 },
            &|i| if is_auto(i) { self.max[i] } else { 0.0 },
        ];
        for wanted in steps {
            if left <= 0.0 {
                return widths;
            }
            let room = |i: usize| (wanted(i) - self.min[i]).max(0.0);
            let sum: f32 = (0..widths.len()).map(room).sum();
            if sum > 0.0 {
                let part = (left / sum).min(1.0);
                for (i, width) in widths.iter_mut().enumerate() {
                    *width += room(i) * part;
                }
                left -= sum;
            }
        }
        if left > 0.0 {
            self.spread(&mut widths, left);
        }
        widths
    }

    /// Give the columns what is left when each of them has all it asked for.
    fn spread(&self, widths: &mut [f32], left: f32) {
        let columns = 0..widths.len();
        let auto = |i: &usize| self.percent[*i].is_none() && !self.fixed[*i];
        let fixed = |i: &usize| self.percent[*i].is_none() && self.fixed[*i];
        let (group, weights): (Vec<usize>, &dyn Fn(usize) -> f32) =
            if columns.clone().any(|i| auto(&i)) {
                (columns.filter(auto).collect(), &|i| self.max[i])
            } else if columns.clone().any(|i| fixed(&i) && self.max[i] > 0.0) {
                (columns.filter(fixed).collect(), &|i| self.max[i])
            } else {
                (columns.collect(), &|i| self.percent[i].unwrap_or(0.0))
            };
        let sum: f32 = group.iter().map(|&i| weights(i)).sum();
        for &i in &group {
            let part = if sum > 0.0 {
                weights(i) / sum
            } else {
                1.0 / group.len() as f32
            };
            widths[i] += left * part;
        }
    }
}
