use super::*;
use sand::animation_set::AnimationSet;
use sand::properties::PropertyId;

fn resolves() -> usize {
    KEYFRAME_RESOLVES.with(|count| count.get())
}

#[test]
fn keyframes_spread_offsets_and_drop_bad_props() {
    let json = r#"[
        {"offset":null,"props":[["opacity","0"],["width","bogus"]]},
        {"offset":null,"easing":"ease-in","composite":"add","props":[["opacity","1"]]}
    ]"#;
    let stops = parse_keyframes(json).expect("keyframes");
    assert_eq!(stops.len(), 2);
    assert_eq!(stops[0].offset, 0.0);
    assert_eq!(stops[1].offset, 1.0);
    assert!(stops[0].decls.iter().all(|(n, _)| n != "width"));
    assert!(stops[0]
        .decls
        .iter()
        .any(|(n, v)| n == "opacity" && v == "0"));
    assert!(stops[1]
        .decls
        .iter()
        .any(|(n, v)| n == "animation-timing-function" && v == "ease-in"));

    let json = r#"[
        {"offset":0,"props":[["opacity","0"]]},
        {"offset":null,"props":[["opacity","0.5"]]},
        {"offset":1,"props":[["opacity","1"]]}
    ]"#;
    let stops = parse_keyframes(json).expect("spread");
    assert_eq!(
        stops.iter().map(|s| s.offset).collect::<Vec<_>>(),
        vec![0.0, 0.5, 1.0]
    );
    assert!(parse_keyframes(r#"[{"offset":0,"easing":"bogus","props":[]}]"#).is_err());
}

#[test]
fn script_sampling_matches_stylo_and_tracks_layout() {
    let dom = crate::DomHandle::new("<div id=t></div>", "https://test.example/");
    dom.resolve_layout();
    let node = crate::test_support::query_selector_id(&dom, "#t");
    let keyframes = r#"[{"offset":0,"props":[["opacity","0"]]},
        {"offset":1,"props":[["opacity","1"]]}]"#;
    let timing = [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0];
    dom.waapi_set_effect(1, node, keyframes, &timing, "linear")
        .expect("valid effect");
    dom.waapi_set_playback(1, None, Some(250.0), 1.0);
    dom.resolve_layout();
    let stylo = dom.computed_style_value(node, "opacity").expect("opacity");

    let mut set = AnimationSet::default();
    let mut waapi = Waapi::default();
    let parsed = parse_timing(&timing, "linear").expect("timing");
    waapi
        .set_effect(1, Some(NodeId(1)), keyframes, parsed.clone())
        .expect("effect");
    waapi.set_playback(
        1,
        Playback {
            start_epoch_ms: None,
            hold_ms: Some(250.0),
            rate: 1.0,
        },
    );
    let report = waapi.sample(&mut set, 500.0, |_| true);
    let samples = set.sample(500.0, |_, _| Some("1"));
    let sand = samples[0]
        .animations
        .iter()
        .find(|(p, _)| *p == PropertyId::Opacity)
        .map(|(_, text)| text.clone())
        .expect("opacity sample");
    assert_eq!(sand, stylo);
    assert_eq!(report.restyle, vec![NodeId(1)]);
    assert!(report.layout.is_empty(), "opacity does not need layout");
    assert!(!report.running, "paused effect is not running");

    let width_json = r#"[{"offset":0,"props":[["width","10px"]]},
        {"offset":1,"props":[["width","20px"]]}]"#;
    let mut set = AnimationSet::default();
    let mut waapi = Waapi::default();
    waapi
        .set_effect(2, Some(NodeId(2)), width_json, parsed)
        .expect("width effect");
    let away = waapi.sample(&mut set, 100.0, |_| false);
    assert!(away.restyle.is_empty(), "detached element is not restyled");
    let back = waapi.sample(&mut set, 200.0, |_| true);
    assert_eq!(back.restyle, vec![NodeId(2)]);
    assert_eq!(back.layout, vec![NodeId(2)], "width changes layout");
}

#[test]
fn a_tick_resolves_no_keyframes() {
    let keyframes = r#"[{"offset":0,"props":[["opacity","0"]]},
        {"offset":1,"props":[["opacity","1"]]}]"#;
    let timing = [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0];
    let mut set = AnimationSet::default();
    let mut waapi = Waapi::default();
    let parsed = parse_timing(&timing, "linear").expect("timing");
    waapi
        .set_effect(1, Some(NodeId(1)), keyframes, parsed)
        .expect("effect");
    waapi.set_playback(
        1,
        Playback {
            start_epoch_ms: Some(0.0),
            hold_ms: None,
            rate: 1.0,
        },
    );
    let first = waapi.sample(&mut set, 100.0, |_| true);
    assert_eq!(first.restyle, vec![NodeId(1)]);
    let before = resolves();
    let tick = waapi.sample(&mut set, 200.0, |_| true);
    assert_eq!(resolves(), before, "a tick resolves no keyframes");
    assert_eq!(tick.restyle, vec![NodeId(1)], "a new progress restyles");
    let same = waapi.sample(&mut set, 200.0, |_| true);
    assert!(same.restyle.is_empty(), "same progress does not restyle");
    waapi.set_playback(
        1,
        Playback {
            start_epoch_ms: Some(0.0),
            hold_ms: Some(200.0),
            rate: 1.0,
        },
    );
    waapi.sample(&mut set, 300.0, |_| true);
    assert_eq!(resolves(), before + 1, "playback change resolves again");
}
