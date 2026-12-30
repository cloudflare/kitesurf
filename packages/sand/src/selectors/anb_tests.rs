use super::*;

#[test]
fn anb_matches_large_negative_b_without_overflow() {
    let even = AnPlusB { a: 2, b: i32::MIN };
    assert!(even.matches(2));
    assert!(!even.matches(1));
    let three = AnPlusB { a: 0, b: 3 };
    assert!(three.matches(3) && !three.matches(4));
}
