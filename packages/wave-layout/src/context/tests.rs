use super::{
    Arc, ConstraintSpace, ExclusionSpace, FloatBandSide, FloatExclusion, KeyHasher, MarginStrut,
    OofStaticPosition, OuterHeights, Rc, SharedSpaces, SubgridGaps, SubgridTracks, clamp_band,
};
use crate::geometry::{Direction, LogicalPoint, LogicalRect, LogicalSize, PhysicalSize, WritingMode};

fn rect(inline: f32, block: f32, inline_size: f32, block_size: f32) -> LogicalRect {
    LogicalRect {
        origin: LogicalPoint { inline, block },
        size: LogicalSize {
            inline: inline_size,
            block: block_size,
        },
    }
}

fn exclusion(
    inline: f32,
    block: f32,
    inline_size: f32,
    block_size: f32,
    side: FloatBandSide,
) -> FloatExclusion {
    let rect = rect(inline, block, inline_size, block_size);
    FloatExclusion { rect, side }
}

fn viewport(width: f32, height: f32) -> ConstraintSpace {
    let mode = WritingMode::HorizontalTb;
    ConstraintSpace::for_viewport(width, height, mode, Direction::Ltr, false)
}

fn assert_strut(strut: MarginStrut, expected: (f32, f32, f32)) {
    assert_eq!((strut.positive, strut.negative, strut.sum()), expected);
}

fn assert_band(actual: (f32, f32, f32), expected: (f32, f32, f32)) {
    assert_eq!(actual, expected);
}

#[test]
fn margin_strut_collapses_positive_only() {
    let mut strut = MarginStrut::default();
    strut.append(10.0);
    strut.append(25.0);
    strut.append(15.0);
    assert_strut(strut, (25.0, 0.0, 25.0));
    assert!(!strut.is_empty());
}

#[test]
fn margin_strut_collapses_negative_only() {
    let mut strut = MarginStrut::default();
    strut.append(-10.0);
    strut.append(-30.0);
    strut.append(-20.0);
    assert_strut(strut, (0.0, -30.0, -30.0));
    assert!(!strut.is_empty());
}

#[test]
fn margin_strut_collapses_mixed_and_combines() {
    let mut strut = MarginStrut::default();
    strut.append(20.0);
    strut.append(-8.0);
    strut.append(12.0);
    strut.append(-15.0);
    assert_strut(strut, (20.0, -15.0, 5.0));
    strut.combine(MarginStrut {
        positive: 30.0,
        negative: -4.0,
        ..MarginStrut::default()
    });
    assert_strut(strut, (30.0, -15.0, 15.0));
    let empty = MarginStrut::default();
    assert!(empty.is_empty());
    assert_eq!(empty.sum(), 0.0);
}

#[test]
fn exclusion_space_narrows_band_and_stacks_below_floats() {
    let mut space = ExclusionSpace::new();
    assert!(space.is_empty());
    assert_eq!(space.len(), 0);
    space.add_float(exclusion(0.0, 0.0, 40.0, 50.0, FloatBandSide::Left));
    space.add_float(exclusion(260.0, 10.0, 40.0, 60.0, FloatBandSide::Right));
    assert_eq!(space.len(), 2);
    assert!(!space.is_empty());
    let all = (0.0, 300.0);
    assert_eq!(space.available_band(0.0, 40.0, all), (40.0, 260.0));
    assert_eq!(space.available_band(80.0, 20.0, all), all);
    assert_eq!(space.available_band(0.0, 40.0, (60.0, 90.0)), (60.0, 90.0));
    assert_eq!(space.available_band(0.0, 40.0, (-15.0, 20.0)), (20.0, 20.0));
    assert_eq!(
        space.available_band(80.0, 20.0, (-15.0, 20.0)),
        (-15.0, 20.0)
    );

    let mut left = ExclusionSpace::new();
    left.add_float(exclusion(0.0, 0.0, 100.0, 30.0, FloatBandSide::Left));
    let band = left.find_band_for_box(0.0, 250.0, 20.0, all);
    assert_band(band, (30.0, 0.0, 300.0));

    let mut stacked = ExclusionSpace::new();
    stacked.add_float(exclusion(0.0, 0.0, 100.0, 30.0, FloatBandSide::Left));
    stacked.add_float(exclusion(200.0, 0.0, 100.0, 50.0, FloatBandSide::Right));
    let band = stacked.find_band_for_box(0.0, 250.0, 20.0, all);
    assert_band(band, (50.0, 0.0, 300.0));
}

#[test]
fn a_band_past_the_edges_of_the_context_is_free_up_to_its_floats() {
    let mut space = ExclusionSpace::new();
    let within = (-10.0, 310.0);
    assert_eq!(space.available_band(0.0, 10.0, within), within);
    space.add_float(exclusion(-10.0, 0.0, 5.0, 30.0, FloatBandSide::Left));
    assert_eq!(space.available_band(0.0, 10.0, within), (-5.0, 310.0));
    assert_eq!(space.available_band(0.0, 10.0, (0.0, 300.0)), (0.0, 300.0));
    space.add_float(exclusion(260.0, 0.0, 50.0, 20.0, FloatBandSide::Right));
    assert_eq!(space.available_band(0.0, 10.0, within), (-5.0, 260.0));
    let band = space.find_band_for_box(0.0, 312.0, 10.0, within);
    assert_band(band, (20.0, -5.0, 310.0));
    let band = space.find_band_for_box(0.0, 320.0, 10.0, within);
    assert_band(band, (30.0, -10.0, 310.0));

    space.toggle_mirror(300.0);
    assert_eq!(space.available_band(0.0, 10.0, within), (40.0, 305.0));
    assert_eq!(space.available_band(40.0, 10.0, within), within);
}

#[test]
fn exclusion_space_moves_oversized_box_past_floats() {
    let mut space = ExclusionSpace::new();
    space.add_float(exclusion(0.0, 10.0, 80.0, 40.0, FloatBandSide::Left));
    space.add_float(exclusion(150.0, 0.0, 50.0, 70.0, FloatBandSide::Right));
    let band = space.find_band_for_box(0.0, 400.0, 20.0, (0.0, 300.0));
    assert_band(band, (70.0, 0.0, 300.0));
    assert_eq!(space.max_float_block_end(), 70.0);
}

#[test]
fn open_floats_added_in_the_mirrored_view_move_and_clear_in_both_views() {
    let mut space = ExclusionSpace::new();
    space.toggle_mirror(300.0);
    let float = exclusion(220.0, 0.0, 80.0, 40.0, FloatBandSide::Right);
    space.add_open_float(float, 0.0);
    assert!(space.clears_open_float(false, true));
    assert!(!space.clears_open_float(true, false));
    let all = (0.0, 300.0);
    assert_eq!(space.available_band(0.0, 10.0, all), (0.0, 220.0));

    space.toggle_mirror(300.0);
    assert!(space.clears_open_float(true, false));
    assert!(!space.clears_open_float(false, true));
    assert!(space.settle(20.0));
    assert_eq!(space.available_band(0.0, 10.0, all), all);
    assert_eq!(space.available_band(50.0, 10.0, all), (80.0, 300.0));
    assert_eq!(space.clearance_offset(true, false, 0.0), 60.0);

    space.toggle_mirror(300.0);
    assert_eq!(space.available_band(50.0, 10.0, all), (0.0, 220.0));
    assert_eq!(space.clearance_offset(false, true, 0.0), 60.0);
}

#[test]
fn settled_floats_move_to_another_space_in_both_views() {
    let mut space = ExclusionSpace::new();
    space.add_float(exclusion(0.0, 0.0, 50.0, 10.0, FloatBandSide::Left));
    space.toggle_mirror(300.0);
    space.add_open_float(exclusion(0.0, 10.0, 80.0, 40.0, FloatBandSide::Left), 0.0);
    assert!(
        !space.is_settled(),
        "a margin can still move the second one"
    );
    space.settle(0.0);
    assert!(space.is_settled() && space.ends_above(50.0) && !space.ends_above(49.0));

    for is_mirrored in [false, true] {
        let mut other = ExclusionSpace::new();
        if is_mirrored {
            other.toggle_mirror(300.0);
        }
        other.add_settled(space.floats_from(1), 5.0);
        assert_eq!(other.is_mirrored(), is_mirrored);
        assert!(other.is_settled() && other.ends_above(55.0));
        assert_eq!(other.max_float_block_start(), 15.0);
        let band = other.available_band(15.0, 10.0, (0.0, 300.0));
        let free = if is_mirrored {
            (80.0, 300.0)
        } else {
            (0.0, 220.0)
        };
        assert_eq!(band, free);
    }
}

#[test]
fn exclusion_space_clearance_and_fingerprint() {
    let mut space = ExclusionSpace::new();
    let empty_fp = space.fingerprint();
    space.add_float(exclusion(0.0, 0.0, 80.0, 30.0, FloatBandSide::Left));
    let one_float_fp = space.fingerprint();
    space.add_float(exclusion(220.0, 0.0, 80.0, 50.0, FloatBandSide::Right));
    assert_ne!(empty_fp, one_float_fp);
    assert_ne!(one_float_fp, space.fingerprint());
    assert_eq!(space.fingerprint(), space.clone().fingerprint());
    let mut mirrored = space.clone();
    mirrored.toggle_mirror(200.0);
    assert_ne!(space.fingerprint(), mirrored.fingerprint());
    let mut open = ExclusionSpace::new();
    open.add_open_float(exclusion(0.0, 0.0, 80.0, 30.0, FloatBandSide::Left), 0.0);
    let mut settled = open.clone();
    let _ = settled.settle(0.0);
    assert_ne!(open.fingerprint(), settled.fingerprint());
    assert_eq!(space.max_float_block_end(), 50.0);
    assert_eq!(space.clearance_offset(true, false, 10.0), 30.0);
    assert_eq!(space.clearance_offset(false, true, 10.0), 50.0);
    assert_eq!(space.clearance_offset(true, true, 10.0), 50.0);
    assert_eq!(space.clearance_offset(false, false, 10.0), 10.0);
    assert_eq!(space.clearance_offset(true, true, 80.0), 80.0);
    assert_eq!(ExclusionSpace::new().max_float_block_end(), 0.0);
}

#[test]
fn constraint_space_for_viewport_sets_logical_axes() {
    let horizontal = viewport(800.0, 600.0);
    assert_eq!(horizontal.available.inline, 800.0);
    assert_eq!(horizontal.available.block, 600.0);
    assert_eq!(horizontal.pct_inline, Some(800.0));
    assert_eq!(horizontal.pct_block, Some(600.0));
    assert_eq!(horizontal.fixed_inline, Some(800.0));
    assert_eq!(horizontal.fixed_block, Some(600.0));
    assert!(horizontal.is_new_bfc);
    assert!(!horizontal.quirks_mode);

    let vertical =
        ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::VerticalRl, Direction::Rtl, true);
    assert_eq!(vertical.available.inline, 600.0);
    assert_eq!(vertical.available.block, 800.0);
    assert_eq!(vertical.writing_mode, WritingMode::VerticalRl);
    assert_eq!(vertical.direction, Direction::Rtl);
    assert!(vertical.quirks_mode);
}

#[test]
fn constraint_space_cache_key_is_deterministic_and_sensitive() {
    let base = viewport(800.0, 600.0);
    assert_eq!(base.cache_key(7), base.cache_key(7));
    assert_eq!(base.cache_key(7), base.clone().cache_key(7));
    assert_ne!(base.cache_key(7), base.cache_key(8));
    assert_ne!(base.cache_key(0), viewport(1024.0, 600.0).cache_key(0));

    let mut vertical = base.clone();
    vertical.writing_mode = WritingMode::VerticalRl;
    assert_ne!(base.cache_key(0), vertical.cache_key(0));

    let mut rtl = base.clone();
    rtl.direction = Direction::Rtl;
    assert_ne!(base.cache_key(0), rtl.cache_key(0));

    let mut quirks = base.clone();
    quirks.quirks_mode = true;
    assert_ne!(base.cache_key(0), quirks.cache_key(0));

    let mut subgrid = base.clone();
    subgrid.set_subgrid_cols(Some(SubgridTracks {
        track_sizes: vec![100.0, 50.0],
        gutter: 10.0,
    }));
    assert_ne!(base.cache_key(0), subgrid.cache_key(0));

    let mut fragmentainer = base.clone();
    fragmentainer.set_fragmentainer_block_size(Some(400.0));
    fragmentainer.set_fragmentainer_offset(20.0);
    assert_ne!(base.cache_key(0), fragmentainer.cache_key(0));
    assert_ne!(base.constraint_hash(), fragmentainer.constraint_hash());

    let mut bfc = base.clone();
    bfc.bfc_inline_offset = 12.0;
    assert_ne!(base.constraint_hash(), bfc.constraint_hash());
    bfc.bfc_inline_offset = 0.0;
    bfc.bfc_container_inline = 320.0;
    assert_ne!(base.constraint_hash(), bfc.constraint_hash());
}

#[test]
fn shared_spaces_match_normalized_spaces_without_copying_them() {
    let mut base = viewport(800.0, 600.0);
    base.abs_block_y = 42.0;
    base.set_fragmentainer_offset(7.0);
    base.top_strut = MarginStrut {
        positive: 3.0,
        negative: -2.0,
        quirky: 1.0,
        ignores_quirky: true,
    };
    base.keep_inline_band = (10.0, 20.0);
    base.set_keep_inline_extent(Some((5.0, 15.0)));
    base.used_inline = Some(300.0);
    base.used_block = Some(120.0);
    base.writing_mode = WritingMode::VerticalRl;
    base.set_ruby_extra(2.5);
    base.set_subgrid_cols(Some(SubgridTracks {
        track_sizes: vec![100.0, 50.0],
        gutter: 10.0,
    }));
    base.set_subgrid_gaps(Some(Arc::new(SubgridGaps {
        rows: vec![(1, 2, 3.0)],
        cols: Vec::new(),
    })));
    let positioned = base.without_position();
    let placed = base.without_place();
    assert_eq!(base.without_position(), positioned);
    assert_eq!(base.without_place(), placed);
    let mut shifted = base.clone();
    shifted.abs_block_y = 90.0;
    shifted.set_fragmentainer_offset(11.0);
    assert_eq!(shifted.without_position(), positioned);
    assert_eq!(
        shifted.without_position().shared_hash(false),
        base.without_position().shared_hash(false)
    );
    let mut wider = base.clone();
    wider.available.inline = 801.0;
    assert_ne!(wider.without_position(), positioned);
    assert_ne!(wider.without_place(), placed);
    assert_ne!(
        wider.without_position().shared_hash(false),
        base.without_position().shared_hash(false)
    );
    let mut shared = SharedSpaces::default();
    let first = shared.share_without_position(&base);
    let again = shared.share_without_position(&shifted);
    assert!(Rc::ptr_eq(&first, &again));
    assert_eq!(*first, positioned);
    let placed_shared = shared.share_without_place(&base);
    assert_eq!(*placed_shared, placed);
    assert_eq!(shared.len, 2);
}

#[test]
fn shared_spaces_match_the_copy_on_nan_zero_and_place_fields() {
    let mut shared = SharedSpaces::default();
    let mut base = viewport(800.0, 600.0);
    base.set_keep_inline_extent(Some((1.0, 2.0)));
    let mut placed = base.clone();
    placed.set_keep_inline_extent(Some((3.0, 4.0)));
    let first = shared.share_without_place(&base);
    let second = shared.share_without_place(&placed);
    assert!(!Rc::ptr_eq(&first, &second));
    assert_eq!(*first, base.without_place());
    assert_eq!(*second, placed.without_place());

    let mut nan = viewport(800.0, 600.0);
    nan.available.inline = f32::NAN;
    let mut same_nan = viewport(800.0, 600.0);
    same_nan.available.inline = f32::NAN;
    assert_ne!(nan.without_position(), same_nan.without_position());
    let nan_first = shared.share_without_position(&nan);
    let nan_second = shared.share_without_position(&same_nan);
    assert!(!Rc::ptr_eq(&nan_first, &nan_second));

    let mut zero = viewport(800.0, 600.0);
    zero.available.inline = 0.0;
    let mut negative = viewport(800.0, 600.0);
    negative.available.inline = -0.0;
    assert_eq!(zero.without_position(), negative.without_position());
    let zero_first = shared.share_without_position(&zero);
    let zero_second = shared.share_without_position(&negative);
    assert!(Rc::ptr_eq(&zero_first, &zero_second));

    let infinite = shared.share_without_place(&viewport(800.0, 600.0));
    let infinite_again = shared.share_without_place(&viewport(800.0, 600.0));
    assert!(Rc::ptr_eq(&infinite, &infinite_again));
}

#[test]
fn a_layout_key_has_only_the_heights_that_the_box_reads() {
    const HEIGHTS: [OuterHeights; 3] = [
        OuterHeights::None,
        OuterHeights::Percentages,
        OuterHeights::All,
    ];
    let base = viewport(800.0, 600.0);
    let mut roomier = base.clone();
    roomier.available.block = 900.0;
    let mut taller = base.clone();
    taller.pct_block = Some(900.0);
    let mut looser = base.clone();
    looser.quirk_pct_block = true;
    for (other, same) in [
        (roomier, [true, true, false]),
        (taller, [true, false, false]),
        (looser, [true, false, false]),
    ] {
        let is_same = |heights| base.layout_cache_hash(heights) == other.layout_cache_hash(heights);
        assert_eq!(HEIGHTS.map(is_same), same, "{other:?}");
    }
    let wider = viewport(900.0, 600.0);
    let is_same = |heights| base.layout_cache_hash(heights) == wider.layout_cache_hash(heights);
    assert_eq!(HEIGHTS.map(is_same), [false; 3]);
}

#[test]
fn a_static_position_touches_the_start_sides_of_its_container() {
    let size = PhysicalSize {
        width: 100.0,
        height: 60.0,
    };
    let point = LogicalPoint {
        inline: 10.0,
        block: 20.0,
    };
    let at = |mode, dir| {
        let pos = OofStaticPosition::at_start(point, size, mode, dir);
        (pos.x, pos.y, pos.x_end, pos.y_end)
    };
    use {Direction::*, WritingMode::*};
    assert_eq!(at(HorizontalTb, Ltr), (10.0, 20.0, false, false));
    assert_eq!(at(HorizontalTb, Rtl), (90.0, 20.0, true, false));
    assert_eq!(at(VerticalRl, Ltr), (80.0, 10.0, true, false));
    assert_eq!(at(VerticalLr, Rtl), (20.0, 50.0, false, true));
    assert_eq!(at(SidewaysLr, Ltr), (20.0, 50.0, false, true));
}

#[test]
fn key_hasher_spreads_consecutive_u32s_over_all_64_bits() {
    use std::hash::Hasher;
    let mut keys = rustc_hash::FxHashSet::default();
    let mut high_halves = rustc_hash::FxHashSet::default();
    for value in 0u32..200_000 {
        let mut hasher = KeyHasher::new();
        hasher.write_u32(value);
        let key = hasher.finish();
        high_halves.insert(key >> 32);
        assert!(keys.insert(key), "{value}");
    }
    assert!(high_halves.len() > 1);
}

fn assert_band_matches(space: &ExclusionSpace, offset: f32, height: f32, within: (f32, f32)) {
    let cached = space.available_band(offset, height, within);
    let (start, end) = space.band_edges(offset, height, within);
    let uncached = clamp_band(start, end, within);
    assert_eq!(
        (cached.0.to_bits(), cached.1.to_bits()),
        (uncached.0.to_bits(), uncached.1.to_bits()),
        "offset {offset} height {height} within {within:?}"
    );
}

#[test]
fn cached_band_matches_uncached_through_queries_and_mutations() {
    let mut space = ExclusionSpace::new();
    space.add_float(exclusion(0.0, 0.0, 60.0, 40.0, FloatBandSide::Left));
    space.add_float(exclusion(220.0, 10.0, 70.0, 50.0, FloatBandSide::Right));
    space.add_float(exclusion(30.0, 15.0, 40.0, 20.0, FloatBandSide::Left));
    let within = (0.0, 300.0);
    for step in 0..80 {
        let offset = step as f32 * 1.5;
        for height in [0.0, 1.0, 12.0, 60.0] {
            assert_band_matches(&space, offset, height, within);
        }
    }
    let snapshot = space.snapshot();
    space.add_float(exclusion(10.0, 5.0, 50.0, 90.0, FloatBandSide::Left));
    assert_band_matches(&space, 20.0, 30.0, within);
    space.restore(snapshot);
    assert_band_matches(&space, 20.0, 30.0, within);
    space.add_open_float(exclusion(250.0, 0.0, 40.0, 25.0, FloatBandSide::Right), 0.0);
    assert_band_matches(&space, 5.0, 10.0, within);
    space.move_open_floats(15.0);
    assert_band_matches(&space, 5.0, 10.0, within);
    space.settle(15.0);
    assert_band_matches(&space, 5.0, 10.0, within);
    space.toggle_mirror(300.0);
    assert_band_matches(&space, 5.0, 10.0, within);
    assert_band_matches(&space, 45.0, 20.0, within);
}

#[test]
fn cached_band_is_exact_for_many_floats_and_lines() {
    let mut space = ExclusionSpace::new();
    for index in 0..500 {
        let side = [FloatBandSide::Left, FloatBandSide::Right][index % 2];
        let block = (index % 37) as f32 * 2.5;
        let block_size = 8.0 + (index % 11) as f32 * 3.0;
        let inline = if index % 2 == 0 {
            0.0
        } else {
            240.0 - (index % 5) as f32
        };
        let inline_size = 30.0 + (index % 9) as f32 * 2.0;
        space.add_float(exclusion(inline, block, inline_size, block_size, side));
    }
    let within = (0.0, 300.0);
    for line in 0..2000 {
        let offset = line as f32 * 1.25;
        let height = if line % 13 == 0 {
            0.0
        } else {
            1.0 + (line % 7) as f32
        };
        assert_band_matches(&space, offset, height, within);
    }
}

#[test]
fn cached_band_matches_uncached_for_nan_and_infinity() {
    let (left, right) = (FloatBandSide::Left, FloatBandSide::Right);
    let mut space = ExclusionSpace::new();
    space.add_float(exclusion(0.0, f32::NAN, 40.0, 30.0, left));
    space.add_float(exclusion(10.0, 5.0, 40.0, f32::NAN, right));
    space.add_float(exclusion(f32::NAN, 8.0, 40.0, 30.0, left));
    space.add_float(exclusion(200.0, f32::INFINITY, 40.0, 30.0, right));
    space.add_float(exclusion(0.0, f32::NEG_INFINITY, 40.0, f32::INFINITY, left));
    space.add_float(exclusion(50.0, 0.0, 30.0, 40.0, left));
    space.add_float(exclusion(250.0, 0.0, 30.0, 40.0, right));
    let offsets = [0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let heights = [0.0, 10.0, f32::NAN, f32::INFINITY];
    let bands = [(0.0, 300.0), (-10.0, 310.0), (50.0, 20.0)];
    for &offset in &offsets {
        for &height in &heights {
            for within in bands {
                assert_band_matches(&space, offset, height, within);
            }
        }
    }
    let infinite = (f32::NEG_INFINITY, f32::INFINITY);
    assert_band_matches(&space, 10.0, 20.0, infinite);
    for step in 0..40 {
        assert_band_matches(&space, step as f32 * 0.5, 4.0, (0.0, 300.0));
    }
}

#[test]
fn constraint_space_fits_the_hot_size_bound_without_rare_storage() {
    // 20 bytes of the bound are the inline fields that flex, table and root spaces set.
    assert!(std::mem::size_of::<ConstraintSpace>() <= 144);
    let space = ConstraintSpace::default();
    assert!(space.rare.is_none());
    assert!(space.rare_fields().is_default());
    assert!(viewport(800.0, 600.0).rare.is_none());
}

#[test]
fn rare_constraints_keep_hash_and_equality_and_isolate_clones() {
    let base = viewport(800.0, 600.0);
    let mut left = base.clone();
    left.set_trim_start(true);
    let mut right = base.clone();
    right.set_trim_start(true);
    assert_eq!(left, right);
    assert_eq!(left.shared_hash(true), right.shared_hash(true));
    assert_eq!(left.cache_key(7), right.cache_key(7));
    assert_eq!(left.constraint_hash(), right.constraint_hash());

    let mut other = left.clone();
    assert!(Rc::ptr_eq(
        left.rare.as_ref().unwrap(),
        other.rare.as_ref().unwrap()
    ));
    other.set_trim_end(true);
    assert!(!left.trim_end);
    assert!(other.trim_end);
    assert!(!Rc::ptr_eq(
        left.rare.as_ref().unwrap(),
        other.rare.as_ref().unwrap()
    ));
    assert_ne!(left, other);
    assert_ne!(left.shared_hash(true), other.shared_hash(true));

    assert_ne!(base, left);
    assert_ne!(base.shared_hash(true), left.shared_hash(true));
    assert_ne!(base.cache_key(0), left.cache_key(0));
    left.set_trim_start(false);
    assert!(left.rare.is_none());
    assert_eq!(left, base);
    assert_eq!(left.shared_hash(true), base.shared_hash(true));
    assert_eq!(left.cache_key(0), base.cache_key(0));
}

#[test]
fn setting_a_default_rare_value_keeps_no_storage() {
    let mut space = viewport(800.0, 600.0);
    space.set_trim_start(false);
    space.set_annotation_space(0.0);
    space.set_fragmentainer_offset(0.0);
    assert!(space.rare.is_none());
    space.set_fragmentainer_offset(25.0);
    assert!(space.rare.is_none());
    assert_eq!(space.fragmentainer_offset, 25.0);
}

#[test]
fn rare_part_holding_only_defaults_matches_no_rare_part() {
    let base = viewport(800.0, 600.0);
    let mut with_defaults = base.clone();
    with_defaults.rare = Some(Rc::new(super::ConstraintSpaceRare::DEFAULT));
    assert_eq!(base, with_defaults);
    assert_eq!(base.shared_hash(true), with_defaults.shared_hash(true));
    assert_eq!(base.constraint_hash(), with_defaults.constraint_hash());
    assert_eq!(base.cache_key(9), with_defaults.cache_key(9));
    assert_eq!(
        base.layout_cache_hash(OuterHeights::All),
        with_defaults.layout_cache_hash(OuterHeights::All)
    );
}
