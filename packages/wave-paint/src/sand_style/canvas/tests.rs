use super::*;
use wave_dom::sand_dom::styled_by_both;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::LayoutEngine;

fn viewport_rect() -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 600.0,
    }
}

#[test]
fn canvas_axis_size_matches_stylo() {
    let cases = [
        "",
        "width:50%;height:120px",
        "width:calc(10px + 20%);height:auto",
        "width:-5px",
        "height:25%",
    ];
    for decl in cases {
        let html = format!("<html style='{decl}'><body></body></html>");
        let (doc, styles) = styled_by_both(&html);
        let node = doc.query_selector(doc.root(), "html").unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let style = styles.style_for(node.index() as usize);
        for horizontal in [true, false] {
            let (viewport, layout) = (800.0_f32, 123.0_f32);
            let expected = {
                use style::values::computed::{Length, Size};
                let position = cv.get_position();
                let size = if horizontal {
                    &position.width
                } else {
                    &position.height
                };
                match size {
                    Size::LengthPercentage(lp) => {
                        let resolved = lp.0.resolve(Length::new(viewport.max(0.0))).px();
                        resolved.is_finite().then_some(resolved.max(0.0))
                    }
                    _ => None,
                }
                .unwrap_or(layout)
            };
            assert_eq!(
                canvas_axis_size(&styles.pool, style, viewport, layout, horizontal),
                expected,
                "{decl}"
            );
        }
    }
}

#[test]
fn canvas_background_matches_stylo() {
    let cases = [
        "<html><body></body></html>",
        "<html style='background:rgb(255,0,0)'><body></body></html>",
        "<html><body style='background:rgb(0,0,255)'></body></html>",
        "<html style='background:rgb(255,0,0)'><body style='background:rgb(0,0,255)'></body></html>",
        "<html><body style='background:rgb(0,0,255);contain:paint'></body></html>",
        "<html><body style='background:rgb(0,0,255);display:none'></body></html>",
        "<html style='background:linear-gradient(red, blue)'><body style='background:blue'>\
         </body></html>",
    ];
    let viewport = viewport_rect();
    let scroll = PhysicalPoint { x: 0.0, y: 0.0 };
    for html in cases {
        let (doc, styles) = styled_by_both(html);
        let mut text = wave_text::TextContext::new();
        let mut layout = LayoutEngine::new();
        layout.layout_document(&doc, &mut text);
        let view = layout.view();
        let expected = crate::canvas::canvas_background(&doc, view, viewport, scroll, None);
        let actual = canvas_background(&styles, &doc, view, viewport, scroll, None);
        assert_eq!(actual, expected, "{html}");
    }
}
