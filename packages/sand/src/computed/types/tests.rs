use super::*;
use crate::computed::{ExtStyle, StylePool};
use crate::properties::ext::ExtValue;
use crate::properties::PropertyId;

#[test]
fn non_finite_interned_ext_values_are_canonical_and_dedup() {
    let mut pool = StylePool::new();
    let nan = ExtStyle(Box::new([(
        PropertyId::TextUnderlineOffset,
        ExtValue::Px(f32::NAN),
    )]));
    let first = pool.intern_ext(nan.clone());
    assert_eq!(first, pool.intern_ext(nan));
    let zero = ExtStyle(Box::new([(
        PropertyId::TextUnderlineOffset,
        ExtValue::Px(0.0),
    )]));
    assert_eq!(first, pool.intern_ext(zero));
    let one = ExtStyle(Box::new([(
        PropertyId::TextUnderlineOffset,
        ExtValue::Px(1.0),
    )]));
    assert_ne!(first, pool.intern_ext(one));
}

#[test]
fn color_ref_constructors_cannot_forge_tags() {
    let c = ColorRef::from_rgba8(Rgba8([0, 1, 0, 0]));
    assert!(
        !c.is_full(),
        "inline Rgba8 forged full-color index {}",
        c.full_index()
    );
    let cyan = ColorRef::from_rgba8(Rgba8([0, 255, 255, 0]));
    assert!(!cyan.is_current(), "inline Rgba8 forged ColorRef::CURRENT");
    let overflow = ColorRef::from_index(0xFFFF);
    assert!(!overflow.is_current(), "from_index(0xFFFF) forged CURRENT");
    assert!(ColorRef::from_index(0x10000).is_full());
    let top = ColorRef::from_index(0x00FF_FFFF);
    assert!(top.is_full() && !top.is_current());
    assert_eq!(top.full_index(), 0x00FF_FFFE);
    assert_ne!(ColorRef::from_index(0x0100_0000), ColorRef::TRANSPARENT);
    let ordinary = ColorRef::from_rgba8(Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(ordinary.rgba8(), Rgba8::rgba(1, 2, 3, 255));
    assert!(!ordinary.is_full());
}
