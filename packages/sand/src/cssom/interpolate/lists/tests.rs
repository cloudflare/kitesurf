use super::*;

fn check(actual: Out, expected: &str) {
    assert_eq!(actual.as_deref(), Some(expected));
}

#[test]
fn interpolates_value_lists() {
    let from = "rgb(0, 0, 0) 0px 0px 0px 0px";
    let to = "rgb(255, 255, 255) 100px 100px 100px 100px";
    let run = |p: f64| interpolate_shadows(from, to, p, &Limits::default());
    check(run(0.0), from);
    check(run(0.25), "rgb(64, 64, 64) 25px 25px 25px 25px");
    check(run(1.0), to);
    check(run(-0.5), "rgb(0, 0, 0) -50px -50px -50px -50px");
    check(run(1.5), "rgb(255, 255, 255) 150px 150px 150px 150px");
    let inset = "rgb(0, 0, 0) 0px 0px 0px 0px inset";
    let bad = interpolate_shadows(inset, from, 0.5, &Limits::default());
    assert_eq!(bad, None);

    let from = "blur(0px) brightness(1)";
    let to = "blur(4px) brightness(2) hue-rotate(90deg)";
    let run = |p: f64| interpolate_filters(from, to, p, &Limits::default());
    let start = "blur(0px) brightness(1) hue-rotate(0deg)";
    check(run(0.0), start);
    check(run(0.25), "blur(1px) brightness(1.25) hue-rotate(22.5deg)");
    check(run(1.0), to);
    check(run(-0.5), "blur(-2px) brightness(0.5) hue-rotate(-45deg)");
    check(run(1.5), "blur(6px) brightness(2.5) hue-rotate(135deg)");
    let bad = interpolate_filters("blur(2px)", "brightness(2)", 0.5, &Limits::default());
    assert_eq!(bad, None);

    let (from, to) = ("0px 0%", "100px 50%");
    let run = |p: f64| interpolate_background(from, to, p, &Limits::default());
    check(run(0.0), from);
    check(run(0.25), "25px 12.5%");
    check(run(1.0), to);
    check(run(-0.5), "-50px -25%");
    check(run(1.5), "150px 75%");
    let padded = interpolate_background("0px 0%, 10px 10%", to, 0.5, &Limits::default());
    check(padded, "50px 25%, 55px 30%");
    let cover = interpolate_background("cover", to, 0.5, &Limits::default());
    assert_eq!(cover, None);

    let (from, to) = ("circle(0px at 0% 0%)", "circle(100px at 50% 50%)");
    let run = |p: f64| interpolate_clip_path(from, to, p, &Limits::default());
    check(run(0.0), from);
    check(run(0.25), "circle(25px at 12.5% 12.5%)");
    check(run(1.0), to);
    check(run(-0.5), "circle(-50px at -25% -25%)");
    check(run(1.5), "circle(150px at 75% 75%)");
    let short = "polygon(0px 0px, 10px 0px)";
    let long = "polygon(0px 0px, 10px 0px, 0px 10px)";
    let bad = interpolate_clip_path(short, long, 0.5, &Limits::default());
    assert_eq!(bad, None);
    let wide = "polygon(0px 0px, 100px 0px)";
    let poly = interpolate_clip_path(short, wide, 0.25, &Limits::default());
    check(poly, "polygon(0px 0px, 32.5px 0px)");
}

#[test]
fn interpolates_inset_and_radial_shapes() {
    let at = |from: &str, to: &str, p: f64| interpolate_clip_path(from, to, p, &Limits::default());
    check(
        at("inset(0px)", "inset(10px 20px 30px 40px)", 0.5),
        "inset(5px 10px 15px 20px)",
    );
    check(
        at("inset(0px)", "inset(10px round 5px / 10px)", 0.5),
        "inset(5px round 2.5px / 5px)",
    );
    check(
        at("circle(10px)", "circle(20px at 0% 0%)", 0.5),
        "circle(15px at 25% 25%)",
    );
    check(
        at("ellipse(10px 20px)", "ellipse(30px 40px at 10% 10%)", 0.5),
        "ellipse(20px 30px at 30% 30%)",
    );
    check(
        at(
            "circle(closest-side at 0% 0%)",
            "circle(closest-side at 50% 50%)",
            0.5,
        ),
        "circle(at 25% 25%)",
    );
    assert_eq!(
        at("circle(closest-side)", "circle(farthest-side)", 0.5),
        None
    );
}
