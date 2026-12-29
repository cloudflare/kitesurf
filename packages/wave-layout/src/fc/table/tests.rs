use super::*;
use crate::box_tree::BoxNode;
use crate::style_extract::OverflowMode;
use super::cell_copy::{copy_cell_subtree, MAX_COPY_DEPTH};
use super::model::OccGrid;
use super::structure::collect_structure;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::{rect, LayoutCtx};
use crate::FragmentId;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect};
use crate::style_extract::{
    BorderCollapse, BoxSizing, BoxStyle, CaptionSide, DisplayMode, LengthPctAuto, PositionKind,
    TableLayoutMode, VerticalAlign,
};
use crate::BoxId;
#[test]
fn occ_grid_refuses_overflowing_allocation() {
    let mut occ = OccGrid::default();
    assert!(!occ.ensure_rows(usize::MAX, 2));
    assert!(occ.cells.is_empty());
    assert!(occ.ensure_rows(1_000, 1_000));
    assert_eq!(occ.cells.len(), 1_000_000);
}
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
use crate::geometry::WritingMode;
use crate::style_extract::LengthPct;
use wave_text::TextContext;
fn space() -> ConstraintSpace {
    ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    )
}
fn add(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
    let id = tree.alloc_box_with_style(kind, None, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id);
    }
    id
}
fn row(tree: &mut BoxTree, parent: BoxId, style: BoxStyle) -> BoxId {
    add(tree, Some(parent), BoxKind::TableRow, style)
}
fn cell(tree: &mut BoxTree, parent: BoxId, style: BoxStyle, cs: u16, rs: u16) -> BoxId {
    let sid = tree.push_style(style);
    let mid = tree.push_meta(crate::box_tree::BoxMetadata {
        col_span: cs,
        row_span: rs,
        ..Default::default()
    });
    let id = tree.alloc_box_with_extra(BoxNode::new(BoxKind::TableCell, None, sid), mid);
    tree.append_child(parent, id);
    id
}
fn px(w: f32, h: f32) -> BoxStyle {
    BoxStyle {
        width: LengthPctAuto::Px(w),
        height: LengthPctAuto::Px(h),
        ..BoxStyle::default()
    }
}
fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
    let sid = tree.push_style(style);
    let id = tree.alloc_synthetic_text(value.into(), sid);
    tree.append_child(parent, id);
}
fn layout_banded(boxes: &BoxTree, table: BoxId, band: (f32, f32)) -> (FragmentTree, FragmentId) {
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut space = space();
    space.keep_inline_band = band;
    let root = {
        let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
        layout_table(&mut ctx, table, &space)
    };
    (fragments, root)
}
fn layout(boxes: &BoxTree, table: BoxId) -> (FragmentTree, FragmentId) {
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let space = space();
    let root = {
        let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
        layout_table(&mut ctx, table, &space)
    };
    (fragments, root)
}
fn find(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> &Fragment {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let frag = frags.get(id).expect("fragment");
        if frag.box_id == box_id {
            return frag;
        }
        stack.extend(frags.children(id));
    }
    panic!("missing fragment");
}
fn find_id(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> FragmentId {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let frag = frags.get(id).expect("fragment");
        if frag.box_id == box_id {
            return id;
        }
        stack.extend(frags.children(id));
    }
    panic!("missing fragment");
}
fn abs_rect(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> PhysicalRect {
    let mut stack = vec![(root, 0.0f32, 0.0f32)];
    while let Some((id, ox, oy)) = stack.pop() {
        let frag = frags.get(id).expect("fragment");
        let (x, y) = (ox + frag.border_rect.x, oy + frag.border_rect.y);
        if frag.box_id == box_id {
            return rect(x, y, frag.border_rect.width, frag.border_rect.height);
        }
        for child in frags.children(id) {
            stack.push((child, x, y));
        }
    }
    panic!("missing fragment");
}
fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
}
fn rect_is(a: PhysicalRect, e: (f32, f32, f32, f32)) {
    close(a.x, e.0);
    close(a.y, e.1);
    close(a.width, e.2);
    close(a.height, e.3);
}
#[test]
fn separate_2x2_border_spacing_positions_cells() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(95.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.border_spacing = (5.0, 7.0);
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let (r0, r1) = (
        row(&mut tree, table, BoxStyle::default()),
        row(&mut tree, table, BoxStyle::default()),
    );
    let (c00, c01) = (
        cell(&mut tree, r0, px(40.0, 20.0), 1, 1),
        cell(&mut tree, r0, px(40.0, 20.0), 1, 1),
    );
    let (c10, c11) = (
        cell(&mut tree, r1, px(40.0, 20.0), 1, 1),
        cell(&mut tree, r1, px(40.0, 20.0), 1, 1),
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 61.0);
    rect_is(abs_rect(&frags, root, c00), (5.0, 7.0, 40.0, 20.0));
    rect_is(abs_rect(&frags, root, c01), (50.0, 7.0, 40.0, 20.0));
    rect_is(abs_rect(&frags, root, c10), (5.0, 34.0, 40.0, 20.0));
    rect_is(abs_rect(&frags, root, c11), (50.0, 34.0, 40.0, 20.0));
}
#[test]
fn tall_table_evicts_far_below_glyphs() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(300.0),
        ..BoxStyle::default()
    };
    let table = add(&mut tree, None, BoxKind::Table, style);
    let mut cells = Vec::new();
    for _ in 0..10 {
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(300.0, 500.0), 1, 1);
        text(
            &mut tree,
            c,
            "hello world",
            BoxStyle {
                font_size: 16.0,
                ..BoxStyle::default()
            },
        );
        cells.push(c);
    }
    let (frags, root) = layout_banded(&tree, table, (-1600.0, 2400.0));
    close(abs_rect(&frags, root, cells[0]).y, 0.0);
    close(abs_rect(&frags, root, cells[9]).y, 4500.0);
    assert!(matches!(
        find(&frags, root, cells[0]).payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        find(&frags, root, cells[9]).payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(!frags.glyphs().is_empty());
}
#[test]
fn fixed_percentage_auto_and_padding_floor() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(300.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.table_layout = TableLayoutMode::Fixed;
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let r = row(&mut tree, table, BoxStyle::default());
    let pct = BoxStyle {
        width: LengthPctAuto::Percent(0.5),
        height: LengthPctAuto::Px(10.0),
        ..BoxStyle::default()
    };
    let pad = [
        LengthPct::Px(0.0),
        LengthPct::Px(20.0),
        LengthPct::Px(0.0),
        LengthPct::Px(20.0),
    ];
    let floor = BoxStyle {
        width: LengthPctAuto::Px(10.0),
        height: LengthPctAuto::Px(10.0),
        box_sizing: BoxSizing::BorderBox,
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.padding = pad;
    });
    let c0 = cell(&mut tree, r, pct, 1, 1);
    let c1 = cell(&mut tree, r, floor, 1, 1);
    let c2 = cell(
        &mut tree,
        r,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, c0).border_rect.width, 150.0);
    close(find(&frags, root, c1).border_rect.width, 40.0);
    close(find(&frags, root, c2).border_rect.width, 110.0);
}
#[test]
fn auto_proportional_spare_colspan_and_rowspan() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(600.0),
        ..BoxStyle::default()
    };
    let table = add(&mut tree, None, BoxKind::Table, style);
    let (r0, r1, r2) = (
        row(&mut tree, table, BoxStyle::default()),
        row(&mut tree, table, BoxStyle::default()),
        row(&mut tree, table, BoxStyle::default()),
    );
    let a = cell(&mut tree, r0, px(500.0, 10.0), 2, 1);
    let b = cell(&mut tree, r1, px(100.0, 80.0), 1, 2);
    let c = cell(&mut tree, r1, px(300.0, 20.0), 1, 1);
    let d = cell(&mut tree, r2, px(0.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 600.0, 10.0));
    rect_is(abs_rect(&frags, root, b), (0.0, 10.0, 150.0, 80.0));
    rect_is(abs_rect(&frags, root, c), (150.0, 10.0, 450.0, 40.0));
    rect_is(abs_rect(&frags, root, d), (150.0, 50.0, 450.0, 40.0));
}
#[test]
fn collapsed_drops_padding_and_resolves_widest_borders() {
    let mut tree = BoxTree::new();
    let pad = [LengthPct::Px(12.0); 4];
    let style = BoxStyle {
        width: LengthPctAuto::Px(100.0),
        border: [2.0, 4.0, 2.0, 5.0],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.border_collapse = BorderCollapse::Collapse;
        rare.padding = pad;
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let row_style = BoxStyle {
        border: [6.0, 0.0, 7.0, 0.0],
        ..BoxStyle::default()
    };
    let r = row(&mut tree, table, row_style);
    let c0 = BoxStyle {
        width: LengthPctAuto::Px(40.0),
        border: [1.0, 8.0, 1.0, 2.0],
        ..BoxStyle::default()
    };
    let c1 = BoxStyle {
        width: LengthPctAuto::Px(40.0),
        border: [1.0, 6.0, 1.0, 3.0],
        ..BoxStyle::default()
    };
    let (a, b) = (cell(&mut tree, r, c0, 1, 1), cell(&mut tree, r, c1, 1, 1));
    let (frags, root) = layout(&tree, table);
    let table_frag = find(&frags, root, table);
    assert_eq!(table_frag.padding(&frags), PhysicalEdges::default());
    let tb = table_frag.border(&frags);
    close(tb.top, 3.0);
    close(tb.right, 3.0);
    close(tb.bottom, 3.5);
    close(tb.left, 2.5);
    let (fa, fb) = (find(&frags, root, a), find(&frags, root, b));
    let (ba, bb) = (fa.border(&frags), fb.border(&frags));
    close(ba.top, 3.0);
    close(ba.right, 4.0);
    close(ba.bottom, 3.5);
    close(ba.left, 2.5);
    close(bb.left, 4.0);
    close(bb.right, 3.0);
}
#[test]
fn cell_vertical_align_middle_and_bottom_shift_content() {
    for (align, expected_y) in [(VerticalAlign::Middle, 20.0), (VerticalAlign::Bottom, 40.0)] {
        let mut tree = BoxTree::new();
        let table = add(
            &mut tree,
            None,
            BoxKind::Table,
            BoxStyle {
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            },
        );
        let r = row(&mut tree, table, BoxStyle::default());
        let tall = cell(&mut tree, r, px(50.0, 60.0), 1, 1);
        let short = cell(
            &mut tree,
            r,
            BoxStyle {
                vertical_align: align,
                ..BoxStyle::default()
            },
            1,
            1,
        );
        let child = add(&mut tree, Some(short), BoxKind::Block, px(50.0, 20.0));
        let _ = tall;
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, child).y, expected_y);
    }
}

#[test]
fn explicit_table_height_distributes_extra_to_rows() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let r0 = row(&mut tree, table, BoxStyle::default());
    let r1 = row(&mut tree, table, BoxStyle::default());
    let c0 = cell(&mut tree, r0, px(100.0, 20.0), 1, 1);
    let c1 = cell(&mut tree, r1, px(100.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 200.0);
    rect_is(abs_rect(&frags, root, c0), (0.0, 0.0, 100.0, 100.0));
    rect_is(abs_rect(&frags, root, c1), (0.0, 100.0, 100.0, 100.0));
}

#[test]
fn col_width_sizes_auto_and_fixed_columns() {
    let mut tree = BoxTree::new();
    let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
    add(
        &mut tree,
        Some(table),
        BoxKind::TableColumn,
        BoxStyle {
            width: LengthPctAuto::Px(120.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c0 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
    let c1 = cell(&mut tree, r, px(50.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, c0).border_rect.width, 120.0);
    close(find(&frags, root, c1).border_rect.width, 50.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.table_layout = TableLayoutMode::Fixed;
        }),
    );
    add(
        &mut tree,
        Some(table),
        BoxKind::TableColumn,
        BoxStyle {
            width: LengthPctAuto::Px(120.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c0 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
    let c1 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, c0).border_rect.width, 120.0);
    close(find(&frags, root, c1).border_rect.width, 180.0);
}

#[test]
fn measure_table_honors_explicit_width() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        },
    );
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let space = space();
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    let sizes = measure_table(&mut ctx, table, &space);
    close(sizes.min_content, 300.0);
    close(sizes.max_content, 300.0);
}

#[test]
fn relative_offset_shifts_table_cell() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Px(5.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Px(7.0),
            ];
        }),
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, c).x, 7.0);
    close(abs_rect(&frags, root, c).y, 5.0);
}

#[test]
fn percent_heights_ignore_indefinite_block_basis() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
    );
    let r = row(
        &mut tree,
        table,
        BoxStyle {
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
    );
    let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut s = space();
    s.pct_block = None;
    let root = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        layout_table(&mut ctx, table, &s)
    };
    close(abs_rect(&fragments, root, table).height, 20.0);
    close(abs_rect(&fragments, root, c).height, 20.0);
}

#[test]
fn captions_sit_outside_the_tables_definite_height() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            height: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let top = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(15.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(200.0, 20.0), 1, 1);
    let bottom = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(25.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.caption_side = CaptionSide::Bottom;
        }),
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 240.0);
    rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 200.0, 15.0));
    rect_is(abs_rect(&frags, root, c), (0.0, 15.0, 200.0, 200.0));
    rect_is(abs_rect(&frags, root, bottom), (0.0, 215.0, 200.0, 25.0));
}

#[test]
fn captions_use_table_border_box_width_and_left() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [LengthPct::Px(10.0); 4];
        }),
    );
    let top = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(15.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(50.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 230.0, 15.0));
    rect_is(abs_rect(&frags, root, c), (15.0, 30.0, 200.0, 20.0));
    close(abs_rect(&frags, root, table).height, 65.0);
}

#[test]
fn row_group_height_distributes_across_rows() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let body = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle {
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r0 = row(&mut tree, body, BoxStyle::default());
    let r1 = row(&mut tree, body, BoxStyle::default());
    let c0 = cell(&mut tree, r0, px(100.0, 20.0), 1, 1);
    let c1 = cell(&mut tree, r1, px(100.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 100.0);
    rect_is(abs_rect(&frags, root, body), (0.0, 0.0, 100.0, 100.0));
    rect_is(abs_rect(&frags, root, c0), (0.0, 0.0, 100.0, 50.0));
    rect_is(abs_rect(&frags, root, c1), (0.0, 50.0, 100.0, 50.0));
}

#[test]
fn fixed_layout_colspan_distributes_width() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.table_layout = TableLayoutMode::Fixed;
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let a = cell(
        &mut tree,
        r,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
        2,
        1,
    );
    let b = cell(
        &mut tree,
        r,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 200.0, 10.0));
    rect_is(abs_rect(&frags, root, b), (200.0, 0.0, 100.0, 10.0));
}

#[test]
fn min_max_width_and_height_clamp_table() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_width = LengthPctAuto::Px(100.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(50.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).width, 100.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_width = LengthPctAuto::Px(150.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(50.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).width, 150.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = LengthPctAuto::Px(100.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 100.0);
    close(abs_rect(&frags, root, c).height, 100.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_height = LengthPctAuto::Px(50.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(100.0, 80.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 80.0);
}

#[test]
fn measure_table_clamps_min_max_width() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_width = LengthPctAuto::Px(30.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(50.0, 10.0), 1, 1);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let s = space();
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    let sizes = measure_table(&mut ctx, table, &s);
    close(sizes.min_content, 0.0);
    close(sizes.max_content, 30.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_width = LengthPctAuto::Px(80.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(50.0, 10.0), 1, 1);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    let sizes = measure_table(&mut ctx, table, &s);
    close(sizes.min_content, 80.0);
    close(sizes.max_content, 80.0);
}

#[test]
fn row_group_and_row_fragments_repeat_across_pages() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let header = add(
        &mut tree,
        Some(table),
        BoxKind::TableHeaderGroup,
        BoxStyle::default(),
    );
    let hr = row(&mut tree, header, BoxStyle::default());
    let hc = cell(&mut tree, hr, px(200.0, 40.0), 1, 1);
    let body = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let br = row(&mut tree, body, BoxStyle::default());
    let bc = cell(&mut tree, br, px(200.0, 200.0), 1, 1);
    let (mut frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, header), (0.0, 0.0, 200.0, 40.0));
    rect_is(abs_rect(&frags, root, hr), (0.0, 0.0, 200.0, 40.0));
    rect_is(abs_rect(&frags, root, hc), (0.0, 0.0, 200.0, 40.0));
    rect_is(abs_rect(&frags, root, body), (0.0, 40.0, 200.0, 200.0));
    rect_is(abs_rect(&frags, root, bc), (0.0, 40.0, 200.0, 200.0));
    let header_id = {
        let mut stack = vec![root];
        let mut found = None;
        while let Some(id) = stack.pop() {
            let f = frags.get(id).expect("fragment");
            if f.box_id == header {
                found = Some(id);
                break;
            }
            stack.extend(frags.children(id));
        }
        found.expect("header fragment")
    };
    frags.set_root(root);
    let plan = crate::fc::fragmentation::paginate_fragment_tree(&tree, &frags, 100.0);
    assert!(plan.pages.len() >= 2);
    assert!(plan
        .pages
        .last()
        .is_some_and(|p| p.repeated_headers.contains(&header_id)));
}

#[test]
fn block_auto_margins_center_table() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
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
    let (frags, root) = layout(&tree, table);
    let margin = find(&frags, root, table).margin(&frags);
    close(margin.left, 300.0);
    close(margin.right, 300.0);
}

#[test]
fn table_explicit_width_clamps_to_min_content() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(50.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let empty = cell(&mut tree, r, px(100.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, table).border_rect.width, 50.0);
    add(&mut tree, Some(empty), BoxKind::Block, px(100.0, 10.0));
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, table).border_rect.width, 100.0);
}

#[test]
fn table_auto_width_includes_caption_min_content() {
    let mut tree = BoxTree::new();
    let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
    let caption = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle::default(),
    );
    add(&mut tree, Some(caption), BoxKind::Block, px(150.0, 10.0));
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(20.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(find(&frags, root, table).border_rect.width, 150.0);
}

#[test]
fn table_percent_height_uses_only_resolved_table_height() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(
        &mut tree,
        table,
        BoxStyle {
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
    );
    let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 20.0);
    close(abs_rect(&frags, root, c).height, 20.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            height: LengthPctAuto::Percent(0.5),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    add(&mut tree, Some(c), BoxKind::Block, px(100.0, 20.0));
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 20.0);
    close(abs_rect(&frags, root, c).height, 20.0);
}

#[test]
fn table_row_span_is_clamped_to_table_end() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.border_spacing = (0.0, 5.0);
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(100.0, 10.0), 1, 5);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, table).height, 20.0);
    close(abs_rect(&frags, root, c).height, 10.0);
}

#[test]
fn table_row_and_group_fragments_carry_style_effects() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let mut rare_style = crate::style_extract::RareBoxStyle::default();
    rare_style.transform = Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]);
    let rare = std::sync::Arc::new(rare_style);
    let group = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.opacity = 0.5;
        }),
    );
    let row_style = BoxStyle {
        rare: Some(rare),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.opacity = 0.5;
    });
    let r = row(&mut tree, group, row_style);
    cell(&mut tree, r, px(100.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    let group_id = find_id(&frags, root, group);
    let row_id = find_id(&frags, root, r);
    assert!(frags.get(group_id).expect("group").is_stacking_context());
    assert!(frags.get(row_id).expect("row").is_stacking_context());
    assert_eq!(
        frags.transform(row_id),
        Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0])
    );
}

#[test]
fn table_row_and_group_percent_transforms_resolve_against_own_rect() {
    let calcs = crate::style_extract::CalcStore::default();
    let _guard = calcs.enter();
    let mut doc =
        wave_dom::Document::from_html("<div style=\"transform: translate(50%, 50%)\"></div>");
    doc.resolve_styles();
    let node = doc
        .query_selector(doc.root(), "div")
        .expect("selector")
        .expect("div");
    let style = doc
        .with_computed_style(node, crate::style_extract::extract_box_style)
        .expect("style");
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let group = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        style.clone(),
    );
    let col = add(&mut tree, Some(table), BoxKind::TableColumn, style.clone());
    let r0 = row(&mut tree, group, style.clone());
    cell(&mut tree, r0, px(200.0, 30.0), 1, 1);
    let r1 = row(&mut tree, group, style.clone());
    cell(&mut tree, r1, px(200.0, 70.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    let group_id = find_id(&frags, root, group);
    let group_rect = frags.get(group_id).expect("group").border_rect;
    let group_transform = frags.transform(group_id).expect("group transform");
    close(group_transform[4], group_rect.width / 2.0);
    close(group_transform[5], group_rect.height / 2.0);
    for (rid, height) in [(r0, 30.0), (r1, 70.0)] {
        let id = find_id(&frags, root, rid);
        let width = frags.get(id).expect("row").border_rect.width;
        let transform = frags.transform(id).expect("row transform");
        close(transform[4], width / 2.0);
        close(transform[5], height / 2.0);
    }
    assert_eq!(frags.transform(find_id(&frags, root, col)), None);
}

#[test]
fn table_columns_ignore_fixed_transforms() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let moved = BoxStyle::default().with_rare_field(|rare| {
        rare.transform = Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]);
    });
    let col = add(&mut tree, Some(table), BoxKind::TableColumn, moved.clone());
    let r = row(&mut tree, table, moved);
    cell(&mut tree, r, px(100.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    assert_eq!(frags.transform(find_id(&frags, root, col)), None);
    assert_eq!(
        frags.transform(find_id(&frags, root, r)),
        Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0])
    );
}

#[test]
fn table_cell_overflow_is_preserved_and_unioned_into_table() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            height: LengthPctAuto::Px(20.0),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    add(&mut tree, Some(c), BoxKind::Block, px(100.0, 80.0));
    let (frags, root) = layout(&tree, table);
    let cell_frag = find(&frags, root, c);
    let cell_ink = cell_frag.ink_overflow(&frags);
    close(cell_ink.x, 0.0);
    close(cell_ink.y, 0.0);
    close(cell_ink.height, 80.0);
    assert!(cell_frag.scroll_overflow(&frags).height >= 80.0);
    assert!(find(&frags, root, table).ink_overflow(&frags).height >= 80.0);
}

#[test]
fn caption_border_box_starts_below_top_caption() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [LengthPct::Px(10.0); 4];
        }),
    );
    let top = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(15.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(50.0, 20.0), 1, 1);
    let bottom = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(25.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.caption_side = CaptionSide::Bottom;
        }),
    );
    let (frags, root) = layout(&tree, table);
    let border = frags.children(root).next().expect("border fragment");
    let border_rect = frags.get(border).expect("border fragment").border_rect;
    close(border_rect.y, 15.0);
    close(border_rect.height, 50.0);
    close(abs_rect(&frags, root, table).height, 90.0);
    close(abs_rect(&frags, root, top).y, 0.0);
    close(abs_rect(&frags, root, bottom).y, 65.0);
}

#[test]
fn table_cell_baseline_and_length_vertical_align() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let pad = [
        LengthPct::Px(30.0),
        LengthPct::Px(0.0),
        LengthPct::Px(0.0),
        LengthPct::Px(0.0),
    ];
    let a = cell(
        &mut tree,
        r,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = pad;
        }),
        1,
        1,
    );
    let b = cell(&mut tree, r, BoxStyle::default(), 1, 1);
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            vertical_align: VerticalAlign::Length(10.0),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    let d = cell(
        &mut tree,
        r,
        BoxStyle {
            vertical_align: VerticalAlign::Percent(0.5),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    let text_style = BoxStyle {
        font_size: 16.0,
        line_height: Some(20.0),
        ..BoxStyle::default()
    };
    text(&mut tree, a, "x", text_style.clone());
    text(&mut tree, b, "x", text_style.clone());
    text(&mut tree, c, "x", text_style.clone());
    text(&mut tree, d, "x", text_style);
    let (frags, root) = layout(&tree, table);
    let line_y = |box_id: BoxId| {
        let frag = find(&frags, root, box_id);
        frags.lines_for(frag).first().expect("line").rect.y
    };
    let (ya, yb, yc, yd) = (line_y(a), line_y(b), line_y(c), line_y(d));
    close(ya, yb);
    assert!(ya > 10.0, "baseline cell line y={ya}");
    close(yc, ya);
    close(yd, ya);
}

#[test]
fn captions_section_order_and_row_relative_inset() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(200.0),
        ..BoxStyle::default()
    };
    let table = add(&mut tree, None, BoxKind::Table, style);
    let footer = add(
        &mut tree,
        Some(table),
        BoxKind::TableFooterGroup,
        BoxStyle::default(),
    );
    let fr = row(&mut tree, footer, BoxStyle::default());
    let fc = cell(&mut tree, fr, px(0.0, 10.0), 1, 1);
    let bottom_style = BoxStyle {
        height: LengthPctAuto::Px(25.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.caption_side = CaptionSide::Bottom;
    });
    let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, bottom_style);
    let body = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let row_style = BoxStyle {
        position: PositionKind::Relative,
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [
            LengthPctAuto::Px(5.0),
            LengthPctAuto::Auto,
            LengthPctAuto::Auto,
            LengthPctAuto::Px(7.0),
        ];
    });
    let br = row(&mut tree, body, row_style);
    let bc = cell(&mut tree, br, px(0.0, 30.0), 1, 1);
    let header = add(
        &mut tree,
        Some(table),
        BoxKind::TableHeaderGroup,
        BoxStyle::default(),
    );
    let hr = row(&mut tree, header, BoxStyle::default());
    let hc = cell(&mut tree, hr, px(0.0, 20.0), 1, 1);
    let top = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(15.0),
            ..BoxStyle::default()
        },
    );
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 200.0, 15.0));
    rect_is(abs_rect(&frags, root, hc), (0.0, 15.0, 200.0, 20.0));
    rect_is(abs_rect(&frags, root, bc), (7.0, 40.0, 200.0, 30.0));
    rect_is(abs_rect(&frags, root, fc), (0.0, 65.0, 200.0, 10.0));
    rect_is(abs_rect(&frags, root, bottom), (0.0, 75.0, 200.0, 25.0));
    let grid_frag = frags.children(root).next().expect("table grid fragment");
    let order: Vec<BoxId> = frags
        .children(grid_frag)
        .filter_map(|id| frags.get(id).map(|f| f.box_id))
        .collect();
    assert_eq!(order, vec![header, body, footer]);
    let grid = frags.get(grid_frag).expect("grid fragment");
    assert_eq!(grid.node_id, None);
    assert_eq!(grid.box_id, table);
    close(grid.border_rect.y, 15.0);
    close(grid.border_rect.height, 60.0);
    let captions: Vec<BoxId> = frags
        .children(root)
        .filter_map(|id| frags.get(id).map(|f| f.box_id))
        .filter(|id| *id == top || *id == bottom)
        .collect();
    assert_eq!(captions, vec![top, bottom]);
    close(abs_rect(&frags, root, table).height, 100.0);
}

fn layout_with_space(
    boxes: &BoxTree,
    table: BoxId,
    space: &ConstraintSpace,
) -> (FragmentTree, FragmentId) {
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let root = {
        let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
        layout_table(&mut ctx, table, space)
    };
    (fragments, root)
}
fn node(index: u32) -> wave_dom::NodeId {
    wave_dom::NodeId::from_index(index).expect("node")
}
fn add_node(
    tree: &mut BoxTree,
    parent: Option<BoxId>,
    kind: BoxKind,
    style: BoxStyle,
    node_id: Option<wave_dom::NodeId>,
) -> BoxId {
    let id = tree.alloc_box_with_style(kind, node_id, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id);
    }
    id
}

#[test]
fn table_cells_ignore_inherited_used_inline_and_used_block() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(200.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c0 = cell(&mut tree, r, px(100.0, 10.0), 1, 1);
    let child = add(
        &mut tree,
        Some(c0),
        BoxKind::Block,
        BoxStyle {
            height: LengthPctAuto::Px(20.0),
            ..BoxStyle::default()
        },
    );
    let mut s = space();
    s.used_inline = Some(400.0);
    s.used_block = Some(400.0);
    let (frags, root) = layout_with_space(&tree, table, &s);
    let rect = find(&frags, root, child).border_rect;
    close(rect.width, 200.0);
    close(rect.height, 20.0);
}

#[test]
fn table_without_captions_is_the_grid_box_directly() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(100.0),
        overflow_x: OverflowMode::Hidden,
        overflow_y: OverflowMode::Hidden,
        border: [5.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let table = add_node(&mut tree, None, BoxKind::Table, style, Some(node(10)));
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(40.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    let frag = frags.get(root).expect("fragment");
    assert_eq!(frag.node_id, Some(node(10)));
    assert_eq!(frag.box_id, table);
    assert!(frag.clips_overflow());
    rect_is(frag.border_rect, (0.0, 0.0, 130.0, 50.0));
    let row_frag = frags.children(root).next().expect("row");
    assert_eq!(frags.get(row_frag).expect("row").box_id, r);
    assert!(frags
        .children(root)
        .all(|id| frags.get(id).map(|f| f.box_id) != Some(table)));
    rect_is(abs_rect(&frags, root, c), (15.0, 15.0, 100.0, 20.0));
}

#[test]
fn captioned_table_splits_grid_child_and_keeps_captions_unclipped() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(100.0),
        overflow_x: OverflowMode::Hidden,
        overflow_y: OverflowMode::Hidden,
        border: [5.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let table = add_node(&mut tree, None, BoxKind::Table, style, Some(node(11)));
    let top = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(15.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(&mut tree, r, px(40.0, 20.0), 1, 1);
    let bottom = add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(25.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.caption_side = CaptionSide::Bottom;
        }),
    );
    let (frags, root) = layout(&tree, table);
    let table_frag = frags.get(root).expect("table");
    assert_eq!(table_frag.node_id, Some(node(11)));
    assert!(!table_frag.clips_overflow());
    rect_is(table_frag.border_rect, (0.0, 0.0, 130.0, 90.0));
    let grid_id = frags.children(root).next().expect("grid");
    let grid = frags.get(grid_id).expect("grid");
    assert_eq!(grid.box_id, table);
    assert_eq!(grid.node_id, None);
    assert!(grid.clips_overflow());
    rect_is(grid.border_rect, (0.0, 15.0, 130.0, 50.0));
    let row_id = frags.children(grid_id).next().expect("row");
    assert_eq!(frags.get(row_id).expect("row").box_id, r);
    rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 130.0, 15.0));
    rect_is(abs_rect(&frags, root, bottom), (0.0, 65.0, 130.0, 25.0));
    rect_is(abs_rect(&frags, root, c), (15.0, 30.0, 100.0, 20.0));
    let direct: Vec<BoxId> = frags
        .children(root)
        .filter_map(|id| frags.get(id).map(|f| f.box_id))
        .collect();
    assert_eq!(direct, vec![table, top, bottom]);
}

#[test]
fn table_paint_contain_sets_clips_overflow() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(100.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| rare.clips_paint_contain = true);
    let table = add(&mut tree, None, BoxKind::Table, style);
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(40.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    assert!(frags.get(root).expect("table").clips_overflow());

    let mut tree = BoxTree::new();
    let style = BoxStyle {
        width: LengthPctAuto::Px(100.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| rare.clips_paint_contain = true);
    let table = add(&mut tree, None, BoxKind::Table, style);
    add(
        &mut tree,
        Some(table),
        BoxKind::TableCaption,
        BoxStyle {
            height: LengthPctAuto::Px(10.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, px(40.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    assert!(!frags.get(root).expect("table").clips_overflow());
    let grid = frags.children(root).next().expect("grid");
    assert!(frags.get(grid).expect("grid").clips_overflow());
}

#[test]
fn row_and_group_fragments_carry_positioned_and_visibility_flags() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, {
        let mut __style = BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        };
        __style.set_visibility_hidden(true);
        __style.set_pointer_events_none(true);
        __style
    });
    let r = row(&mut tree, group, {
        let mut __style = BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        };
        __style.set_visibility_hidden(true);
        __style.set_pointer_events_none(true);
        __style
    });
    cell(&mut tree, r, px(40.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    let group_frag = find(&frags, root, group);
    assert!(group_frag.is_positioned());
    assert!(group_frag.visibility_hidden());
    assert!(group_frag.pointer_events_none());
    let row_frag = find(&frags, root, r);
    assert!(row_frag.is_positioned());
    assert!(row_frag.visibility_hidden());
    assert!(row_frag.pointer_events_none());
}

#[test]
fn direct_row_rowspan_cannot_cross_into_row_group() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let direct = row(&mut tree, table, BoxStyle::default());
    let spanning = cell(&mut tree, direct, px(40.0, 10.0), 1, 2);
    let body = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let grouped = row(&mut tree, body, BoxStyle::default());
    let body_cell = cell(&mut tree, grouped, px(40.0, 20.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, spanning).height, 10.0);
    close(abs_rect(&frags, root, body_cell).height, 20.0);
    close(abs_rect(&frags, root, table).height, 30.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r0 = row(&mut tree, table, BoxStyle::default());
    let spanning = cell(&mut tree, r0, px(40.0, 30.0), 1, 2);
    let r1 = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r1, px(40.0, 10.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, spanning).height, 30.0);
    close(abs_rect(&frags, root, table).height, 30.0);
}

#[test]
fn empty_sibling_cell_does_not_shift_baseline_text_cell() {
    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(300.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.table_layout = TableLayoutMode::Fixed;
        }),
    );
    let r = row(&mut tree, table, BoxStyle::default());
    cell(&mut tree, r, BoxStyle::default(), 1, 1);
    let mid = cell(
        &mut tree,
        r,
        BoxStyle {
            width: LengthPctAuto::Px(80.0),
            ..BoxStyle::default()
        },
        1,
        1,
    );
    cell(&mut tree, r, BoxStyle::default(), 1, 1);
    text(
        &mut tree,
        mid,
        "A01",
        BoxStyle {
            font_size: 20.0,
            line_height: Some(24.0),
            ..BoxStyle::default()
        },
    );
    let (frags, root) = layout(&tree, table);
    let mid_frag = find(&frags, root, mid);
    let line = frags.lines_for(mid_frag).first().expect("line");
    close(line.rect.y, 0.0);
    close(mid_frag.border_rect.height, 24.0);
}

#[test]
fn empty_inline_table_synthesizes_bottom_margin_baseline() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        display: DisplayMode::InlineTable,
        width: LengthPctAuto::Px(50.0),
        height: LengthPctAuto::Px(50.0),
        border: [25.0, 25.0, 25.0, 25.0],
        box_sizing: BoxSizing::ContentBox,
        ..BoxStyle::default()
    };
    let table = add(&mut tree, None, BoxKind::Table, style);
    let (frags, root) = layout(&tree, table);
    let frag = find(&frags, root, table);
    close(frag.border_rect.width, 100.0);
    close(frag.border_rect.height, 100.0);
    close(frag.first_baseline().expect("baseline"), 100.0);
}

fn find_box_by_node(boxes: &BoxTree, node: wave_dom::NodeId) -> BoxId {
    let root = boxes.root().expect("box root");
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if boxes.get(id).is_some_and(|n| n.node_id == Some(node)) {
            return id;
        }
        stack.extend(boxes.children(id));
    }
    panic!("missing box for node");
}

fn layout_document_table(
    html: &str,
    selector: &str,
) -> (wave_dom::Document, BoxTree, FragmentTree, FragmentId) {
    let mut doc = wave_dom::Document::from_html(html);
    doc.resolve_styles();
    let boxes = crate::box_builder::build_box_tree(&doc);
    let node = doc
        .query_selector(doc.root(), selector)
        .expect("selector")
        .expect("table");
    let table = find_box_by_node(&boxes, node);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let space = space();
    let root = {
        let mut ctx = LayoutCtx::new(Some(&doc), &boxes, &mut text, &mut fragments, &mut cache);
        layout_table(&mut ctx, table, &space)
    };
    (doc, boxes, fragments, root)
}

#[test]
fn table_parts_resolve_percent_insets_against_their_parent() {
    let pct_style = |pct: f32| {
        BoxStyle {
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Percent(pct),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
            ];
        })
    };
    let mut tree = BoxTree::new();
    let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..pct_style(1.0)
        },
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, c).y, 0.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..pct_style(0.5)
        },
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, c).y, 0.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, pct_style(0.5));
    let c = cell(&mut tree, r, px(100.0, 100.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, r).y, 0.0);
    close(abs_rect(&frags, root, c).y, 0.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let group = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        pct_style(0.5),
    );
    let r = row(&mut tree, group, BoxStyle::default());
    let c = cell(&mut tree, r, px(100.0, 100.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, group).y, 50.0);
    close(abs_rect(&frags, root, r).y, 50.0);
    close(abs_rect(&frags, root, c).y, 50.0);

    let mut tree = BoxTree::new();
    let table = add(
        &mut tree,
        None,
        BoxKind::Table,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            ..BoxStyle::default()
        },
    );
    let r = row(&mut tree, table, BoxStyle::default());
    let c = cell(
        &mut tree,
        r,
        BoxStyle {
            width: LengthPctAuto::Px(100.0),
            height: LengthPctAuto::Px(100.0),
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Px(50.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
            ];
        }),
        1,
        1,
    );
    let (frags, root) = layout(&tree, table);
    close(abs_rect(&frags, root, c).y, 50.0);
}

#[test]
fn collapsed_row_cells_keep_column_width() {
    let html = "<!DOCTYPE html><style>body{margin:0}table{border-collapse:separate;border-spacing:0}tr{display:table-row}td{display:table-cell;padding:0}</style>\
                    <table id=t><tr id=r1 style='visibility:collapse'><td id=a style='height:50px;width:100px'></td></tr>\
                    <tr id=r2><td id=b style='height:50px;width:20px'></td></tr></table>";
    let (doc, boxes, frags, root) = layout_document_table(html, "#t");
    let node = |id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("node")
    };
    let table = find_box_by_node(&boxes, node("t"));
    let r1 = find_box_by_node(&boxes, node("r1"));
    let a = find_box_by_node(&boxes, node("a"));
    let b = find_box_by_node(&boxes, node("b"));
    close(abs_rect(&frags, root, table).width, 100.0);
    close(abs_rect(&frags, root, r1).height, 0.0);
    rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 100.0, 0.0));
    rect_is(abs_rect(&frags, root, b), (0.0, 0.0, 100.0, 50.0));

    let html = "<!DOCTYPE html><style>body{margin:0}table{border-collapse:separate;border-spacing:0}td{display:table-cell;padding:0}</style>\
                    <table id=t2><col id=c1 style='visibility:collapse;width:100px'><col id=c2 style='width:30px'>\
                    <tr><td id=a2 style='height:50px'></td><td id=b2 style='height:50px'></td></tr></table>";
    let (doc, boxes, frags, root) = layout_document_table(html, "#t2");
    let node = |id: &str| {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("node")
    };
    let a = find_box_by_node(&boxes, node("a2"));
    let b = find_box_by_node(&boxes, node("b2"));
    rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 0.0, 50.0));
    rect_is(abs_rect(&frags, root, b), (0.0, 0.0, 30.0, 50.0));
}

#[test]
fn empty_row_group_sits_at_grid_origin() {
    let mut tree = BoxTree::new();
    let style = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.border_spacing = (10.0, 10.0);
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let empty = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let body = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let r = row(&mut tree, body, BoxStyle::default());
    cell(&mut tree, r, px(100.0, 100.0), 1, 1);
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, empty), (10.0, 0.0, 100.0, 0.0));
    rect_is(abs_rect(&frags, root, body), (10.0, 10.0, 100.0, 100.0));

    let mut tree = BoxTree::new();
    let style = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.border_spacing = (10.0, 10.0);
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let g1 = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let r1 = row(&mut tree, g1, BoxStyle::default());
    cell(&mut tree, r1, px(100.0, 100.0), 1, 1);
    let between = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let g2 = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let r2 = row(&mut tree, g2, BoxStyle::default());
    cell(&mut tree, r2, px(100.0, 100.0), 1, 1);
    let after = add(
        &mut tree,
        Some(table),
        BoxKind::TableRowGroup,
        BoxStyle::default(),
    );
    let (frags, root) = layout(&tree, table);
    rect_is(abs_rect(&frags, root, g1), (10.0, 10.0, 100.0, 100.0));
    rect_is(abs_rect(&frags, root, between), (10.0, 110.0, 100.0, 0.0));
    rect_is(abs_rect(&frags, root, g2), (10.0, 120.0, 100.0, 100.0));
    rect_is(abs_rect(&frags, root, after), (10.0, 220.0, 100.0, 0.0));
}
#[test]
fn collapsed_grid_builds_every_segment() {
    let mut tree = BoxTree::new();
    let style = BoxStyle::default().with_rare_field(|rare| {
        rare.border_collapse = BorderCollapse::Collapse;
    });
    let table = add(&mut tree, None, BoxKind::Table, style);
    let rows = 501;
    for _ in 0..rows {
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(1.0, 1.0), 1000, 1);
    }
    // Automatic layout merges the columns that only a colspan uses, fixed layout keeps them.
    let st = collect_structure(&tree, None, table, true);
    assert_eq!(st.cols, 1000);
    assert_eq!(st.rows.len(), rows);
    assert_eq!(Collapsed::build(&tree, None, table, &st).rows, rows);
}
#[test]
fn copy_cell_subtree_skips_boxes_beyond_the_depth_cap() {
    let mut src = BoxTree::new();
    let mut parent = None;
    let mut root = None;
    for _ in 0..(MAX_COPY_DEPTH + 8) {
        let id = add(&mut src, parent, BoxKind::Block, BoxStyle::default());
        root.get_or_insert(id);
        parent = Some(id);
    }
    let root = root.expect("root box");
    let mut dst = BoxTree::new();
    let mut map = Vec::new();
    let mode = WritingMode::HorizontalTb;
    let copied = copy_cell_subtree(&src, root, &mut dst, mode, mode, &mut map, true, 0)
        .expect("root copied");
    let mut count = 0usize;
    let mut stack = vec![copied];
    while let Some(id) = stack.pop() {
        assert!(dst.get(id).is_some(), "foreign box id in the copy");
        count += 1;
        stack.extend(dst.children(id));
    }
    assert_eq!(count, MAX_COPY_DEPTH);
}
