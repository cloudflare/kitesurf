use super::{paginate_fragment_tree, FragmentationPlan};
use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{FragmentInit, FragmentPayload, FragmentTree, LineBox};
use crate::geometry::PhysicalRect;
use crate::style_extract::{BoxStyle, BreakValue};
use crate::{BoxId, FragmentId};

fn breaks(before: BreakValue, after: BreakValue, inside: BreakValue) -> BoxStyle {
    BoxStyle::default().with_rare_field(|rare| {
        rare.break_before = before;
        rare.break_after = after;
        rare.break_inside = inside;
    })
}

fn fragment(box_id: BoxId, y: f32, h: f32) -> FragmentInit {
    let border_rect = PhysicalRect {
        width: 200.0,
        y,
        height: h,
        ..PhysicalRect::default()
    };
    FragmentInit::new(box_id, None, border_rect)
}

struct Doc(BoxTree, FragmentTree, (BoxId, FragmentId));

impl Doc {
    fn new(root_h: f32) -> Self {
        let mut boxes = BoxTree::new();
        let root_box = boxes.alloc_box_with_style(BoxKind::Block, None, BoxStyle::default());
        boxes.set_root(root_box);
        let mut fragments = FragmentTree::new();
        let root_fragment = fragments.alloc_fragment(fragment(root_box, 0.0, root_h));
        fragments.set_root(root_fragment);
        Self(boxes, fragments, (root_box, root_fragment))
    }

    fn add_under(
        &mut self,
        parent: (BoxId, FragmentId),
        kind: BoxKind,
        style: BoxStyle,
        y: f32,
        h: f32,
    ) -> (BoxId, FragmentId) {
        let (parent_box, parent_fragment) = parent;
        let box_id = self.0.alloc_box_with_style(kind, None, style);
        self.0.append_child(parent_box, box_id);
        let fragment_id = self.1.alloc_fragment(fragment(box_id, y, h));
        self.1.append_child(parent_fragment, fragment_id);
        (box_id, fragment_id)
    }
}

fn assert_pages(plan: &FragmentationPlan, expected: &[(f32, f32)]) {
    assert_eq!(plan.pages.len(), expected.len());
    for (index, &(start, end)) in expected.iter().enumerate() {
        let page = &plan.pages[index];
        assert_eq!(page.page_index, index as u32);
        assert!((page.y_start - start).abs() < 1e-4);
        assert!((page.y_end - end).abs() < 1e-4);
    }
}

#[test]
fn paginates_uniform_blocks_across_multiple_pages() {
    let mut doc = Doc::new(300.0);
    for index in 0..3 {
        let y = index as f32 * 100.0;
        doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), y, 100.0);
    }
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert!((plan.page_height - 100.0).abs() < 1e-4);
    assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0)]);
}

#[test]
fn forced_breaks_split_pages_cleanly() {
    let mut doc = Doc::new(300.0);
    let auto = BreakValue::Auto;
    let after = breaks(auto, BreakValue::Always, auto);
    let before = breaks(BreakValue::Page, auto, auto);
    doc.add_under(doc.2, BoxKind::Block, after, 0.0, 100.0);
    doc.add_under(doc.2, BoxKind::Block, before.clone(), 100.0, 100.0);
    doc.add_under(doc.2, BoxKind::Block, before, 200.0, 100.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 1000.0);
    assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0)]);
}

#[test]
fn break_inside_avoid_moves_card_to_next_page() {
    let mut doc = Doc::new(250.0);
    let auto = BreakValue::Auto;
    let card = breaks(auto, auto, BreakValue::Avoid);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 80.0);
    doc.add_under(doc.2, BoxKind::Block, card, 80.0, 100.0);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 180.0, 70.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 120.0);
    assert_pages(&plan, &[(0.0, 80.0), (80.0, 200.0), (200.0, 250.0)]);
}

#[test]
fn oversized_monolithic_block_makes_forward_progress() {
    let mut doc = Doc::new(350.0);
    let auto = BreakValue::Auto;
    let block = breaks(auto, auto, BreakValue::Avoid);
    doc.add_under(doc.2, BoxKind::Block, block, 0.0, 350.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert_pages(
        &plan,
        &[(0.0, 100.0), (100.0, 200.0), (200.0, 300.0), (300.0, 350.0)],
    );
}

#[test]
fn tall_avoid_block_moves_to_the_next_page_then_slices() {
    let mut doc = Doc::new(300.0);
    let auto = BreakValue::Auto;
    let block = breaks(auto, auto, BreakValue::Avoid);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 50.0);
    doc.add_under(doc.2, BoxKind::Block, block, 50.0, 250.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert_pages(
        &plan,
        &[(0.0, 50.0), (50.0, 150.0), (150.0, 250.0), (250.0, 300.0)],
    );
}

#[test]
fn inline_block_moves_to_the_next_page_instead_of_slicing() {
    let mut doc = Doc::new(200.0);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 80.0);
    doc.add_under(doc.2, BoxKind::InlineBlock, BoxStyle::default(), 80.0, 40.0);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 120.0, 80.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert_pages(&plan, &[(0.0, 80.0), (80.0, 180.0), (180.0, 200.0)]);
}

#[test]
fn orphans_moves_a_block_to_the_next_page() {
    let mut doc = Doc::new(200.0);
    let style = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.orphans = 2;
    });
    let (root_box, root_fragment) = doc.2;
    let block_box = doc.0.alloc_box_with_style(BoxKind::Block, None, style);
    doc.0.append_child(root_box, block_box);
    let lines: Vec<LineBox> = (0..4)
        .map(|index| LineBox {
            rect: PhysicalRect {
                width: 200.0,
                y: index as f32 * 20.0,
                height: 20.0,
                ..PhysicalRect::default()
            },
            ..LineBox::default()
        })
        .collect();
    let (start, len) = doc.1.push_lines(lines);
    let init = FragmentInit::new(
        block_box,
        None,
        PhysicalRect {
            width: 200.0,
            y: 80.0,
            height: 80.0,
            ..PhysicalRect::default()
        },
    )
    .payload(FragmentPayload::LineRange { start, len });
    let block_frag = doc.1.alloc_fragment(init);
    doc.1.append_child(root_fragment, block_frag);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert_pages(&plan, &[(0.0, 80.0), (80.0, 180.0), (180.0, 200.0)]);
}

#[test]
fn nested_break_inside_avoid_uses_absolute_y() {
    let mut doc = Doc::new(300.0);
    let auto = BreakValue::Auto;
    let outer = doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 80.0, 140.0);
    let card = breaks(auto, auto, BreakValue::Avoid);
    doc.add_under(outer, BoxKind::Block, card, 10.0, 100.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 120.0);
    assert_pages(&plan, &[(0.0, 90.0), (90.0, 210.0), (210.0, 300.0)]);
}

#[test]
fn table_repeats_header_and_footer_across_pages() {
    let mut doc = Doc::new(200.0);
    let table = doc.add_under(doc.2, BoxKind::Table, BoxStyle::default(), 0.0, 200.0);
    let header = BoxKind::TableHeaderGroup;
    let (_, header_id) = doc.add_under(table, header, BoxStyle::default(), 0.0, 50.0);
    doc.add_under(table, BoxKind::TableRow, BoxStyle::default(), 50.0, 130.0);
    let footer = BoxKind::TableFooterGroup;
    let (_, footer_id) = doc.add_under(table, footer, BoxStyle::default(), 180.0, 20.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 100.0);
    assert_pages(&plan, &[(0.0, 100.0), (100.0, 200.0)]);
    assert!(plan.pages[0].repeated_headers.is_empty());
    assert_eq!(plan.pages[1].repeated_headers, vec![header_id]);
    assert!(plan.pages[1].repeated_footers.contains(&footer_id));
}

#[test]
fn invalid_page_height_and_empty_tree_are_safe() {
    let doc = Doc::new(100.0);
    let zero = paginate_fragment_tree(&doc.0, &doc.1, 0.0);
    assert_eq!(zero.pages.len(), 1);
    assert!(zero.pages[0].y_start.abs() < 1e-4 && zero.pages[0].y_end.abs() < 1e-4);
    assert_eq!(paginate_fragment_tree(&doc.0, &doc.1, -10.0).pages.len(), 1);
    let empty = paginate_fragment_tree(&BoxTree::new(), &FragmentTree::new(), 100.0);
    assert!(empty.pages.is_empty());
}

#[test]
fn nested_row_flex_propagates_item_breaks_without_border_slivers() {
    let mut doc = Doc::new(260.0);
    let auto = BreakValue::Auto;
    let before = breaks(BreakValue::Page, auto, auto);
    let after = breaks(auto, BreakValue::Page, auto);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 0.0, 20.0);
    let outer = doc.add_under(doc.2, BoxKind::Flex, BoxStyle::default(), 20.0, 220.0);
    let nested_a = doc.add_under(outer, BoxKind::Flex, BoxStyle::default(), 10.0, 100.0);
    doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
    doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
    doc.add_under(nested_a, BoxKind::Block, after, 50.0, 46.0);
    doc.add_under(nested_a, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
    let nested_b = doc.add_under(outer, BoxKind::Flex, BoxStyle::default(), 110.0, 100.0);
    doc.add_under(nested_b, BoxKind::Block, before, 4.0, 46.0);
    doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 4.0, 46.0);
    doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
    doc.add_under(nested_b, BoxKind::Block, BoxStyle::default(), 50.0, 46.0);
    doc.add_under(doc.2, BoxKind::Block, BoxStyle::default(), 240.0, 20.0);
    let plan = paginate_fragment_tree(&doc.0, &doc.1, 500.0);
    assert_pages(&plan, &[(0.0, 130.0), (130.0, 260.0)]);
}
