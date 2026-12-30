use super::*;

fn gaps(text: &str) -> Vec<(bool, bool)> {
    gaps_in(&text.chars().collect::<Vec<_>>())
}

#[test]
fn wide_ranges_ascend() {
    assert!(WIDE.iter().all(|&(first, last)| first <= last));
    assert!(WIDE.windows(2).all(|pair| pair[0].1 < pair[1].0));
}

#[test]
fn each_place_grows_once() {
    let (none, before, after) = ((false, false), (true, false), (false, true));
    assert_eq!(gaps("漢字"), [after, none]);
    assert_eq!(gaps("漢a字"), [after, none, before]);
    assert_eq!(gaps("a　b"), [none, (true, true), none]);
    assert_eq!(gaps("a 漢"), [none, after, none]);
    assert_eq!(gaps("ab한국"), [none; 4]);
    assert_eq!(gaps("漢\u{200E}字"), [after, none, none]);
    assert_eq!(gaps("\u{FFFC}漢"), [none, before]);
}
