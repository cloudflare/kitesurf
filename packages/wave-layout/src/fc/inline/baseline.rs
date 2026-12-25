// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `vertical-align` offsets, accumulated through nested inline boxes.

use crate::style_extract::VerticalAlign;

/// Font metrics of the box an inline is aligned in.
#[derive(Clone, Copy, Default)]
pub(super) struct ParentMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub x_height: f32,
    pub font_size: f32,
}

/// How far a box's baseline sits below that of its alignment group. Group 0 is the line itself.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct BaselineShift {
    shift: f32,
    group: u32,
}

/// Leading-inclusive extents of an inline box above and below its baseline.
#[derive(Clone, Copy, Default)]
pub(crate) struct BoxExtents {
    pub over: f32,
    pub under: f32,
    pub line_height: f32,
}

/// What the edge of a group touches: an edge of the line, or of the text of the parent box.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edge {
    Top,
    Bottom,
    /// The parent's ascent.
    TextTop(f32),
    /// The parent's descent.
    TextBottom(f32),
    /// The middle of the group, at half of the parent's x-height above its baseline.
    Middle(f32),
}

/// A box that is aligned by an edge or by its middle, with everything in it that is aligned to its
/// baseline. All of that moves as one, so the edge is that of the box in it which reaches farthest.
#[derive(Clone, Copy, Debug)]
pub(super) struct AlignGroup {
    edge: Edge,
    parent: BaselineShift,
    /// What an inline box takes on each line it is on in standards mode, whatever is in it.
    strut: Option<(f32, f32)>,
    /// The closest group around it that is at an edge of the line, or 0. To the groups in it that
    /// are at such an edge as well, that group is the line.
    line: u32,
}

/// A group on the current line.
#[derive(Clone, Copy, Debug, Default)]
struct Placed {
    is_used: bool,
    extents: Option<(f32, f32)>,
    /// The tallest groups in it that are at its top and at its bottom.
    at_edges: (f32, f32),
    /// How far the baseline of the group sits below that of the line.
    offset: f32,
}

/// The groups of an inline formatting context, and the extents of its current line.
#[derive(Default)]
pub(super) struct Alignment {
    groups: Vec<AlignGroup>,
    placed: Vec<Placed>,
    used: Vec<u32>,
    line: Option<(f32, f32)>,
    /// Whether inline boxes have a strut on the current line, as the line itself does.
    has_struts: bool,
}

impl Alignment {
    pub fn clear(&mut self) {
        self.groups.clear();
        self.placed.clear();
        self.used.clear();
    }

    pub fn groups(&self) -> &[AlignGroup] {
        &self.groups
    }

    pub fn restore(&mut self, groups: &[AlignGroup]) {
        self.groups.extend_from_slice(groups);
    }

    /// The shift of a child box aligned in a box with the shift `base`.
    pub fn child(
        &mut self,
        base: BaselineShift,
        valign: VerticalAlign,
        extents: BoxExtents,
        parent: impl FnOnce() -> ParentMetrics,
    ) -> BaselineShift {
        let edge = match valign {
            VerticalAlign::Top => Edge::Top,
            VerticalAlign::Bottom => Edge::Bottom,
            VerticalAlign::TextTop => Edge::TextTop(parent().ascent),
            VerticalAlign::TextBottom => Edge::TextBottom(parent().descent),
            VerticalAlign::Middle => Edge::Middle(parent().x_height),
            _ => return base.child(valign, extents, parent),
        };
        self.open(edge, base, Some((extents.over, extents.under)))
    }

    /// The shift of a box without any content that is aligned on its own. Its size is not known
    /// yet, so one that needs no other box for its place gets that place from `BaselineShift`.
    pub fn atomic(&mut self, base: BaselineShift, valign: VerticalAlign) -> BaselineShift {
        match valign {
            VerticalAlign::Top => self.open(Edge::Top, base, None),
            VerticalAlign::Bottom => self.open(Edge::Bottom, base, None),
            _ => base,
        }
    }

    fn open(
        &mut self,
        edge: Edge,
        parent: BaselineShift,
        strut: Option<(f32, f32)>,
    ) -> BaselineShift {
        let line = parent.index().map_or(0, |index| {
            let around = self.groups[index];
            if around.edge.is_of_line() {
                parent.group
            } else {
                around.line
            }
        });
        self.groups.push(AlignGroup {
            edge,
            parent,
            strut,
            line,
        });
        BaselineShift {
            shift: 0.0,
            group: u32::try_from(self.groups.len()).unwrap_or(0),
        }
    }

    /// Start a line whose own box has the extents `strut`.
    pub fn start_line(&mut self, strut: Option<(f32, f32)>) {
        self.line = strut;
        self.has_struts = strut.is_some();
        self.placed.resize(self.groups.len(), Placed::default());
        for id in self.used.drain(..) {
            self.placed[id as usize] = Placed::default();
        }
    }

    /// A text run or atom in the line itself, the common case, needs no call.
    #[inline]
    pub fn add(&mut self, base: BaselineShift, over: f32, under: f32) {
        let extents = (over - base.shift, under + base.shift);
        if base.group == 0 {
            grow(&mut self.line, extents);
            return;
        }
        self.add_group(base.group, extents);
    }

    #[inline(never)]
    fn add_group(&mut self, group: u32, extents: (f32, f32)) {
        let index = group as usize - 1;
        self.mark_used(index);
        grow(&mut self.placed[index].extents, extents);
    }

    /// Groups that sit in another one count for the extents of that one, too.
    fn mark_used(&mut self, index: usize) {
        let mut next = Some(index);
        while let Some(index) = next.filter(|&index| !self.placed[index].is_used) {
            self.placed[index].is_used = true;
            self.used.push(index as u32);
            if let Some(strut) = self.groups[index].strut.filter(|_| self.has_struts) {
                grow(&mut self.placed[index].extents, strut);
            }
            next = self.groups[index].around().index();
        }
    }

    /// The ascent and descent of the line once the groups at its edges fit as well.
    pub fn finish_line(&mut self) -> (f32, f32) {
        let mut at_edges = (0.0f32, 0.0f32);
        // A group is opened after the one around it, so its index is higher.
        let used = &mut self.used;
        for at in 1..used.len() {
            let value = used[at];
            let mut hole = at;
            while hole > 0 && used[hole - 1] > value {
                used[hole] = used[hole - 1];
                hole -= 1;
            }
            used[hole] = value;
        }
        // Adding a group below can mark more of them, which this line leaves for the next.
        let used_len = self.used.len();
        for position in (0..used_len).rev() {
            let index = self.used[position] as usize;
            let group = self.groups[index];
            let AlignGroup { edge, parent, .. } = group;
            let placed = &mut self.placed[index];
            let (over, under) = fit(placed.extents, placed.at_edges);
            placed.extents = Some((over, under));
            let line = group.around().index();
            let at_edges = match line {
                Some(line) => &mut self.placed[line].at_edges,
                None => &mut at_edges,
            };
            match edge {
                Edge::Top => at_edges.0 = at_edges.0.max(over + under),
                Edge::Bottom => at_edges.1 = at_edges.1.max(over + under),
                Edge::TextTop(ascent) => {
                    self.add(parent.shifted(over - ascent), over, under);
                }
                Edge::TextBottom(descent) => {
                    self.add(parent.shifted(descent - under), over, under);
                }
                Edge::Middle(x_height) => {
                    self.add(parent.shifted((over - under - x_height) * 0.5), over, under);
                }
            }
        }
        fit(self.line, at_edges)
    }

    /// Place the groups of a finished line that has these extents.
    pub fn place(&mut self, line_ascent: f32, line_descent: f32) {
        for position in 0..self.used.len() {
            let index = self.used[position] as usize;
            let group = self.groups[index];
            let AlignGroup { edge, parent, .. } = group;
            let (over, under) = self.placed[index].extents.unwrap_or_default();
            let line = group.around().index().map(|line| self.placed[line]);
            let (at, (ascent, descent)) = line.map_or((0.0, (line_ascent, line_descent)), |line| {
                (line.offset, line.extents.unwrap_or_default())
            });
            self.placed[index].offset = match edge {
                Edge::Top => at + over - ascent,
                Edge::Bottom => at + descent - under,
                Edge::TextTop(ascent) => self.resolve(parent) + over - ascent,
                Edge::TextBottom(descent) => self.resolve(parent) + descent - under,
                Edge::Middle(x_height) => self.resolve(parent) + (over - under - x_height) * 0.5,
            };
        }
    }

    /// The offset from the baseline of the line that was placed last.
    pub fn resolve(&self, base: BaselineShift) -> f32 {
        let Some(index) = base.index() else {
            return base.shift;
        };
        let placed = self.placed.get(index).copied().unwrap_or_default();
        let offset = match self.groups.get(index) {
            // In quirks mode a box without anything in it has no height.
            Some(AlignGroup {
                edge: Edge::Middle(x_height),
                parent,
                ..
            }) if !placed.is_used => self.resolve(*parent) - x_height * 0.5,
            _ => placed.offset,
        };
        offset + base.shift
    }
}

impl Edge {
    fn is_of_line(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

impl AlignGroup {
    /// What the group is placed in.
    fn around(self) -> BaselineShift {
        if self.edge.is_of_line() {
            return BaselineShift {
                shift: 0.0,
                group: self.line,
            };
        }
        self.parent
    }
}

/// The extents of a line, once groups of these heights fit at its top and at its bottom.
fn fit(extents: Option<(f32, f32)>, (top, bottom): (f32, f32)) -> (f32, f32) {
    let (mut over, mut under) = extents.unwrap_or_default();
    under = under.max(top - over);
    over = over.max(bottom - under);
    (over, under)
}

fn grow(extents: &mut Option<(f32, f32)>, (over, under): (f32, f32)) {
    let Some((a, d)) = *extents else {
        *extents = Some((over, under));
        return;
    };
    if fits(over, a) && fits(under, d) {
        return;
    }
    *extents = Some((a.max(over), d.max(under)));
}

/// Whether a maximum with `new` leaves `old` bit for bit as it is.
fn fits(new: f32, old: f32) -> bool {
    new < old || new.to_bits() == old.to_bits()
}

impl BaselineShift {
    /// The bits of the shift and its group, for a cache key.
    pub(super) fn bits(self) -> (u32, u32) {
        (self.shift.to_bits(), self.group)
    }

    /// A shift from the bits that `bits` returned.
    pub(super) fn from_bits(shift: u32, group: u32) -> Self {
        Self {
            shift: f32::from_bits(shift),
            group,
        }
    }

    fn index(self) -> Option<usize> {
        (self.group as usize).checked_sub(1)
    }

    fn shifted(self, by: f32) -> Self {
        Self {
            shift: self.shift + by,
            ..self
        }
    }

    /// The shift of a child box that has no boxes in it which could move it. `Alignment` opens a
    /// group for one at an edge of the line, so that adds nothing here.
    pub fn child(
        self,
        valign: VerticalAlign,
        extents: BoxExtents,
        parent: impl FnOnce() -> ParentMetrics,
    ) -> Self {
        let BoxExtents {
            over,
            under,
            line_height,
        } = extents;
        self.shifted(match valign {
            VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
            VerticalAlign::Sub => parent().font_size / 5.0 + 1.0,
            VerticalAlign::Super => -(parent().font_size / 3.0 + 1.0),
            VerticalAlign::Length(px) => -px,
            VerticalAlign::Percent(pct) => -pct * line_height,
            VerticalAlign::Calc { px, pct } => -(px + pct * line_height),
            VerticalAlign::Middle => (over - under - parent().x_height) * 0.5,
            VerticalAlign::TextTop => over - parent().ascent,
            VerticalAlign::TextBottom => parent().descent - under,
        })
    }
}
