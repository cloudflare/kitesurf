use super::*;
use crate::computed::{ExtId, WritingMode};
use crate::cssom::timing::Phase;
use crate::properties::ext::{self, ExtCtx};
use crate::values::calc::EvalContext;

fn style(pairs: &[(&str, &str)]) -> (StylePool, ExtStyle) {
    let limits = StyleLimits::default();
    let eval = EvalContext::default();
    let ctx = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits: &limits,
        writing_mode: WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    let mut pool = StylePool::new();
    let mut rows = Vec::new();
    for (name, text) in pairs {
        let id = lookup_property(name).unwrap();
        let row = ext::row(id).unwrap();
        rows.push((id, ext::parse(row.syntax, text, &mut pool, &ctx).unwrap()));
    }
    rows.sort_by_key(|(id, _)| *id);
    (pool, ExtStyle(rows.into_boxed_slice()))
}

fn rules(src: &str) -> Vec<KeyframesRule> {
    crate::cssom::parse_keyframes(src, &StyleLimits::default())
}

fn key(node: u32) -> ElementKey {
    (NodeId(node), None)
}

fn run(
    set: &mut AnimationSet,
    k: ElementKey,
    rules: &[KeyframesRule],
    values: &(StylePool, ExtStyle),
    now: f64,
) {
    let (pool, ext) = values;
    set.update_css_animations(
        k,
        ext,
        pool,
        |name| rules.iter().find(|r| r.name == name),
        now,
    );
}

fn opacity(set: &AnimationSet, now: f64, base: &str) -> Option<String> {
    set.sample(now, |_, _| Some(base))
        .first()?
        .animations
        .first()
        .map(|(_, text)| text.clone())
}

fn timing() -> Timing {
    Timing {
        delay: 0.0,
        end_delay: 0.0,
        duration: 1000.0,
        iterations: 1.0,
        iteration_start: 0.0,
        direction: Direction::Normal,
        fill: Fill::None,
        easing: Easing::Linear,
    }
}

#[test]
fn css_animation_rules() {
    let r = rules("@keyframes k { from { opacity: 0 } to { opacity: 1 } }");
    let k = key(1);
    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
        ("animation-fill-mode", "forwards"),
    ]);
    let mut set = AnimationSet::default();
    run(&mut set, k, &r, &v, 0.0);
    assert_eq!(opacity(&set, 500.0, "9"), Some("0.5".into()));
    assert_eq!(opacity(&set, 2000.0, "9"), Some("1".into()));
    let a = set.animations().next().unwrap().1;
    let at = a.computed(500.0);
    assert_eq!((at.phase, at.current_iteration), (Phase::Active, Some(0.0)));
    assert_eq!(a.computed(2000.0).phase, Phase::After);

    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "500ms"),
        ("animation-iteration-count", "2"),
        ("animation-direction", "alternate"),
        ("animation-timing-function", "linear"),
    ]);
    let mut set = AnimationSet::default();
    run(&mut set, k, &r, &v, 0.0);
    assert_eq!(opacity(&set, 625.0, "9"), Some("0.75".into()));
    assert_eq!(
        set.animations()
            .next()
            .unwrap()
            .1
            .computed(625.0)
            .current_iteration,
        Some(1.0)
    );

    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-delay", "-500ms"),
        ("animation-timing-function", "linear"),
    ]);
    let mut set = AnimationSet::default();
    run(&mut set, k, &r, &v, 0.0);
    assert_eq!(opacity(&set, 0.0, "9"), Some("0.5".into()));
}

#[test]
fn base_and_per_keyframe_easing() {
    let r = rules("@keyframes k { 50% { opacity: 0.2 } }");
    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
    ]);
    let mut set = AnimationSet::default();
    run(&mut set, key(1), &r, &v, 0.0);
    assert_eq!(opacity(&set, 250.0, "1"), Some("0.6".into()));
    assert_eq!(opacity(&set, 0.0, "1"), Some("1".into()));
    assert_eq!(opacity(&set, 1500.0, "1"), None);

    let r = rules(
        "@keyframes k { from { opacity: 0; animation-composition: add; \
             animation-timing-function: steps(2, jump-start) } to { opacity: 1 } }",
    );
    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
    ]);
    let mut set = AnimationSet::default();
    run(&mut set, key(1), &r, &v, 0.0);
    assert_eq!(opacity(&set, 500.0, "9"), Some("1".into()));
}

#[test]
fn pause_resume_remove_and_script() {
    let r = rules("@keyframes k { from { opacity: 0 } to { opacity: 1 } }");
    let running = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
    ]);
    let paused = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
        ("animation-play-state", "paused"),
    ]);
    let mut set = AnimationSet::default();
    let k = key(1);
    run(&mut set, k, &r, &running, 0.0);
    assert_eq!(opacity(&set, 400.0, "9"), Some("0.4".into()));
    run(&mut set, k, &r, &paused, 400.0);
    assert_eq!(opacity(&set, 900.0, "9"), Some("0.4".into()));
    run(&mut set, k, &r, &running, 900.0);
    assert_eq!(opacity(&set, 1200.0, "9"), Some("0.7".into()));
    let none = style(&[("animation-name", "none")]);
    run(&mut set, k, &r, &none, 1200.0);
    assert!(set.sample(1200.0, |_, _| Some("9")).is_empty());
    assert_eq!(set.animations().count(), 0);

    let mut set = AnimationSet::default();
    let stops = &r[0].stops;
    set.set_script(k, 7, stops, timing(), Some(0.0), None, 1.0);
    assert_eq!(opacity(&set, 250.0, "9"), Some("0.25".into()));
    assert_eq!(set.animations().next().unwrap().1.id, Some(7));
    set.set_script(k, 7, stops, timing(), None, Some(750.0), 1.0);
    assert_eq!(opacity(&set, 999.0, "9"), Some("0.75".into()));
    set.remove_script(k, 7);
    assert!(set.sample(0.0, |_, _| Some("9")).is_empty());
}

#[test]
fn transitions_start_skip_and_reverse() {
    let (pool, v) = style(&[
        ("transition-property", "opacity"),
        ("transition-duration", "1s"),
        ("transition-timing-function", "linear"),
    ]);
    let k = key(3);
    let mut set = AnimationSet::default();
    set.update_transitions(
        k,
        &[(PropertyId::Opacity, "0")],
        &[(PropertyId::Opacity, "1")],
        &v,
        &pool,
        0.0,
    );
    let samples = set.sample(500.0, |_, _| None);
    assert_eq!(
        samples[0].transitions,
        vec![(PropertyId::Opacity, "0.5".to_owned())]
    );
    assert!(samples[0].animations.is_empty());
    let t = set.transitions().next().unwrap().1;
    assert_eq!(
        (t.phase(500.0), t.duration),
        (TransitionPhase::Running, 1000.0)
    );
    let mut other = AnimationSet::default();
    other.update_transitions(
        k,
        &[(PropertyId::Opacity, "0.5")],
        &[(PropertyId::Opacity, "0.5")],
        &v,
        &pool,
        0.0,
    );
    assert!(other.sample(500.0, |_, _| None).is_empty());
    let (pool, none) = style(&[
        ("transition-property", "none"),
        ("transition-duration", "1s"),
    ]);
    let mut set = AnimationSet::default();
    set.update_transitions(
        k,
        &[(PropertyId::Opacity, "0")],
        &[(PropertyId::Opacity, "1")],
        &none,
        &pool,
        0.0,
    );
    assert!(set.sample(500.0, |_, _| None).is_empty());

    let (pool, delayed) = style(&[
        ("transition-property", "opacity"),
        ("transition-duration", "500ms"),
        ("transition-delay", "500ms"),
        ("transition-timing-function", "linear"),
    ]);
    let mut set = AnimationSet::default();
    set.update_transitions(
        k,
        &[(PropertyId::Opacity, "0")],
        &[(PropertyId::Opacity, "1")],
        &delayed,
        &pool,
        0.0,
    );
    assert_eq!(
        set.transitions().next().unwrap().1.phase(250.0),
        TransitionPhase::Pending
    );
    assert_eq!(set.sample(250.0, |_, _| None)[0].transitions[0].1, "0");
    assert!(set.sample(1000.0, |_, _| None).is_empty());

    let mut set = AnimationSet::default();
    set.update_transitions(
        k,
        &[(PropertyId::Opacity, "0")],
        &[(PropertyId::Opacity, "1")],
        &v,
        &pool,
        0.0,
    );
    set.update_transitions(
        k,
        &[(PropertyId::Opacity, "1")],
        &[(PropertyId::Opacity, "0")],
        &v,
        &pool,
        400.0,
    );
    let t = set.transitions().next().unwrap().1;
    assert_eq!((t.start_time, t.duration), (400.0, 400.0));
    assert_eq!(set.sample(400.0, |_, _| None)[0].transitions[0].1, "0.4");
    assert_eq!(set.sample(600.0, |_, _| None)[0].transitions[0].1, "0.2");
}

#[test]
fn remove_node_and_idle_sample() {
    let (pool, v) = style(&[
        ("transition-property", "opacity"),
        ("transition-duration", "1s"),
    ]);
    let mut set = AnimationSet::default();
    let node = NodeId(5);
    for k in [(node, None), (node, Some(PseudoElement::Before))] {
        set.update_transitions(
            k,
            &[(PropertyId::Opacity, "0")],
            &[(PropertyId::Opacity, "1")],
            &v,
            &pool,
            0.0,
        );
    }
    assert_eq!(set.sample(100.0, |_, _| None).len(), 2);
    set.remove_node(node);
    assert!(set.sample(100.0, |_, _| None).is_empty());
    let empty = set.sample(0.0, |_, _| -> Option<&str> { panic!("base called") });
    assert!(empty.is_empty());
}

fn anim(set: &AnimationSet, now: f64, id: PropertyId) -> Option<String> {
    let sample = set.sample(now, |_, _| None);
    let animations = &sample.first()?.animations;
    animations
        .iter()
        .find(|(p, _)| *p == id)
        .map(|(_, t)| t.clone())
}

fn check(set: &AnimationSet, now: f64, id: PropertyId, text: &str) {
    assert_eq!(anim(set, now, id).as_deref(), Some(text));
}

#[test]
fn keyframe_shorthands_expand_and_override() {
    use crate::properties::PropertyId::*;
    let v = style(&[
        ("animation-name", "k"),
        ("animation-duration", "1s"),
        ("animation-timing-function", "linear"),
        ("animation-fill-mode", "forwards"),
    ]);
    let r = rules("@keyframes k { from { margin: 0 10px; background: red; border: 1px solid blue } to { margin: 20px; background: blue; border: 3px dashed red } }");
    let mut set = AnimationSet::default();
    run(&mut set, key(1), &r, &v, 0.0);
    check(&set, 0.0, MarginLeft, "10px");
    check(&set, 500.0, MarginLeft, "15px");
    check(&set, 1000.0, MarginLeft, "20px");
    check(&set, 0.0, BackgroundColor, "red");
    check(&set, 0.0, BorderTopWidth, "1px");
    check(&set, 0.0, BorderTopColor, "blue");
    let r = rules("@keyframes k { from { margin: 0 10px; margin-left: 5px } to { margin-left: 5px; margin: 0 10px } }");
    let mut set = AnimationSet::default();
    run(&mut set, key(1), &r, &v, 0.0);
    check(&set, 0.0, MarginLeft, "5px");
    check(&set, 1000.0, MarginLeft, "10px");
}
