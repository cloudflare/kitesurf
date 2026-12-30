use super::*;
#[test]
fn fn_spec_rows_follow_kind_order() {
    let kinds = [
        FnKind::Rgb,
        FnKind::Hsl,
        FnKind::Hwb,
        FnKind::Lab,
        FnKind::Lch,
        FnKind::Oklab,
        FnKind::Oklch,
        FnKind::Color(ColorSpace::Srgb),
        FnKind::Alpha,
    ];
    let prefixes = [
        "rgb(", "hsl(", "hwb(", "lab(", "lch(", "oklab(", "oklch(", "color(", "alpha(",
    ];
    for (index, (kind, prefix)) in kinds.into_iter().zip(prefixes).enumerate() {
        assert_eq!(kind.index(), index);
        assert_eq!(kind.spec().prefix, prefix);
    }
}
