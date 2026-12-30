// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boolean flag bits on BoxStyle.

/// Bit flags packing boolean layout triggers on [`BoxStyle`].
pub const FLAG_HAS_INLINE_EDGES: u32 = 1 << 0;
pub const FLAG_HAS_TRANSFORM: u32 = 1 << 1;
pub const FLAG_HAS_BACKDROP_FILTER: u32 = 1 << 2;
pub const FLAG_HAS_FILTER: u32 = 1 << 3;
pub const FLAG_HAS_ISOLATION: u32 = 1 << 4;
pub const FLAG_HAS_MIX_BLEND_MODE: u32 = 1 << 5;
pub const FLAG_HAS_CLIP_PATH: u32 = 1 << 6;
pub const FLAG_HAS_MASK: u32 = 1 << 7;
pub const FLAG_HAS_PERSPECTIVE: u32 = 1 << 8;
pub const FLAG_GRID_AUTO_FLOW_COLUMN: u32 = 1 << 9;
pub const FLAG_HAS_CONTAIN_CB: u32 = 1 << 10;
pub const FLAG_GRID_AUTO_FLOW_DENSE: u32 = 1 << 11;
pub const FLAG_VISIBILITY_HIDDEN: u32 = 1 << 12;
pub const FLAG_POINTER_EVENTS_NONE: u32 = 1 << 13;
pub const FLAG_INLINE_LIST_ITEM: u32 = 1 << 14;
pub const FLAG_ORIGINAL_INLINE_LEVEL: u32 = 1 << 15;
pub const FLAG_IS_SIZE_CONTAINER: u32 = 1 << 16;
pub const FLAG_FONT_KERNING: u32 = 1 << 17;
pub const FLAG_FONT_LIGATURES: u32 = 1 << 18;
pub const FLAG_HYPHENS_NONE: u32 = 1 << 19;
pub const FLAG_TAB_SIZE_IS_LENGTH: u32 = 1 << 20;
pub const FLAG_LIST_STYLE_INSIDE: u32 = 1 << 21;
pub const FLAG_RUBY_UNDER: u32 = 1 << 22;
pub const FLAG_TEXT_TRANSFORM_UPPERCASE: u32 = 1 << 23;
pub const FLAG_TEXT_TRANSFORM_LOWERCASE: u32 = 1 << 24;
pub const FLAG_TEXT_TRANSFORM_CAPITALIZE: u32 = 1 << 25;
pub const FLAG_TEXT_SPACING_TRIM_NONE: u32 = 1 << 26;
pub const FLAG_HAS_INLINE_SIZE_CONTAINMENT: u32 = 1 << 27;
pub const FLAG_COLUMN_GAP_NORMAL: u32 = 1 << 28;
pub const FLAG_ROW_GAP_NORMAL: u32 = 1 << 29;
pub const FLAG_HAS_SIZE_CONTAINMENT: u32 = 1 << 30;
pub const FLAG_SKIPS_CONTENTS: u32 = 1 << 31;
pub(super) const INHERITED_FLAGS: u32 = FLAG_TEXT_TRANSFORM_UPPERCASE
    | FLAG_TEXT_TRANSFORM_LOWERCASE
    | FLAG_TEXT_TRANSFORM_CAPITALIZE
    | FLAG_TEXT_SPACING_TRIM_NONE
    | FLAG_VISIBILITY_HIDDEN
    | FLAG_POINTER_EVENTS_NONE
    | FLAG_FONT_KERNING
    | FLAG_FONT_LIGATURES
    | FLAG_HYPHENS_NONE
    | FLAG_TAB_SIZE_IS_LENGTH
    | FLAG_LIST_STYLE_INSIDE
    | FLAG_RUBY_UNDER;
