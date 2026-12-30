use super::*;
use crate::style::waapi as stylo;
use sand::animation_set::AnimationSet;
use sand::cssom::animation::KeyframeStop;
use sand::dom::NodeId;
use stylo_atoms::Atom;

const T0: &[f64] = &[0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0];
const T_REV: &[f64] = &[100.0, 0.0, 1000.0, 2.0, 0.0, 1.0, 3.0];
const T_ALT: &[f64] = &[0.0, 50.0, 500.0, 1.5, 0.25, 2.0, 2.0];
const T_ZERO: &[f64] = &[0.0, 0.0, 0.0, 3.0, 0.0, 3.0, 1.0];
const T_INF: &[f64] = &[0.0, 0.0, 1000.0, f64::INFINITY, 0.0, 0.0, 0.0];
const TIMING_CASES: [(&[f64], &str, Option<f64>, f64); 6] = [
    (T0, "linear", Some(250.0), 1.0),
    (T_REV, "ease-in", Some(1200.0), 1.0),
    (T_ALT, "ease-out", Some(400.0), -1.0),
    (T_ZERO, "ease-in-out", Some(0.0), 1.0),
    (T_INF, "linear", Some(2500.0), 1.0),
    (T0, "steps(4, jump-start)", Some(-10.0), 1.0),
];

fn same_phase(a: Phase, b: crate::style::waapi::Phase) -> bool {
    use crate::style::waapi::Phase as S;
    matches!(
        (a, b),
        (Phase::Before, S::Before)
            | (Phase::Active, S::Active)
            | (Phase::After, S::After)
            | (Phase::Idle, S::Idle)
    )
}

#[test]
fn timing_matches_stylo() {
    for (timing, easing, local, rate) in TIMING_CASES {
        let ours = parse_timing(timing, easing).expect("sand timing");
        let theirs = stylo::parse_timing(timing, easing).expect("stylo timing");
        let a = computed_timing(&ours, local, rate);
        let b = stylo::computed_timing(&theirs, local, rate);
        assert!(same_phase(a.phase, b.phase), "{easing} {local:?}");
        assert_eq!(a.active_duration, b.active_duration, "{easing} {local:?}");
        assert_eq!(a.end_time, b.end_time, "{easing} {local:?}");
        assert_eq!(
            a.current_iteration, b.current_iteration,
            "{easing} {local:?}"
        );
        match (a.progress, b.progress) {
            (Some(x), Some(y)) => {
                assert!((x - y).abs() < 1e-6, "{easing} {local:?}: {x} vs {y}")
            }
            (x, y) => assert_eq!(x, y, "{easing} {local:?}"),
        }
    }
}

#[test]
fn easing_error_matches_stylo() {
    for text in ["linear", "ease", "steps(3, end)", "bogus"] {
        let ours = parse_easing(text).is_err();
        assert_eq!(ours, stylo::parse_easing(text).is_err(), "{text}");
    }
    for text in ["", "linear(0, 1)"] {
        let ours = parse_easing(text).is_err();
        assert_eq!(ours, stylo::parse_easing(text).is_err(), "{text}");
    }
}

#[test]
fn occurrence_ordinals_match_stylo() {
    for names in [vec!["a"], vec!["a", "b", "a"], vec!["a", "a", "a"]] {
        let atoms: Vec<Atom> = names.iter().map(|n| Atom::from(*n)).collect();
        let ours = occurrence_ordinals(names.iter().copied());
        assert_eq!(
            ours,
            crate::style::transitions::occurrence_ordinals(atoms.iter())
        );
    }
}

#[test]
fn playback_local_time_prefers_hold() {
    let held = Playback {
        start_epoch_ms: Some(100.0),
        hold_ms: Some(40.0),
        rate: 2.0,
    };
    assert_eq!(held.local_time(500.0), Some(40.0));
    let running = Playback {
        start_epoch_ms: Some(100.0),
        hold_ms: None,
        rate: 2.0,
    };
    assert_eq!(running.local_time(300.0), Some(400.0));
    assert_eq!(Playback::default().local_time(300.0), None);
}

#[test]
fn phase_at_matches_chrome_boundaries() {
    assert_eq!(phase_at(0.0, 10.0, 5.0), TransitionPhase::Pending);
    assert_eq!(phase_at(10.0, 10.0, 5.0), TransitionPhase::Running);
    assert_eq!(phase_at(14.0, 10.0, 5.0), TransitionPhase::Running);
    assert_eq!(phase_at(15.0, 10.0, 5.0), TransitionPhase::Finished);
}

fn script_set(node: u32, timing: Timing, start: Option<f64>, hold: Option<f64>) -> AnimationSet {
    let mut set = AnimationSet::default();
    let stops = [KeyframeStop {
        offset: 0.0,
        decls: std::sync::Arc::from([]),
    }];
    set.set_script((NodeId(node), None), 1, &stops, timing, start, hold, 1.0);
    set
}

#[test]
fn animation_set_queries() {
    let timing = parse_timing(T0, "linear").unwrap();
    let empty = AnimationSet::default();
    assert!(!needs_ticks(&empty, 0.0));
    assert!(active_nodes(&empty, 0.0).is_empty());

    let running = script_set(7, timing.clone(), Some(0.0), None);
    assert!(needs_ticks(&running, 500.0));
    assert!(!needs_ticks(&running, 1000.0));
    assert_eq!(active_nodes(&running, 500.0), vec![NodeId(7)]);
    assert!(active_nodes(&running, 1000.0).is_empty());

    let paused = script_set(7, timing, Some(0.0), Some(100.0));
    assert!(!needs_ticks(&paused, 500.0));
    assert_eq!(active_nodes(&paused, 500.0), vec![NodeId(7)]);
}
