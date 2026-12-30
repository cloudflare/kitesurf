use super::*;
use crate::sand_style::test_support::{stylo, with_sand};
use kurbo::PathEl;
use style::values::computed::Length as StyloLength;

const RECTS: [PhysicalRect; 4] = [
    PhysicalRect {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 100.0,
    },
    PhysicalRect {
        x: 15.0,
        y: 25.0,
        width: 190.0,
        height: 90.0,
    },
    PhysicalRect {
        x: 20.0,
        y: 30.0,
        width: 180.0,
        height: 80.0,
    },
    PhysicalRect {
        x: 5.0,
        y: 15.0,
        width: 210.0,
        height: 110.0,
    },
];
const RADII: [CornerRadius; 4] = [CornerRadius::new(8.0, 6.0); 4];
const BORDER: PhysicalEdges = PhysicalEdges {
    top: 2.0,
    right: 3.0,
    bottom: 4.0,
    left: 5.0,
};
const PADDING: PhysicalEdges = PhysicalEdges {
    top: 1.0,
    right: 2.0,
    bottom: 3.0,
    left: 4.0,
};

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1e-3
}

fn rect_values(r: &PhysicalRect, out: &mut Vec<f64>) {
    out.extend([r.x, r.y, r.width, r.height].map(f64::from));
}

fn signature(shape: &ClipShape) -> (u8, Vec<f64>) {
    let mut out = Vec::new();
    let tag = match shape {
        ClipShape::Rect(r) => {
            rect_values(r, &mut out);
            0
        }
        ClipShape::RoundedRect { rect, radii } => {
            rect_values(rect, &mut out);
            out.extend(radii.iter().map(|v| f64::from(*v)));
            1
        }
        ClipShape::RoundedRectElliptical { rect, radii } => {
            rect_values(rect, &mut out);
            for c in radii {
                out.extend([f64::from(c.rx), f64::from(c.ry)]);
            }
            2
        }
        ClipShape::Path(path) | ClipShape::EvenOddPath(path) => {
            for el in path.elements() {
                match *el {
                    PathEl::MoveTo(p) => {
                        out.push(0.0);
                        out.extend([p.x, p.y]);
                    }
                    PathEl::LineTo(p) => {
                        out.push(1.0);
                        out.extend([p.x, p.y]);
                    }
                    PathEl::QuadTo(c, p) => {
                        out.push(2.0);
                        out.extend([c.x, c.y, p.x, p.y]);
                    }
                    PathEl::CurveTo(a, b, p) => {
                        out.push(3.0);
                        out.extend([a.x, a.y, b.x, b.y, p.x, p.y]);
                    }
                    PathEl::ClosePath => out.push(4.0),
                }
            }
            u8::from(matches!(shape, ClipShape::EvenOddPath(_))) + 3
        }
    };
    (tag, out)
}

fn close_shape(a: &ClipShape, b: &ClipShape) -> bool {
    let (ta, va) = signature(a);
    let (tb, vb) = signature(b);
    ta == tb && va.len() == vb.len() && va.iter().zip(&vb).all(|(x, y)| close(*x as f32, *y as f32))
}

fn sand_clip(decls: &str) -> Option<ClipShape> {
    let declarations = format!("clip-path: {decls}");
    with_sand(&declarations, |pool, style| {
        let [border_rect, padding_rect, content_rect, margin_rect] = RECTS;
        extract_clip_path(
            pool,
            style,
            border_rect,
            padding_rect,
            content_rect,
            margin_rect,
            RADII,
            BORDER,
            PADDING,
        )
    })
}

fn stylo_clip(decls: &str) -> Option<ClipShape> {
    let declarations = format!("clip-path: {decls}");
    let (_doc, cv) = stylo(&declarations);
    let [border_rect, padding_rect, content_rect, margin_rect] = RECTS;
    crate::style_extract::extract_clip_path(
        &cv,
        border_rect,
        padding_rect,
        content_rect,
        margin_rect,
        RADII,
        BORDER,
        PADDING,
    )
}

const CLIP_CASES: &str = "\
none | url(#id) | border-box | padding-box | content-box | margin-box | fill-box | stroke-box | view-box
inset(10px 20px 30px 40px) | inset(10% 5px calc(10px + 5%) 0) | inset(10px round 4px)
inset(10px round 4px 6px / 8px 10px) | inset(10px round 50%) | inset(10px) padding-box
inset(calc(5% + 3px) 10px round calc(2px + 1%) 3px / 4px)
circle(40px at 20px 30px) | circle(closest-side at 50% 50%) | circle(farthest-corner at 10% 20%)
circle() | circle(calc(10px + 5%) at right bottom) | circle(50%) content-box
ellipse(30px 20px at 50% 40%) | ellipse(closest-side farthest-side at 25% 75%) | ellipse()
polygon(0% 0%, 100% 0%, 50% 100%) | polygon(evenodd, 10px 10px, 50% 10px, 50% 80px)
polygon(0 0, 50px 0) | polygon(0 0, 20% 0, 20% 20%) padding-box
path('M 10 10 L 90 10 L 50 90 Z')
path(evenodd, 'M 0 0 H 50 V 40 h -20 v -10 q 5 5 10 0 t 10 0 c 5 5 10 10 15 5 s 5 -10 10 -5 z')
path('M0 0 A 20 30 45 0 1 60 60 a 10 10 0 1 0 20 20') | path('M0 0 Q 10 20 30 0 T 60 0')
path('M0 0 A 0 0 0 0 0 10 10') | path('m 10 10 l 20 0 h 10 v 10')
shape(nonzero from 0 0, line to 100% 0, line to 50% 100%, close)
shape(from 10px 10px, move by 10% 10%, hline by 20px, vline to 80%)
shape(from 0 0, curve to 50% 50% with 10% 20% / 30% 40%, curve by 10 10 with 5 5)
shape(from 0 0, smooth to 80% 80% with 10 10, smooth by 10 10)
shape(from 0 0, arc to 50% 50% of 20% 30% cw large rotate 45deg, arc by 10 10 of 5 5)";

#[test]
fn clip_path_matches_stylo() {
    for decls in CLIP_CASES.split('|').map(str::trim) {
        let sand = sand_clip(decls);
        let stylo = stylo_clip(decls);
        match (&sand, &stylo) {
            (Some(a), Some(b)) => assert!(
                close_shape(a, b),
                "clip-path: {decls}\n sand={a:?}\n stylo={b:?}"
            ),
            (None, None) => {}
            _ => panic!("clip-path: {decls}\n sand={sand:?}\n stylo={stylo:?}"),
        }
    }
}

#[test]
fn smooth_after_zero_radius_arc() {
    let shape = sand_clip("path('M 40 40 a 0 0 0 0 0 10 10 S 20 20 30 0')").expect("clip path");
    let mut expected = BezPath::new();
    expected.move_to((50.0, 60.0));
    expected.curve_to((60.0, 70.0), (60.0, 70.0), (60.0, 70.0));
    expected.curve_to((60.0, 70.0), (30.0, 40.0), (40.0, 20.0));
    assert!(
        close_shape(&shape, &ClipShape::Path(expected)),
        "unexpected path: {shape:?}"
    );
}

const POSITION_CASES: &str = "\
| left top | 10px 20% | center bottom | right 10px bottom 20% | calc(10px + 5%) calc(20% - 4px)";

#[test]
fn object_position_matches_stylo() {
    for decls in POSITION_CASES.split('|').map(str::trim) {
        let declarations = if decls.is_empty() {
            String::new()
        } else {
            format!("object-position: {decls}")
        };
        let sand = with_sand(&declarations, |pool, style| {
            extract_object_position(pool, style, 200.0, 100.0)
        });
        let (_doc, cv) = stylo(&declarations);
        let [x, y] = crate::style_extract::extract_object_position(&cv);
        let expected = [
            x.resolve(StyloLength::new(200.0)).px(),
            y.resolve(StyloLength::new(100.0)).px(),
        ];
        assert!(
            close(sand[0], expected[0]) && close(sand[1], expected[1]),
            "{decls}: sand={sand:?} stylo={expected:?}"
        );
    }
}
