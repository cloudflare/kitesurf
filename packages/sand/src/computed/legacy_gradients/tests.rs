use super::*;
use crate::computed::bg_filters::parse_background_images;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;

fn computed(declaration: &str) -> String {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
    let cfg = crate::SandConfig::default();
    let (media, fonts) = (DefaultMediaEnv::default(), DefaultFontMetrics);
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.append_child(dom.root(), node);
    let sheet = format!("div {{ background-image: {declaration} }}");
    let resolved = resolve_document(&dom, &media, &fonts, &cfg, &[&sheet]);
    resolved
        .pool
        .serialize_property(resolved.style_for(node.as_usize()), "background-image")
        .unwrap()
}

fn images(input: &str) -> Option<Vec<BgImage>> {
    parse_background_images(
        input,
        &EvalContext::default(),
        false,
        &StyleLimits::default(),
        &mut StylePool::new(),
    )
}

#[test]
fn legacy_gradients_serialize_like_chrome() {
    for (input, expected) in [
            (
                "-webkit-linear-gradient(red, blue)",
                "-webkit-linear-gradient(top, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-linear-gradient(90deg, red, blue)",
                "-webkit-linear-gradient(90deg, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-repeating-linear-gradient(45deg, red, blue 20px)",
                "-webkit-repeating-linear-gradient(45deg, rgb(255, 0, 0), rgb(0, 0, 255) 20px)",
            ),
            (
                "-webkit-linear-gradient(bottom right, red, blue)",
                "-webkit-linear-gradient(right bottom, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(circle, red, blue)",
                "-webkit-radial-gradient(center, circle cover, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(left top, circle cover, red, blue)",
                "-webkit-radial-gradient(0% 0%, circle cover, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-radial-gradient(center, red, blue)",
                "-webkit-radial-gradient(50% 50%, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "-webkit-gradient(linear, left top, right bottom, color-stop(0%, red), color-stop(100%, blue))",
                "-webkit-gradient(linear, 0% 0%, 100% 100%, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(radial, 50% 50%, 0, 50% 50%, 100, from(red), to(blue))",
                "-webkit-gradient(radial, 50% 50%, 0, 50% 50%, 100, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(linear, 0% 0%, 100% 0%, color-stop(20%, red), color-stop(80%, blue))",
                "-webkit-gradient(linear, 0% 0%, 100% 0%, color-stop(0.2, rgb(255, 0, 0)), color-stop(0.8, rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(linear, 50% 0, 10 20, from(red), to(blue))",
                "-webkit-gradient(linear, 50% 0, 10 20, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-gradient(linear, 0 0, 0 100, from(red), to(blue))",
                "-webkit-gradient(linear, 0 0, 0 100, from(rgb(255, 0, 0)), to(rgb(0, 0, 255)))",
            ),
            (
                "-webkit-cross-fade(linear-gradient(red, blue), url(b.png), 50%)",
                "-webkit-cross-fade(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)), url(\"b.png\"), 0.5)",
            ),
            (
                "-webkit-cross-fade(linear-gradient(red, blue), url(b.png), calc(50%))",
                "-webkit-cross-fade(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)), url(\"b.png\"), 50%)",
            ),
            (
                "-webkit-cross-fade(linear-gradient(red, blue), url(b.png), calc(0.5))",
                "-webkit-cross-fade(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)), url(\"b.png\"), 50%)",
            ),
            (
                "-webkit-cross-fade(linear-gradient(red, blue), url(b.png), calc(50% + 10%))",
                "-webkit-cross-fade(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)), url(\"b.png\"), 60%)",
            ),
            (
                "image-set(linear-gradient(red, blue) 1x)",
                "image-set(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)) 1dppx)",
            ),
            (
                "image-set(url(a.png) 1x, -webkit-linear-gradient(top, red, blue) 2x)",
                "image-set(url(\"a.png\") 1dppx, -webkit-linear-gradient(top, rgb(255, 0, 0), rgb(0, 0, 255)) 2dppx)",
            ),
            (
                "image-set(linear-gradient(red, blue) type(\"image/png\") 1x)",
                "image-set(linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255)) 1dppx type(\"image/png\"))",
            ),
        ] {
            assert_eq!(computed(input), expected, "{input}");
        }
}

#[test]
fn legacy_gradients_reject_bad_forms() {
    for bad in [
        "-webkit-linear-gradient(to right, red, blue)",
        "-webkit-linear-gradient(center, red, blue)",
        "-webkit-linear-gradient(red, 50%, blue)",
        "-webkit-radial-gradient(left 10px top 20px, red, blue)",
        "-webkit-radial-gradient(circle 10px, red, blue)",
        "-webkit-gradient(linear, 0% 0%, 100% 0%, foo(red))",
        "image-set(none 1x)",
        "cross-fade(url(a.png), url(b.png), 50%)",
        "-webkit-cross-fade(url(a.png), url(b.png))",
    ] {
        assert_eq!(images(bad), None, "{bad}");
    }
}

fn geometry(image: BgImage) -> (String, Vec<GradientStop>, bool, InterpMethod) {
    let (head, stops, repeating, interp) = match image {
        BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
            ..
        } => (format!("{dir:?}"), stops, repeating, interp),
        BgImage::RadialGradient {
            shape,
            position,
            stops,
            repeating,
            interp,
            ..
        } => (format!("{shape:?} {position:?}"), stops, repeating, interp),
        other => panic!("unexpected {other:?}"),
    };
    (head, stops, repeating, interp)
}

#[test]
fn cross_fade_progress_zero_span_matches_chrome() {
    for (input, expected) in [
        (
            "-webkit-cross-fade(url(a.png), url(b.png), progress(10px, 0px, 0px))",
            "-webkit-cross-fade(url(\"a.png\"), url(\"b.png\"), 100%)",
        ),
        (
            "-webkit-cross-fade(url(a.png), url(b.png), progress(0px, 0px, 0px))",
            "-webkit-cross-fade(url(\"a.png\"), url(\"b.png\"), 0%)",
        ),
        (
            "-webkit-cross-fade(url(a.png), url(b.png), progress(-1px, 0px, 0px))",
            "-webkit-cross-fade(url(\"a.png\"), url(\"b.png\"), 0%)",
        ),
    ] {
        assert_eq!(computed(input), expected, "{input}");
    }
}

#[test]
fn legacy_gradients_match_standard_geometry() {
    for (legacy_input, standard_input) in [
        (
            "-webkit-linear-gradient(90deg,red,blue)",
            "linear-gradient(0deg,red,blue)",
        ),
        (
            "-webkit-linear-gradient(top,red,blue)",
            "linear-gradient(to bottom,red,blue)",
        ),
        (
            "-webkit-linear-gradient(left top,red,blue)",
            "linear-gradient(to right bottom,red,blue)",
        ),
        (
            "-webkit-radial-gradient(circle,red,blue)",
            "radial-gradient(circle,red,blue)",
        ),
        (
            "-webkit-radial-gradient(left top,circle cover,red,blue)",
            "radial-gradient(circle at 0% 0%,red,blue)",
        ),
    ] {
        let legacy = images(legacy_input).unwrap().remove(0);
        let standard = images(standard_input).unwrap().remove(0);
        assert_eq!(geometry(legacy), geometry(standard), "{legacy_input}");
    }
}
