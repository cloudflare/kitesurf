// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text layout rules: hanging indent, wrap style, full-width transform and punctuation trim.

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, id: &str) -> [f32; 4] {
    let node = dom.query_selector(&format!("#{id}")).expect("selector") as u32;
    let (x, y, width, height) = dom.test_get_inline_aware_rect(node);
    [x, y, width, height]
}

fn near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.6, "{what}: got {got}, want {want}");
}

#[test]
fn hanging_indent_offsets_the_lines_after_the_first() {
    let dom = document(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}</style>\
         <div id=a style='width:160px;text-indent:20px hanging'>alpha beta gamma delta epsilon</div>\
         <div id=b style='width:120px;text-indent:20px hanging'>alpha beta gamma delta epsilon</div>\
         <div id=c style='width:160px;text-indent:20px'>alpha beta gamma delta epsilon</div>\
         <div id=d style='width:160px;text-indent:20px hanging each-line'>alpha beta gamma delta epsilon</div>",
    );
    near(rect(&dom, "a")[3], 40.0, "hanging at 160");
    near(rect(&dom, "b")[3], 80.0, "hanging at 120");
    near(rect(&dom, "c")[3], 60.0, "plain indent");
    near(rect(&dom, "d")[3], 40.0, "hanging each-line");
}

#[test]
fn balance_and_pretty_redistribute_words_without_changing_line_count() {
    let dom = document(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}\
         div{width:160px;display:flow-root}span{display:inline-block}</style>\
         <div id=bal style='text-wrap:balance'><span id=b1>alpha</span> <span id=b2>beta</span> \
         <span id=b3>gamma</span> <span id=b4>delta</span> <span id=b5>epsilon</span> <span id=b6>zeta</span></div>\
         <div id=pret style='text-wrap:pretty'><span id=p1>alpha</span> <span id=p2>beta</span> \
         <span id=p3>gamma</span> <span id=p4>delta</span> <span id=p5>epsilon</span> <span id=p6>zeta</span></div>\
         <div id=greedy><span id=g1>alpha</span> <span id=g2>beta</span> <span id=g3>gamma</span> \
         <span id=g4>delta</span> <span id=g5>epsilon</span> <span id=g6>zeta</span></div>\
         <div id=bal7 style='text-wrap:balance'><span id=q1>aaa</span> <span id=q2>bbbb</span> \
         <span id=q3>cc</span> <span id=q4>ddddd</span> <span id=q5>ee</span> <span id=q6>fff</span> \
         <span id=q7>gggg</span></div>\
         <div id=pret8 style='text-wrap:pretty'><span id=r1>aaa</span> <span id=r2>bbbb</span> \
         <span id=r3>cc</span> <span id=r4>ddddd</span> <span id=r5>ee</span> <span id=r6>fff</span> \
         <span id=r7>gggg</span> <span id=r8>hh</span></div>\
         <div id=pret10 style='text-wrap:pretty'><span id=s1>aaa</span> <span id=s2>bbbb</span> \
         <span id=s3>cc</span> <span id=s4>ddddd</span> <span id=s5>ee</span> <span id=s6>fff</span> \
         <span id=s7>gggg</span> <span id=s8>hh</span> <span id=s9>iii</span> <span id=s10>jjjjj</span></div>",
    );
    let line = |container: &str, id: &str| {
        let top = rect(&dom, container)[1];
        (rect(&dom, id)[1] - top) / 20.0
    };
    for id in ["b1", "b2", "b3", "b4", "b5", "b6"] {
        let want = match id {
            "b1" | "b2" => 0.0,
            "b3" | "b4" => 1.0,
            _ => 2.0,
        };
        near(line("bal", id), want, id);
    }
    for id in ["p1", "p2", "p3", "p4", "p5", "p6"] {
        let want = match id {
            "p1" | "p2" => 0.0,
            "p3" | "p4" => 1.0,
            _ => 2.0,
        };
        near(line("pret", id), want, id);
    }
    for (id, want) in [
        ("g1", 0.0),
        ("g2", 0.0),
        ("g3", 0.0),
        ("g4", 1.0),
        ("g5", 1.0),
        ("g6", 2.0),
    ] {
        near(line("greedy", id), want, id);
    }
    for (id, want) in [
        ("q1", 0.0),
        ("q2", 0.0),
        ("q3", 1.0),
        ("q4", 1.0),
        ("q5", 1.0),
        ("q6", 2.0),
        ("q7", 2.0),
    ] {
        near(line("bal7", id), want, id);
    }
    for (id, want) in [
        ("r1", 0.0),
        ("r2", 0.0),
        ("r3", 0.0),
        ("r4", 1.0),
        ("r5", 1.0),
        ("r6", 1.0),
        ("r7", 2.0),
        ("r8", 2.0),
    ] {
        near(line("pret8", id), want, id);
    }
    for (id, want) in [
        ("s1", 0.0),
        ("s2", 0.0),
        ("s3", 1.0),
        ("s4", 1.0),
        ("s5", 1.0),
        ("s6", 2.0),
        ("s7", 2.0),
        ("s8", 2.0),
        ("s9", 3.0),
        ("s10", 3.0),
    ] {
        near(line("pret10", id), want, id);
    }
}

#[test]
fn full_width_is_not_a_supported_text_transform() {
    let dom = document(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}</style>\
         <span id=plain>abc</span><span id=full style='text-transform:full-width'>abc</span>\
         <span id=upper style='text-transform:uppercase'>abc</span>\
         <span id=upper_lit>ABC</span>",
    );
    near(rect(&dom, "plain")[2], 28.8, "plain");
    near(rect(&dom, "full")[2], 28.8, "full-width ignored");
    near(
        rect(&dom, "upper")[2],
        rect(&dom, "upper_lit")[2],
        "uppercase still applies",
    );
}

#[test]
fn adjacent_fullwidth_punctuation_shares_half_an_em() {
    let dom = document(
        "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}</style>\
         <span id=four>，，，，</span><br>\
         <span id=all style='text-spacing-trim:space-all'>，，，，</span><br>\
         <span id=pair>，，</span><br>\
         <span id=open>（（</span><br>\
         <span id=clop>，（</span><br>\
         <span id=stop>！？</span><br>\
         <span id=blank>）　（</span><br>\
         <span id=dots>）・：（</span><br>\
         <span id=dotcl>・）</span><br>\
         <span id=low>〟　〝</span><br>\
         <span id=dotop>：（</span><br>\
         <span id=cldot>」・「</span><br>\
         <span id=opdot>（：」</span>\
         <div id=narrow style='width:16px;display:flow-root'>\
         <span id=n1>，</span><span id=n2>（</span></div>",
    );
    near(rect(&dom, "four")[2], 40.0, "four commas");
    near(rect(&dom, "all")[2], 64.0, "space-all");
    near(rect(&dom, "pair")[2], 24.0, "two commas");
    near(rect(&dom, "open")[2], 24.0, "two opening marks");
    near(rect(&dom, "clop")[2], 24.0, "closing then opening");
    near(rect(&dom, "stop")[2], 32.0, "stops do not trim");
    near(
        rect(&dom, "blank")[2],
        32.0,
        "marks around an ideographic space",
    );
    near(
        rect(&dom, "dots")[2],
        48.0,
        "marks around a dot and a colon",
    );
    near(rect(&dom, "dotcl")[2], 32.0, "a closing mark after a dot");
    near(rect(&dom, "low")[2], 32.0, "low quotes");
    near(rect(&dom, "dotop")[2], 24.0, "colon then opening");
    near(rect(&dom, "cldot")[2], 32.0, "middle dot between brackets");
    near(rect(&dom, "opdot")[2], 48.0, "colon inside brackets");
    near(rect(&dom, "n1")[2], 16.0, "line end keeps its width");
    near(rect(&dom, "n2")[2], 16.0, "line start keeps its width");
    assert!(
        rect(&dom, "n2")[1] > rect(&dom, "n1")[1],
        "the pair broke across lines"
    );
}
