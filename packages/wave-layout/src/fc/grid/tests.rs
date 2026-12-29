use super::line_names::expand_line_names;
use super::placement::{find_slot, Occupancy, SlotSearch};
use super::*;
use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
use crate::style_extract::{DisplayMode, GridLine, GridLineNameList, LengthPct, NamedGridLine};
use wave_text::TextContext;

fn add_box(t: &mut BoxTree, p: Option<BoxId>, kind: BoxKind, mut s: BoxStyle) -> BoxId {
    if kind == BoxKind::Grid {
        s.display = DisplayMode::Grid;
    }
    let id = t.alloc_box_with_style(kind, None, s);
    if let Some(p) = p {
        t.append_child(p, id);
    }
    id
}
fn grid(t: &mut BoxTree, s: BoxStyle) -> BoxId {
    add_box(t, None, BoxKind::Grid, s)
}
fn child(t: &mut BoxTree, p: BoxId, s: BoxStyle) -> BoxId {
    add_box(t, Some(p), BoxKind::Block, s)
}
fn space(w: f32, h: f32) -> ConstraintSpace {
    ConstraintSpace::for_viewport(w, h, WritingMode::HorizontalTb, Direction::Ltr, false)
}
fn text(t: &mut BoxTree, p: BoxId, value: &str, s: BoxStyle) {
    let sid = t.push_style(s);
    let id = t.alloc_synthetic_text(value.into(), sid);
    t.append_child(p, id);
}
fn banded_space(w: f32, h: f32) -> ConstraintSpace {
    let mut s = space(w, h);
    s.keep_inline_band = (-2.0 * h, 3.0 * h);
    s
}
fn layout(t: &BoxTree, id: BoxId, s: &ConstraintSpace) -> (FragmentTree, FragmentId) {
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let root = {
        let mut ctx = LayoutCtx::new(None, t, &mut text, &mut fragments, &mut cache);
        layout_grid(&mut ctx, id, s)
    };
    (fragments, root)
}
fn find(t: &FragmentTree, root: FragmentId, id: BoxId) -> &Fragment {
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        let f = t.get(i).expect("fragment");
        if f.box_id == id {
            return f;
        }
        stack.extend(t.children(i));
    }
    panic!("missing fragment")
}
fn info(t: &FragmentTree, root: FragmentId) -> &DetailedGridInfo {
    let f = t.get(root).expect("grid fragment");
    let FragmentPayload::Grid(i) = f.payload() else {
        panic!("missing grid payload")
    };
    t.grid_info(i).expect("grid data")
}
fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
}

#[test]
fn fixed_percent_fr_tracks_and_gaps_resolve_together() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            display: DisplayMode::Grid,
            width: LengthPctAuto::Px(400.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = LengthPct::Px(10.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(
                vec![
                    TrackSize::Px(50.0),
                    TrackSize::Percent(0.25),
                    TrackSize::Fr(1.0),
                    TrackSize::Fr(2.0),
                ]
                .into(),
            );
        }),
    );
    child(&mut t, root, BoxStyle::default());
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let g = info(&f, r);
    assert_eq!(g.col_sizes.len(), 4);
    close(g.col_sizes[0], 50.0);
    close(g.col_sizes[1], 100.0);
    close(g.col_sizes[2], 220.0 / 3.0);
    close(g.col_sizes[3], 440.0 / 3.0);
    assert_eq!(g.col_gutter, 10.0);
    close(g.col_positions[1], 60.0);
    close(g.col_positions[2], 170.0);
    close(g.col_positions[3], 253.33333);
}

#[test]
fn explicit_positive_negative_and_span_lines_place_items() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(120.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(40.0); 3].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(20.0)].into());
        }),
    );
    let positive = child(
        &mut t,
        root,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(2), GridLine::Line(3));
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let negative = child(
        &mut t,
        root,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(-1), GridLine::Span(2));
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert_eq!(info(&f, r).col_sizes.len(), 5);
    close(find(&f, r, positive).border_rect.x, 40.0);
    close(find(&f, r, negative).border_rect.x, 120.0);
}

#[test]
fn row_column_and_dense_auto_placement() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
        }),
    );
    for _ in 0..3 {
        child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
    }
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert_eq!(info(&f, r).row_sizes.len(), 2);
    let mut t = BoxTree::new();
    let root = grid(&mut t, {
        let mut __style = BoxStyle {
            height: LengthPctAuto::Px(80.0),
            ..BoxStyle::default()
        };
        __style = __style.with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(40.0); 2].into());
        });
        __style.set_grid_auto_flow_column(true);
        __style
    });
    for _ in 0..3 {
        child(&mut t, root, BoxStyle::default());
    }
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert_eq!(info(&f, r).col_sizes.len(), 2);
    let dense = dense_case(true);
    let sparse = dense_case(false);
    assert_eq!(dense, (0.0, 0.0));
    assert_eq!(sparse, (100.0, 20.0));
}
fn dense_case(dense: bool) -> (f32, f32) {
    let mut t = BoxTree::new();
    let root = grid(&mut t, {
        let mut __style = BoxStyle {
            width: LengthPctAuto::Px(150.0),
            ..BoxStyle::default()
        };
        __style = __style.with_rare_field(|rare| {
            rare.row_gap = LengthPct::Px(10.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 3].into());
        });
        __style.set_grid_auto_flow_dense(dense);
        __style
    });
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(2), GridLine::Line(3));
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Span(2), GridLine::Auto);
        }),
    );
    let last = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let rect = find(&f, r, last).border_rect;
    (rect.x, rect.y)
}

#[test]
fn native_subgrid_adopts_parent_tracks_and_gutter() {
    let mut t = BoxTree::new();
    let parent = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(213.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = LengthPct::Px(13.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns =
                GridTrackList::Tracks(vec![TrackSize::Px(80.0), TrackSize::Px(120.0)].into());
        }),
    );
    let (f, r) = layout(&t, parent, &space(800.0, 600.0));
    let p = info(&f, r).clone();
    let mut cs = space(500.0, 300.0);
    cs.set_subgrid_cols(Some(SubgridTracks {
        track_sizes: p.col_sizes.clone(),
        gutter: p.col_gutter,
    }));
    let sub = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(250.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Subgrid;
        }),
    );
    let (f, r) = layout(&t, sub, &cs);
    let g = info(&f, r);
    assert_eq!(g.col_sizes, p.col_sizes);
    assert_eq!(g.col_gutter, 13.0);
    assert_eq!(g.col_positions, vec![0.0, 93.0]);
}

#[test]
fn tall_grid_evicts_far_below_glyphs() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(400.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(400.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(500.0); 10].into());
        }),
    );
    let ids: Vec<BoxId> = (0..10)
        .map(|_| {
            let item = child(&mut t, root, BoxStyle::default());
            text(
                &mut t,
                item,
                "hello world",
                BoxStyle {
                    font_size: 16.0,
                    ..BoxStyle::default()
                },
            );
            item
        })
        .collect();
    let (f, r) = layout(&t, root, &banded_space(800.0, 800.0));
    close(find(&f, r, ids[0]).border_rect.y, 0.0);
    close(find(&f, r, ids[9]).border_rect.y, 4500.0);
    assert!(matches!(
        find(&f, r, ids[0]).payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        find(&f, r, ids[9]).payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(!f.glyphs().is_empty());
}
#[test]
fn auto_fill_and_auto_fit_expand_and_collapse_tracks() {
    let minmax = || TrackSize::MinMax(Box::new(TrackSize::Px(100.0)), Box::new(TrackSize::Fr(1.0)));
    let mut t = BoxTree::new();
    let fill = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(420.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = LengthPct::Px(10.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::AutoRepeat {
                auto_fit: false,
                before: vec![].into(),
                repeated: vec![TrackSize::Px(100.0)].into(),
                after: vec![].into(),
            };
        }),
    );
    let item = child(&mut t, fill, BoxStyle::default());
    let (f, r) = layout(&t, fill, &space(800.0, 600.0));
    let g = info(&f, r);
    assert_eq!(g.col_sizes.len(), 3);
    close(find(&f, r, item).border_rect.width, 100.0);

    let mut t = BoxTree::new();
    let fit = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(400.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::AutoRepeat {
                auto_fit: true,
                before: vec![].into(),
                repeated: vec![minmax()].into(),
                after: vec![].into(),
            };
        }),
    );
    let item = child(&mut t, fit, BoxStyle::default());
    let (f, r) = layout(&t, fit, &space(800.0, 600.0));
    let g = info(&f, r);
    assert_eq!(g.col_sizes, vec![400.0, 0.0, 0.0, 0.0]);
    close(find(&f, r, item).border_rect.width, 400.0);
}

#[test]
fn justify_content_center_and_align_content_space_between() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            height: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_content = AlignValue::Center;
            rare.align_content = AlignValue::SpaceBetween;
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns =
                GridTrackList::Tracks(vec![TrackSize::Px(50.0), TrackSize::Px(50.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(50.0), TrackSize::Px(50.0)].into());
        }),
    );
    let first = child(
        &mut t,
        root,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(2));
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let second = child(
        &mut t,
        root,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(2), GridLine::Line(3));
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let g = info(&f, r);
    close(g.col_positions[0], 100.0);
    close(find(&f, r, first).border_rect.x, 100.0);
    close(find(&f, r, first).border_rect.y, 0.0);
    close(find(&f, r, second).border_rect.y, 250.0);
}

#[test]
fn stretched_grid_item_gives_child_definite_height() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
        }),
    );
    let item = child(&mut t, root, BoxStyle::default());
    let inner = child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Percent(1.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.height, 200.0);
    close(find(&f, r, inner).border_rect.height, 200.0);
}

#[test]
fn relative_offset_shifts_grid_item() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Px(10.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Px(15.0),
            ];
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.x, 15.0);
    close(find(&f, r, item).border_rect.y, 10.0);
}

fn replaced(t: &mut BoxTree, p: Option<BoxId>, s: BoxStyle, w: f32, h: f32) -> BoxId {
    let sid = t.push_style(s);
    let mid = t.push_meta(crate::box_tree::BoxMetadata {
        natural_width: Some(w),
        natural_height: Some(h),
        ..Default::default()
    });
    let node = crate::box_tree::BoxNode::new(BoxKind::Replaced, None, sid);
    let id = t.alloc_box_with_extra(node, mid);
    if let Some(p) = p {
        t.append_child(p, id);
    }
    id
}

#[test]
fn auto_row_measures_auto_height_item() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(&mut t, root, BoxStyle::default());
    child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(30.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).row_sizes[0], 30.0);
    close(find(&f, r, item).border_rect.height, 30.0);
    close(find(&f, r, root).border_rect.height, 30.0);
}

#[test]
fn percent_height_ignores_indefinite_block_basis() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
    );
    child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(20.0),
            ..BoxStyle::default()
        },
    );
    let mut s = space(800.0, 600.0);
    s.pct_block = None;
    let (f, r) = layout(&t, root, &s);
    close(find(&f, r, root).border_rect.height, 20.0);
}

#[test]
fn content_alignment_controls_auto_track_stretching() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            height: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_content = AlignValue::Center;
            rare.align_content = AlignValue::Center;
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Auto].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            height: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let g = info(&f, r);
    close(g.col_sizes[0], 50.0);
    close(g.row_sizes[0], 50.0);
    close(find(&f, r, item).border_rect.x, 125.0);
    close(find(&f, r, item).border_rect.y, 125.0);

    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            height: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Auto].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto].into());
        }),
    );
    child(&mut t, root, BoxStyle::default());
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let g = info(&f, r);
    close(g.col_sizes[0], 300.0);
    close(g.row_sizes[0], 300.0);
}

#[test]
fn auto_repeat_gap_formula_counts_multiple_tracks() {
    let mut t = BoxTree::new();
    let first = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(480.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = LengthPct::Px(10.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::AutoRepeat {
                auto_fit: false,
                before: vec![TrackSize::Px(50.0)].into(),
                repeated: vec![TrackSize::Px(100.0)].into(),
                after: vec![].into(),
            };
        }),
    );
    let (f, r) = layout(&t, first, &space(800.0, 600.0));
    assert_eq!(info(&f, r).col_sizes.len(), 4);

    let mut t = BoxTree::new();
    let second = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(640.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = LengthPct::Px(10.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::AutoRepeat {
                auto_fit: false,
                before: vec![].into(),
                repeated: vec![TrackSize::Px(100.0), TrackSize::Px(100.0)].into(),
                after: vec![].into(),
            };
        }),
    );
    let (f, r) = layout(&t, second, &space(800.0, 600.0));
    assert_eq!(info(&f, r).col_sizes.len(), 4);
}

#[test]
fn item_alignment_subtracts_fixed_margins() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            height: LengthPctAuto::Px(20.0),
            margin: [
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Px(20.0),
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Px(10.0),
            ],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_self = AlignValue::Center;
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.x, 70.0);
}

#[test]
fn negative_abspos_does_not_shift_grid_items() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
        }),
    );
    let normal = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    child(
        &mut t,
        root,
        BoxStyle {
            position: PositionKind::Absolute,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(-3), GridLine::Span(1));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert_eq!(info(&f, r).col_sizes.len(), 1);
    close(find(&f, r, normal).border_rect.x, 0.0);
}

#[test]
fn replaced_item_keeps_intrinsic_size_by_default() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let img = replaced(&mut t, Some(root), BoxStyle::default(), 40.0, 20.0);
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, img).border_rect.width, 40.0);
    close(find(&f, r, img).border_rect.height, 20.0);
}

#[test]
fn min_max_height_clamp_grid_container() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = LengthPctAuto::Px(200.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(&mut t, root, BoxStyle::default());
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).row_sizes[0], 200.0);
    close(find(&f, r, item).border_rect.height, 200.0);
    close(find(&f, r, root).border_rect.height, 200.0);

    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_height = LengthPctAuto::Px(50.0);
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(40.0), TrackSize::Px(40.0)].into());
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, root).border_rect.height, 50.0);
}

#[test]
fn calc_track_size_resolves_px_and_pct() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(400.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(
                vec![TrackSize::Calc {
                    px: 20.0,
                    pct: 0.25,
                }]
                .into(),
            );
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).col_sizes[0], 120.0);
}

#[test]
fn block_auto_margins_center_grid_container() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            margin: [
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Auto,
            ],
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let margin = find(&f, r, root).margin(&f);
    close(margin.left, 300.0);
    close(margin.right, 300.0);
}

#[test]
fn nested_auto_row_grids_lay_out_in_linear_time() {
    let mut t = BoxTree::new();
    let grid_style = || {
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto].into());
        })
    };
    let root = grid(&mut t, grid_style());
    let mut parent = root;
    for _ in 0..24 {
        parent = add_box(&mut t, Some(parent), BoxKind::Grid, grid_style());
    }
    add_box(
        &mut t,
        Some(parent),
        BoxKind::Block,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let started = std::time::Instant::now();
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert!(
        started.elapsed().as_millis() < 1000,
        "nested grid layout took {:?}",
        started.elapsed()
    );
    assert!(f.get(r).is_some());
    close(find(&f, r, root).border_rect.height, 10.0);
}

#[test]
fn triple_nested_grid_auto_row_height() {
    let mut t = BoxTree::new();
    let grid_style = || {
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto].into());
        })
    };
    let g1 = grid(&mut t, grid_style());
    let g2 = add_box(&mut t, Some(g1), BoxKind::Grid, grid_style());
    let g3 = add_box(&mut t, Some(g2), BoxKind::Grid, grid_style());
    let leaf = add_box(
        &mut t,
        Some(g3),
        BoxKind::Block,
        BoxStyle {
            height: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, g1, &space(800.0, 600.0));
    close(find(&f, r, g1).border_rect.height, 50.0);
    close(find(&f, r, g2).border_rect.height, 50.0);
    close(find(&f, r, g3).border_rect.height, 50.0);
    close(find(&f, r, leaf).border_rect.height, 50.0);
}

#[test]
fn fixed_row_track_stretches_explicit_width_item_to_track_height() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, root).border_rect.height, 100.0);
    close(find(&f, r, item).border_rect.height, 100.0);
}

#[test]
fn fixed_row_track_measures_content_height_for_non_stretch_item() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.align_items = AlignValue::Start;
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(&mut t, root, BoxStyle::default());
    child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(30.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.height, 30.0);
}

#[test]
fn fixed_row_track_auto_block_margin_item_uses_content_height() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            margin: [
                LengthPctAuto::Auto,
                LengthPctAuto::Px(0.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Px(0.0),
            ],
            ..BoxStyle::default()
        },
    );
    child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(30.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.height, 30.0);
}

#[test]
fn grid_paint_contain_sets_clips_overflow() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| rare.clips_paint_contain = true),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert!(f.get(r).expect("fragment").clips_overflow());
}

#[test]
fn calc_row_track_resolves_against_the_content_height_of_an_auto_grid() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Calc { px: 10.0, pct: 0.5 }].into());
        }),
    );
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(40.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).row_sizes[0], 30.0);
    close(find(&f, r, root).border_rect.height, 40.0);
}

#[test]
fn non_stretch_auto_width_item_lays_out_children_at_item_width() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(200.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_self = AlignValue::Start;
        }),
    );
    child(
        &mut t,
        item,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let auto_child = child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, item).border_rect.width, 50.0);
    close(find(&f, r, auto_child).border_rect.width, 50.0);
}

#[test]
fn size_tracks_single_span_items_size_auto_columns() {
    let items = vec![
        Item {
            id: BoxId::from_index(0).expect("box"),
            col: Placement {
                start: None,
                span: 1,
            },
            row: Placement::default(),
            x: 0,
            y: 0,
            contribution: Contribution {
                min_i: 10.0,
                max_i: 10.0,
                min_b: 0.0,
                max_b: 0.0,
                ..Contribution::default()
            },
            skip_cols: false,
            skip_rows: false,
            overflow_line: None,
            inset_i: 0.0,
            extra_b: 0.0,
            frame_b: 0.0,
            frame_i: 0.0,
            inherited_rows: false,
            own_col: None,
            tried: None,
        },
        Item {
            id: BoxId::from_index(0).expect("box"),
            col: Placement {
                start: None,
                span: 1,
            },
            row: Placement::default(),
            x: 1,
            y: 0,
            contribution: Contribution {
                min_i: 10.0,
                max_i: 10.0,
                min_b: 0.0,
                max_b: 0.0,
                ..Contribution::default()
            },
            skip_cols: false,
            skip_rows: false,
            overflow_line: None,
            inset_i: 0.0,
            extra_b: 0.0,
            frame_b: 0.0,
            frame_i: 0.0,
            inherited_rows: false,
            own_col: None,
            tried: None,
        },
    ];
    let tracks = vec![
        Track::new(&TrackSize::Auto, None, 0),
        Track::new(&TrackSize::Auto, None, 1),
    ];
    let sizes = size_tracks(
        tracks,
        ItemSet {
            items: &items,
            extra: &[],
        },
        Axis::Columns,
        0.0,
        Some(200.0),
        false,
        AlignValue::Normal,
    );
    close(sizes[0], 100.0);
    close(sizes[1], 100.0);
}

#[test]
fn grid_item_ink_overflow_stays_border_local() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            height: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0); 2].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
        }),
    );
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    child(
        &mut t,
        item,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            height: LengthPctAuto::Px(20.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let item_ink = find(&f, r, item).ink_overflow(&f);
    assert!((item_ink.x - 0.0).abs() < 1e-3, "ink x={}", item_ink.x);
    assert!(
        (item_ink.width - 200.0).abs() < 1e-3,
        "ink width={}",
        item_ink.width
    );
    let root_ink = find(&f, r, root).ink_overflow(&f);
    assert!(root_ink.width >= 299.0, "root ink width={}", root_ink.width);
}

#[test]
fn row_locked_item_scans_columns_from_zero() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(150.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 3].into());
        }),
    );
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let locked = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(2), GridLine::Line(3));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, locked).border_rect.x, 0.0);
}

#[test]
fn percent_item_height_treats_percent_as_auto_during_track_sizing() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
    );
    child(
        &mut t,
        item,
        BoxStyle {
            height: LengthPctAuto::Px(30.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).row_sizes[0], 30.0);
    close(find(&f, r, item).border_rect.height, 15.0);
}

#[test]
fn percent_row_track_resolves_against_the_content_height_of_an_auto_grid() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Percent(0.5)].into());
        }),
    );
    child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(40.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(info(&f, r).row_sizes[0], 20.0);
    close(find(&f, r, root).border_rect.height, 40.0);
}

#[test]
fn relative_percent_insets_resolve_against_grid_area() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0); 2].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
        }),
    );
    let item = child(
        &mut t,
        root,
        BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Percent(0.1),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Percent(0.1),
            ];
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let rect = find(&f, r, item).border_rect;
    close(rect.x, 10.0);
    close(rect.y, 5.0);
}

#[test]
fn stretch_auto_width_definite_height_item_fills_grid_area() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            display: DisplayMode::Grid,
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
        }),
    );
    let with_text = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    text(&mut t, with_text, "x", BoxStyle::default());
    let empty = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, with_text).border_rect.width, 100.0);
    close(find(&f, r, with_text).border_rect.height, 10.0);
    close(find(&f, r, empty).border_rect.width, 100.0);
    close(find(&f, r, empty).border_rect.height, 10.0);
}

#[test]
fn detailed_grid_info_is_attached_to_fragment() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(35.0)].into());
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    assert!(matches!(
        f.get(r).unwrap().payload(),
        FragmentPayload::Grid(_)
    ));
    assert_eq!(info(&f, r).col_sizes, vec![35.0]);
}

#[test]
fn percentage_margins_resolve_against_grid_area_width() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let pct = child(
        &mut t,
        root,
        BoxStyle {
            margin: [LengthPctAuto::Percent(0.5); 4],
            width: LengthPctAuto::Px(25.0),
            height: LengthPctAuto::Px(25.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let rect = find(&f, r, pct).border_rect;
    close(rect.x, 50.0);
    close(rect.y, 50.0);
    close(find(&f, r, root).border_rect.height, 125.0);

    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let px = child(
        &mut t,
        root,
        BoxStyle {
            margin: [LengthPctAuto::Px(50.0); 4],
            width: LengthPctAuto::Px(25.0),
            height: LengthPctAuto::Px(25.0),
            ..BoxStyle::default()
        },
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    let rect = find(&f, r, px).border_rect;
    close(rect.x, 50.0);
    close(rect.y, 50.0);
    close(find(&f, r, root).border_rect.height, 125.0);

    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns =
                GridTrackList::Tracks(vec![TrackSize::Px(40.0), TrackSize::Px(60.0)].into());
        }),
    );
    let first = child(
        &mut t,
        root,
        BoxStyle {
            margin: [LengthPctAuto::Percent(0.1); 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let second = child(
        &mut t,
        root,
        BoxStyle {
            margin: [LengthPctAuto::Percent(0.1); 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(2), GridLine::Line(3));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, first).border_rect.x, 4.0);
    close(find(&f, r, second).border_rect.x, 46.0);
}

#[test]
fn orthogonal_inline_baselines_share_a_group_edge() {
    fn item_style(mode: WritingMode, width: f32, border_left: f32) -> BoxStyle {
        BoxStyle {
            writing_mode: mode,
            width: LengthPctAuto::Px(width),
            height: LengthPctAuto::Px(30.0),
            border: [0.0, 0.0, 0.0, border_left],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(2));
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(1), GridLine::Line(2));
        })
    }
    let cases: Vec<(Direction, Vec<BoxStyle>, Vec<f32>)> = vec![
        (
            Direction::Ltr,
            vec![
                item_style(WritingMode::VerticalRl, 20.0, 0.0),
                item_style(WritingMode::VerticalRl, 14.0, 0.0),
            ],
            vec![80.0, 80.0],
        ),
        (
            Direction::Rtl,
            vec![
                item_style(WritingMode::VerticalRl, 20.0, 0.0),
                item_style(WritingMode::VerticalRl, 14.0, 0.0),
            ],
            vec![80.0, 80.0],
        ),
        (
            Direction::Ltr,
            vec![item_style(WritingMode::VerticalRl, 20.0, 0.0)],
            vec![80.0],
        ),
        (
            Direction::Ltr,
            vec![
                item_style(WritingMode::VerticalLr, 20.0, 0.0),
                item_style(WritingMode::VerticalLr, 14.0, 0.0),
            ],
            vec![0.0, 0.0],
        ),
        (
            Direction::Rtl,
            vec![
                item_style(WritingMode::VerticalRl, 20.0, 0.0),
                item_style(WritingMode::VerticalLr, 14.0, 0.0),
            ],
            vec![80.0, 0.0],
        ),
        (
            Direction::Ltr,
            vec![
                item_style(WritingMode::VerticalRl, 20.0, 0.0),
                item_style(WritingMode::VerticalRl, 14.0, 4.0),
            ],
            vec![80.0, 80.0],
        ),
        (
            Direction::Ltr,
            vec![
                item_style(WritingMode::HorizontalTb, 20.0, 0.0),
                item_style(WritingMode::HorizontalTb, 14.0, 0.0),
            ],
            vec![0.0, 0.0],
        ),
    ];
    for (case, (direction, styles, expected)) in cases.into_iter().enumerate() {
        let mut t = BoxTree::new();
        let root = grid(
            &mut t,
            BoxStyle {
                direction,
                width: LengthPctAuto::Px(100.0),
                height: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.justify_items = AlignValue::Baseline;
                rare.grid
                    .get_or_insert_with(Default::default)
                    .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(100.0)].into());
                rare.grid.get_or_insert_with(Default::default).template_rows =
                    GridTrackList::Tracks(vec![TrackSize::Px(50.0)].into());
            }),
        );
        let ids: Vec<BoxId> = styles
            .into_iter()
            .map(|style| child(&mut t, root, style))
            .collect();
        let (f, r) = layout(&t, root, &space(800.0, 600.0));
        for (index, (id, x)) in ids.iter().zip(expected).enumerate() {
            let got = find(&f, r, *id).border_rect.x;
            assert!(
                (got - x).abs() < 1e-3,
                "case {case} item {index}: expected {x}, got {got}"
            );
        }
    }
}

#[test]
fn vertical_lr_subgrid_item_joins_parent_row_baseline_group() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.align_items = AlignValue::Baseline;
            rare.justify_items = AlignValue::Start;
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(50.0); 2].into());
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto; 2].into());
        }),
    );
    let _first = child(
        &mut t,
        root,
        BoxStyle {
            height: LengthPctAuto::Px(28.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(2), GridLine::Line(3));
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(1), GridLine::Line(2));
        }),
    );
    let subgrid = add_box(
        &mut t,
        Some(root),
        BoxKind::Grid,
        BoxStyle {
            writing_mode: WritingMode::VerticalLr,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [
                LengthPct::Px(0.0),
                LengthPct::Px(0.0),
                LengthPct::Px(20.0),
                LengthPct::Px(0.0),
            ];
            rare.align_items = AlignValue::Start;
            rare.justify_items = AlignValue::Baseline;
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Subgrid;
            rare.grid.get_or_insert_with(Default::default).template_rows =
                GridTrackList::Tracks(vec![TrackSize::Auto].into());
            rare.grid.get_or_insert_with(Default::default).row_line =
                (GridLine::Line(1), GridLine::Line(3));
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(2), GridLine::Line(3));
        }),
    );
    let second = child(
        &mut t,
        subgrid,
        BoxStyle {
            writing_mode: WritingMode::HorizontalTb,
            height: LengthPctAuto::Px(32.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid.get_or_insert_with(Default::default).column_line =
                (GridLine::Line(2), GridLine::Line(3));
        }),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, second).border_rect.y, 12.0);
}

#[test]
fn subgrid_names_are_owned_by_the_box_tree_and_restored_on_drop() {
    let tree_a = crate::box_tree::BoxTree::new();
    let tree_b = crate::box_tree::BoxTree::new();
    let parent_style = BoxStyle::default();
    let child_style = BoxStyle::default().with_rare_field(|rare| {
        let grid = rare.grid.get_or_insert_with(Default::default);
        grid.template_columns = GridTrackList::Subgrid;
        grid.template_rows = GridTrackList::Subgrid;
    });
    let names = [vec!["a".to_string()], vec!["b".to_string()]];
    let parent = ParentLines {
        style: &parent_style,
        mode: WritingMode::HorizontalTb,
        dir: Direction::Ltr,
        cols: &names,
        rows: &names,
    };
    let lines = Lines {
        col: (0, 1),
        row: (0, 1),
    };
    let id = BoxId::from_index(1).expect("box id");
    let lent = lend_names(tree_a.subgrid_names(), id, &child_style, parent, lines);
    assert!(!tree_a.subgrid_names().borrow().is_empty());
    assert!(tree_b.subgrid_names().borrow().is_empty());
    drop(lent);
    assert!(tree_a.subgrid_names().borrow().is_empty());
}

#[test]
fn auto_repeat_line_names_keep_every_repeated_name() {
    let raw = GridLineNameList {
        auto_repeat: true,
        repeated: vec![(0..10).map(|i| format!("n{i}")).collect()],
        ..GridLineNameList::default()
    };
    let names = expand_line_names(&raw, 1024);
    let total: usize = names.iter().map(Vec::len).sum();
    assert_eq!(total, 10 * 1024);
}

#[test]
fn merge_subgrid_names_keeps_duplicates_for_line_lookup() {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    let inherited = vec![names(&["a"]), names(&["b"]), Vec::new()];
    let own = vec![names(&["a"]), names(&["c"]), names(&["a"])];
    let merged = merge_subgrid_names(inherited, own);
    let named = NamedGridLine {
        name: "a".to_string(),
        line_num: 2,
        is_span: false,
    };
    let line = axis_line(
        GridLine::Auto,
        Some(&named),
        &LineIndex::new(&merged),
        4,
        true,
    );
    assert!(
        matches!(line, AxisLine::Line(2)),
        "duplicate on line 0 counts once"
    );
}

#[test]
fn auto_repeat_keeps_each_line_name_group() {
    let thousand = |prefix: &str| {
        (0..1000)
            .map(|i| format!("{prefix}{i}"))
            .collect::<Vec<String>>()
    };
    let raw = GridLineNameList {
        auto_repeat: true,
        repeated: vec![Vec::new(), thousand("n"), thousand("m")],
        after: vec![thousand("a"), vec!["z".to_string()]],
        ..GridLineNameList::default()
    };
    let names = expand_line_names(&raw, 1);
    assert_eq!(names.len(), 4, "one group per line is kept");
    let total: usize = names.iter().map(Vec::len).sum();
    assert_eq!(total, 3001);
}

#[test]
fn auto_placed_rows_are_not_capped() {
    let mut t = BoxTree::new();
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.grid
                .get_or_insert_with(Default::default)
                .template_columns = GridTrackList::Tracks(vec![TrackSize::Px(10.0)].into());
        }),
    );
    let mut last = root;
    for _ in 0..3000 {
        last = child(
            &mut t,
            root,
            BoxStyle {
                height: LengthPctAuto::Px(10.0),
                ..BoxStyle::default()
            },
        );
    }
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    close(find(&f, r, root).border_rect.height, 30000.0);
    close(find(&f, r, last).border_rect.y, 29990.0);
}

#[test]
fn occupancy_marks_beyond_32_bit_bitmap_size() {
    let mut occ = Occupancy {
        spans: Vec::new(),
        rows: 10_000,
        cols: 27_500_000,
    };
    occ.mark(10_000, 27_500_000, 1, 1);
    let is_free = |at, size| occ.blocked(at, size).next().is_none();
    assert!(!is_free((10_000, 27_500_000), (1, 1)));
    assert!(is_free((10_000, 27_500_001), (1, 1)));
    assert!(is_free((10_000, 27_499_999), (1, 1)));
    assert!(is_free((9_999, 27_500_000), (1, 1)));
    assert!(is_free((10_000, 27_500_000), (1, 0)));
    assert_eq!(occ.rows, 10_001);
    assert_eq!(occ.cols, 27_500_001);
}

#[test]
fn a_slot_search_finds_the_first_free_slot() {
    let mut state = 7_u64;
    let mut next = |below: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) as usize % below
    };
    for _ in 0..20_000 {
        let mut occ = Occupancy {
            spans: Vec::new(),
            rows: 0,
            cols: 0,
        };
        let mut taken = [[false; 40]; 40];
        for _ in 0..next(14) {
            let (r, c, rs, cs) = (next(6), next(6), next(4) + 1, next(4) + 1);
            occ.mark(r, c, rs, cs);
            for row in &mut taken[r..r + rs] {
                row[c..c + cs].fill(true);
            }
        }
        let (rs, cs, column_flow) = (next(4) + 1, next(4) + 1, next(2) == 0);
        let start = (next(6), next(6));
        let minor = next(12) + 1;
        let is_free = |&(r, c): &(usize, usize)| {
            taken[r..r + rs]
                .iter()
                .all(|row| !row[c..c + cs].contains(&true))
        };
        let (fixed_row, fixed_column, expected) = match next(3) {
            0 => {
                let found = (start.1..20).map(|c| (start.0, c)).find(is_free);
                (Some(start.0), None, found)
            }
            1 => {
                let found = (start.0..20).map(|r| (r, start.1)).find(is_free);
                (None, Some(start.1), found)
            }
            _ => {
                let (major, along, span) = if column_flow {
                    (start.1, start.0, rs)
                } else {
                    (start.0, start.1, cs)
                };
                let last = minor.saturating_sub(span);
                let slots = (major..20).flat_map(|line| {
                    let first = if line == major { along.min(last) } else { 0 };
                    (first..=last).map(move |at| (line, at))
                });
                let found = slots
                    .map(|(line, at)| if column_flow { (at, line) } else { (line, at) })
                    .find(is_free);
                (None, None, found)
            }
        };
        let search = SlotSearch {
            fixed_row,
            fixed_column,
            row_span: rs,
            column_span: cs,
            column_flow,
            start,
            origin: (0, 0),
            minor,
        };
        assert_eq!(find_slot(&occ, search), expected);
    }
}

#[test]
fn a_tall_item_is_passed_in_one_step() {
    let mut occ = Occupancy {
        spans: Vec::new(),
        rows: 0,
        cols: 0,
    };
    for index in 0..200 {
        let search = SlotSearch {
            fixed_row: None,
            fixed_column: None,
            row_span: MAX_GRID_LINE,
            column_span: 1,
            column_flow: false,
            start: (0, 0),
            origin: (0, 0),
            minor: 1,
        };
        let slot = find_slot(&occ, search);
        assert_eq!(slot, Some((index * MAX_GRID_LINE, 0)));
        occ.mark(index * MAX_GRID_LINE, 0, MAX_GRID_LINE, 1);
    }
}

#[test]
fn named_line_occurrence_and_named_span_place_items() {
    let mut t = BoxTree::new();
    let named = |line_num: i16, is_span: bool| NamedGridLine {
        name: "a".to_string(),
        line_num,
        is_span,
    };
    let root = grid(
        &mut t,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            let grid = rare.grid.get_or_insert_with(Default::default);
            grid.template_columns = GridTrackList::Tracks(vec![TrackSize::Px(40.0); 5].into());
            grid.template_rows = GridTrackList::Tracks(vec![TrackSize::Px(20.0)].into());
            let mut before = vec![Vec::new(); 6];
            before[0].push("a".to_string());
            before[2].push("a".to_string());
            before[4].push("a".to_string());
            grid.col_names = GridLineNameList {
                before,
                ..GridLineNameList::default()
            };
        }),
    );
    let item = |t: &mut BoxTree,
                start: Option<NamedGridLine>,
                end: Option<NamedGridLine>,
                line: (GridLine, GridLine)| {
        child(
            t,
            root,
            BoxStyle::default().with_rare_field(|rare| {
                let grid = rare.grid.get_or_insert_with(Default::default);
                grid.column_line = line;
                grid.col_start = start;
                grid.col_end = end;
                grid.row_line = (GridLine::Line(1), GridLine::Line(2));
            }),
        )
    };
    let third = item(
        &mut t,
        Some(named(3, false)),
        None,
        (GridLine::Auto, GridLine::Auto),
    );
    let last = item(
        &mut t,
        Some(named(-1, false)),
        None,
        (GridLine::Auto, GridLine::Auto),
    );
    let forward = item(
        &mut t,
        None,
        Some(named(2, true)),
        (GridLine::Line(1), GridLine::Auto),
    );
    let backward = item(
        &mut t,
        Some(named(2, true)),
        Some(named(-1, false)),
        (GridLine::Auto, GridLine::Auto),
    );
    let (f, r) = layout(&t, root, &space(800.0, 600.0));
    for (id, x, width) in [(third, 160.0, 40.0), (last, 160.0, 40.0)] {
        close(find(&f, r, id).border_rect.x, x);
        close(find(&f, r, id).border_rect.width, width);
    }
    for (id, x, width) in [(forward, 0.0, 160.0), (backward, 0.0, 160.0)] {
        close(find(&f, r, id).border_rect.x, x);
        close(find(&f, r, id).border_rect.width, width);
    }
}
