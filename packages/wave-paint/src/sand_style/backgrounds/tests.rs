use super::*;
use crate::sand_style::test_support::{stylo, with_sand};
use crate::style_extract as sx;
use style::properties::ComputedValues;

const BORDER_RECT: PhysicalRect = PhysicalRect {
    x: 10.0,
    y: 20.0,
    width: 200.0,
    height: 100.0,
};
const PADDING_RECT: PhysicalRect = PhysicalRect {
    x: 15.0,
    y: 25.0,
    width: 190.0,
    height: 90.0,
};
const CONTENT_RECT: PhysicalRect = PhysicalRect {
    x: 22.0,
    y: 32.0,
    width: 176.0,
    height: 76.0,
};
const BORDER: PhysicalEdges = PhysicalEdges {
    top: 5.0,
    right: 5.0,
    bottom: 5.0,
    left: 5.0,
};
const PADDING: PhysicalEdges = PhysicalEdges {
    top: 7.0,
    right: 7.0,
    bottom: 7.0,
    left: 7.0,
};
const RADII: [CornerRadius; 4] = [
    CornerRadius::new(12.0, 8.0),
    CornerRadius::new(4.0, 4.0),
    CornerRadius::new(0.0, 0.0),
    CornerRadius::new(6.0, 10.0),
];
const VIEWPORT: PhysicalRect = PhysicalRect {
    x: 0.0,
    y: 0.0,
    width: 320.0,
    height: 240.0,
};

fn push_token(token: &mut String, shape: &mut String, nums: &mut Vec<f32>) {
    if token.is_empty() {
        return;
    }
    match token.parse::<f32>() {
        Ok(number) => {
            nums.push(number);
            shape.push('#');
        }
        Err(_) => shape.push_str(token),
    }
    token.clear();
}

fn debug_parts(value: &impl std::fmt::Debug) -> (String, Vec<f32>) {
    let (mut shape, mut nums, mut token) = (String::new(), Vec::new(), String::new());
    for ch in format!("{value:?}").chars() {
        if ch.is_ascii_digit() || matches!(ch, '.' | '-') {
            token.push(ch);
            continue;
        }
        push_token(&mut token, &mut shape, &mut nums);
        shape.push(ch);
    }
    push_token(&mut token, &mut shape, &mut nums);
    (shape, nums)
}

fn assert_layers(actual: &[BackgroundLayer], expected: &[BackgroundLayer], css: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{css}: {actual:?} != {expected:?}"
    );
    for (a, e) in actual.iter().zip(expected) {
        let (ashape, anums) = debug_parts(a);
        let (eshape, enums) = debug_parts(e);
        assert_eq!(ashape, eshape, "{css}: {a:?} != {e:?}");
        assert_eq!(anums.len(), enums.len(), "{css}: {a:?} != {e:?}");
        for (x, y) in anums.iter().zip(&enums) {
            assert!((x - y).abs() <= 1e-3, "{css}: {a:?} != {e:?}");
        }
    }
}

fn option_slice(layer: &Option<BackgroundLayer>) -> &[BackgroundLayer] {
    match layer {
        Some(layer) => std::slice::from_ref(layer),
        None => &[],
    }
}

fn stylo_all(
    cv: &ComputedValues,
    node: NodeId,
) -> (
    [Vec<BackgroundLayer>; 3],
    [Option<BackgroundLayer>; 2],
    [bool; 5],
) {
    let view = Some(VIEWPORT);
    (
        [
            sx::extract_background_layers(
                cv,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
            ),
            sx::extract_background_layers_with_viewport(
                cv,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
                view,
            ),
            sx::extract_background_clip_text_layers(
                cv,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
                view,
            ),
        ],
        [
            sx::solid_background_layer(
                cv,
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
            ),
            sx::extract_marker_image_layer(cv, node, BORDER_RECT, &sx::current_color(cv), None),
        ],
        [
            sx::has_background(cv),
            sx::has_background_clip_text(cv),
            sx::background_covers_border_box(cv),
            sx::background_attachment_fixed(cv, 0),
            sx::background_attachment_fixed(cv, 1),
        ],
    )
}

fn sand_all(
    pool: &StylePool,
    style: StyleId,
    node: NodeId,
) -> (
    [Vec<BackgroundLayer>; 3],
    [Option<BackgroundLayer>; 2],
    [bool; 5],
) {
    let view = Some(VIEWPORT);
    (
        [
            extract_background_layers(
                pool,
                style,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
            ),
            extract_background_layers_with_viewport(
                pool,
                style,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
                view,
            ),
            extract_background_clip_text_layers(
                pool,
                style,
                Some(node),
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
                None,
                view,
            ),
        ],
        [
            solid_background_layer(
                pool,
                style,
                BORDER_RECT,
                PADDING_RECT,
                CONTENT_RECT,
                RADII,
                BORDER,
                PADDING,
            ),
            extract_marker_image_layer(pool, style, style, node, BORDER_RECT, None),
        ],
        [
            has_background(pool, style),
            has_background_clip_text(pool, style),
            background_covers_border_box(pool, style),
            background_attachment_fixed(pool, style, 0),
            background_attachment_fixed(pool, style, 1),
        ],
    )
}

fn check(css: &str) {
    let (doc, cv) = stylo(css);
    let node = doc.root();
    let (stylo_sets, stylo_opts, stylo_bools) = stylo_all(&cv, node);
    with_sand(css, |pool, style| {
        let (sand_sets, sand_opts, sand_bools) = sand_all(pool, style, node);
        assert_eq!(sand_bools, stylo_bools, "{css}");
        for (a, e) in sand_sets.iter().zip(&stylo_sets) {
            assert_layers(a, e, css);
        }
        for (a, e) in sand_opts.iter().zip(&stylo_opts) {
            assert_layers(option_slice(a), option_slice(e), css);
        }
    });
}

/// Stylo drops `border-area`, which Chrome 159 supports, so this has no Stylo side.
#[test]
fn a_border_area_background_does_not_cover_the_border_box() {
    for (clip, covers) in [("border-area", false), ("border-box", true)] {
        let css = format!("background-color: red; background-clip: {clip}");
        with_sand(&css, |pool, style| {
            assert_eq!(background_covers_border_box(pool, style), covers, "{css}");
        });
    }
}

#[test]
fn sand_backgrounds_match_stylo() {
    let cases = [
            "background-color: red",
            "background-color: rgb(10 20 30 / 50%)",
            "background-image: linear-gradient(red, blue)",
            "background-image: linear-gradient(to right top, red 10%, blue 90%)",
            "background-image: linear-gradient(to left bottom, red, blue)",
            "background-image: linear-gradient(to left top, red, blue)",
            "background-image: linear-gradient(45deg, currentcolor, blue)",
            "background-image: linear-gradient(red, 30%, blue)",
            "background-image: repeating-linear-gradient(90deg, red 0 10px, blue 20px)",
            "background-image: radial-gradient(circle, red, blue)",
            "background-image: radial-gradient(circle closest-side at 25% 75%, red, blue)",
            "background-image: radial-gradient(circle farthest-corner at 25% 75%, red, blue)",
            "background-image: radial-gradient(ellipse closest-corner at 25% 75%, red, blue)",
            "background-image: radial-gradient(ellipse farthest-side at right bottom, red, blue)",
            "background-image: radial-gradient(50px 30px at calc(10px + 5%) center, red, blue)",
            "background-image: radial-gradient(20px at 30% 70%, red, blue)",
            "background-image: conic-gradient(from 45deg at 30% 70%, red 0deg, blue 90deg)",
            "background-image: conic-gradient(red, 10%, blue)",
            "background-image: repeating-conic-gradient(red 0%, blue 25%)",
            "background-image: linear-gradient(red, blue), url(a.png)",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-size: cover; background-position: right bottom; background-repeat: no-repeat",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-size: 50px, contain; background-position: 10% 20%, calc(50% + 5px) 30px; background-repeat: repeat-x, space round",
            "background-image: linear-gradient(red, blue); background-size: cover",
            "background-image: linear-gradient(red, blue); background-size: contain",
            "background-image: linear-gradient(red, blue); background-size: auto",
            "background-image: linear-gradient(red, blue); background-size: auto 30px",
            "background-image: linear-gradient(red, blue); background-size: 40px",
            "background-image: linear-gradient(red, blue); background-size: 50% 25%",
            "background-image: linear-gradient(red, blue); background-position: right bottom",
            "background-image: linear-gradient(red, blue); background-position: calc(10px + 5%) calc(50% - 10px)",
            "background-image: linear-gradient(red, blue); background-clip: border-box; background-origin: border-box",
            "background-image: linear-gradient(red, blue); background-clip: padding-box; background-origin: padding-box",
            "background-image: linear-gradient(red, blue); background-clip: content-box; background-origin: content-box",
            "background-image: linear-gradient(red, blue); background-clip: text",
            "background-image: linear-gradient(red, blue); background-clip: border-area",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-clip: content-box, text; background-origin: border-box, content-box",
            "background-color: red; background-clip: text",
            "background-color: red; background-clip: padding-box",
            "background-color: red; background-clip: content-box",
            "background-image: linear-gradient(red, blue); background-attachment: fixed",
            "background-image: linear-gradient(red, blue), linear-gradient(lime, black); background-attachment: fixed, scroll",
            "border-radius: 12px 4px; background-image: linear-gradient(red, blue)",
            "border-radius: 12px; corner-shape: squircle; background-image: linear-gradient(red, blue)",
            "border-radius: 12px; corner-shape: bevel; background-color: red",
            "list-style-image: linear-gradient(red, blue)",
        ];
    for css in cases {
        check(css);
    }
}
