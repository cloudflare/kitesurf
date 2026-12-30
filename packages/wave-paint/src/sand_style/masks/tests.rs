use super::*;
use crate::border_image::{
    has_border_image_source as stylo_has_border_image_source, resolve_border_image,
};
use crate::effects_replaced::{
    extract_mask_spec as stylo_extract_mask_spec, has_mask_image as stylo_has_mask_image,
};
use crate::sand_style::test_support::{stylo, with_sand};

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

fn assert_debug(actual: &impl std::fmt::Debug, expected: &impl std::fmt::Debug, css: &str) {
    let (ashape, anums) = debug_parts(actual);
    let (eshape, enums) = debug_parts(expected);
    assert_eq!(ashape, eshape, "{css}: {actual:?} != {expected:?}");
    assert_eq!(
        anums.len(),
        enums.len(),
        "{css}: {actual:?} != {expected:?}"
    );
    for (x, y) in anums.iter().zip(&enums) {
        assert!((x - y).abs() <= 1e-3, "{css}: {actual:?} != {expected:?}");
    }
}

fn check_mask(css: &str) {
    let (doc, cv) = stylo(css);
    let node = doc.root();
    let stylo_has = stylo_has_mask_image(&cv);
    let stylo_spec = stylo_extract_mask_spec(
        &cv,
        Some(node),
        BORDER_RECT,
        PADDING_RECT,
        CONTENT_RECT,
        RADII,
        BORDER,
        PADDING,
        None,
    );
    with_sand(css, |pool, style| {
        assert_eq!(has_mask_image(pool, style), stylo_has, "{css}");
        let sand_spec = extract_mask_spec(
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
        );
        match (&sand_spec, &stylo_spec) {
            (Some(sand), Some(stylo)) => assert_debug(sand, stylo, css),
            (None, None) => {}
            _ => panic!("{css}: {sand_spec:?} != {stylo_spec:?}"),
        }
    });
}

fn check_border_image(css: &str) {
    let (doc, cv) = stylo(css);
    let node = doc.root();
    let stylo_has = stylo_has_border_image_source(&cv);
    let stylo_spec = resolve_border_image(&cv, Some(node), BORDER_RECT, BORDER, None);
    with_sand(css, |pool, style| {
        assert_eq!(has_border_image_source(pool, style), stylo_has, "{css}");
        let sand_spec = extract_border_image(pool, style, Some(node), BORDER_RECT, BORDER, None);
        match (&sand_spec, &stylo_spec) {
            (Some(sand), Some(stylo)) => assert_debug(sand, stylo, css),
            (None, None) => {}
            _ => panic!("{css}: {sand_spec:?} != {stylo_spec:?}"),
        }
    });
}

#[test]
fn sand_masks_match_stylo() {
    let cases = [
            "mask-image: none",
            "mask-image: linear-gradient(red, blue)",
            "mask-image: linear-gradient(red, blue); mask-mode: luminance",
            "mask-image: linear-gradient(red, blue); mask-mode: alpha",
            "mask-image: linear-gradient(red, blue), linear-gradient(lime, black); mask-composite: subtract, intersect",
            "mask-image: linear-gradient(red, blue), linear-gradient(lime, black); mask-mode: alpha, luminance; mask-composite: add, exclude",
            "mask-image: linear-gradient(red, blue), none",
            "mask-image: linear-gradient(red, blue); mask-size: 50px 30px; mask-position: 10px 20px; mask-repeat: no-repeat",
            "mask-image: linear-gradient(red, blue); mask-size: cover; mask-repeat: repeat-x",
            "mask-image: linear-gradient(red, blue); mask-size: contain; mask-repeat: space round",
            "mask-image: linear-gradient(red, blue); mask-size: auto 30px; mask-position: right bottom",
            "mask-image: linear-gradient(red, blue); mask-size: 50% 25%; mask-position: calc(10px + 5%) calc(50% - 10px)",
            "mask-image: linear-gradient(red, blue); mask-clip: padding-box; mask-origin: content-box",
            "mask-image: linear-gradient(red, blue); mask-clip: content-box; mask-origin: padding-box",
            "mask-image: linear-gradient(red, blue); mask-clip: border-box; mask-origin: border-box",
            "mask-image: radial-gradient(circle closest-side at 25% 75%, red, blue)",
            "mask-image: radial-gradient(ellipse farthest-corner at 25% 75%, red, blue)",
            "mask-image: conic-gradient(from 45deg at 30% 70%, red 0deg, blue 90deg)",
            "mask-image: url(a.png)",
            "mask-image: linear-gradient(red, blue); border-radius: 12px 4px",
        ];
    for css in cases {
        check_mask(css);
    }
}

#[test]
fn sand_border_image_matches_stylo() {
    let cases = [
            "border-image-source: none",
            "border-image-source: linear-gradient(red, blue)",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 30%",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 10 20 fill",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 10% 20% 30% 40%",
            "border-image-source: linear-gradient(red, blue); border-image-width: 2px 10% 3 auto",
            "border-image-source: linear-gradient(red, blue); border-image-width: 2",
            "border-image-source: linear-gradient(red, blue); border-image-outset: 1px 2",
            "border-image-source: linear-gradient(red, blue); border-image-repeat: round space",
            "border-image-source: linear-gradient(red, blue); border-image-repeat: round",
            "border-image-source: linear-gradient(red, blue); border-image-slice: 50% 10%; border-image-width: 5px; border-image-outset: 2px; border-image-repeat: repeat",
            "border-image-source: url(a.png)",
            "border-image-source: conic-gradient(from 45deg, red, blue); border-image-slice: 20%",
        ];
    for css in cases {
        check_border_image(css);
    }
}
