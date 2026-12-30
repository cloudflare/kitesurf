// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Page-level tests for the form bindings.

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::WaveWindEngine;
use crate::state::{StateGuard, WaveWindHost};

fn page(html: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let metrics = engine.load_page("https://example.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    engine
}

fn eval(engine: &mut WaveWindEngine, source: &str) -> String {
    engine.eval_js(source).expect("eval")
}

#[test]
fn selection_start_counts_utf16_units() {
    let mut engine = page("<input id=i>");
    let got = eval(
        &mut engine,
        "(function(){var i=document.getElementById('i'); i.value='\\u00e9'; i.setSelectionRange(1,1); return i.selectionStart + ',' + i.selectionEnd;})()",
    );
    assert_eq!(got, "1,1");
}

#[test]
fn pattern_mismatch_matches_invalid_selector() {
    let mut engine = page(r#"<input id=p pattern="[0-9]+" value="abc">"#);
    let got = eval(
        &mut engine,
        "(function(){var p=document.getElementById('p'); return p.checkValidity() + ',' + p.matches(':invalid');})()",
    );
    assert_eq!(got, "false,true");
}

#[test]
fn select_length_adds_and_removes_in_linear_time() {
    let mut engine = page("<select id=s></select>");
    let start = Instant::now();
    let got = eval(
        &mut engine,
        "(function(){var s=document.getElementById('s'); s.length=1500; var n=s.options.length; s.length=1000; return n + ',' + s.options.length;})()",
    );
    let elapsed = start.elapsed();
    assert_eq!(got, "1500,1000");
    assert!(
        elapsed < Duration::from_secs(1),
        "select.length took {elapsed:?}"
    );
}

#[test]
fn form_controls_with_form_attribute_is_linear() {
    let mut html = String::from("<form id=f></form>");
    for _ in 0..800 {
        html.push_str(r#"<input name=x form="f">"#);
    }
    let mut engine = page(&html);
    let start = Instant::now();
    let got = eval(
        &mut engine,
        "(function(){var f=document.getElementById('f'); return f.elements.length + ',' + f.elements[700].tagName;})()",
    );
    let elapsed = start.elapsed();
    assert_eq!(got, "800,INPUT");
    assert!(
        elapsed < Duration::from_secs(1),
        "form.elements took {elapsed:?}"
    );
}

#[test]
fn named_controls_have_no_64_item_cap() {
    let mut html = String::from("<form id=f>");
    for k in 0..100 {
        html.push_str(&format!(r#"<input name=x id=n{k}>"#));
    }
    html.push_str("</form>");
    let mut engine = page(&html);
    let got = eval(
        &mut engine,
        "(function(){var f=document.getElementById('f'); var a=f.elements[70]; var b=f.elements.x[70]; var c=f.elements.n99; return [a?a.tagName:'none', b?b.tagName:'none', c?c.tagName:'none'].join(',');})()",
    );
    assert_eq!(got, "INPUT,INPUT,INPUT");
}

#[test]
fn selected_options_have_no_64_item_cap() {
    let mut html = String::from(r#"<select id=s multiple>"#);
    for k in 0..100 {
        html.push_str(&format!(r#"<option selected>o{k}</option>"#));
    }
    html.push_str("</select>");
    let mut engine = page(&html);
    let got = eval(
        &mut engine,
        "(function(){var s=document.getElementById('s'); var o=s.selectedOptions[70]; return s.selectedOptions.length + ',' + (o?o.tagName:'none');})()",
    );
    assert_eq!(got, "100,OPTION");
}

#[test]
fn command_button_click_survives_its_own_removal() {
    let mut engine = page(
        r#"<form id=f><button id=b commandfor=o command=show-popover>x</button><div id=o></div></form>"#,
    );
    let got = eval(
        &mut engine,
        "(function(){var b=document.getElementById('b'); var seen=null; b.addEventListener('click', function(){ seen=this.getAttribute('type'); this.remove(); }); b.click(); return String(seen) + ',' + String(document.getElementById('b'));})()",
    );
    assert_eq!(got, "null,null");
}

#[test]
fn pending_select_event_does_not_fire_in_the_next_page() {
    let mut engine = page("<input id=a>");
    {
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        engine
            .realm
            .vm
            .eval_source(
                "(function(){var i=document.getElementById('a'); i.value='ab'; i.setSelectionRange(1,1); return 1;})()",
                &mut host,
            )
            .expect("schedule select");
    }
    let metrics = engine.load_page(
        "https://example.test/next",
        "<input id=b><script>window.__sel=0; document.getElementById('b').addEventListener('select', function(){ window.__sel++; });</script>",
        &[],
        true,
        false,
    );
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let got = eval(&mut engine, "String(window.__sel)");
    assert_eq!(got, "0");
}

#[test]
fn form_action_urls_use_the_document_base_url() {
    let mut engine = page(
        r#"<head><base href="https://example.test/base/"></head><body><form id=f action="a"><button id=b formaction="b">x</button><input id=i formaction="c"></form></body>"#,
    );
    let got = eval(
        &mut engine,
        "(function(){var f=document.getElementById('f'); return f.action + '|' + document.getElementById('b').formAction + '|' + document.getElementById('i').formAction;})()",
    );
    assert_eq!(
        got,
        "https://example.test/base/a|https://example.test/base/b|https://example.test/base/c"
    );
}

#[test]
fn an_empty_form_action_is_the_page_and_not_the_base_url() {
    let mut engine = page(
        r#"<head><base href="https://base.test/dir/"></head><body><form id=f><button id=b formaction="">x</button><input id=i></form></body>"#,
    );
    let got = eval(
        &mut engine,
        "(function(){var f=document.getElementById('f'); return f.action + '|' + document.getElementById('b').formAction + '|' + document.getElementById('i').formAction;})()",
    );
    assert_eq!(
        got,
        "https://example.test/|https://example.test/|https://example.test/"
    );
}

#[test]
fn pattern_validation_ignores_a_replaced_regexp() {
    let mut engine = page(r#"<input id=h pattern="[0-9]+" value="abc">"#);
    let got = eval(
        &mut engine,
        "(function(){var h=document.getElementById('h'); var Orig=window.RegExp; window.RegExp=function(){ throw new Error('page RegExp'); }; var ok; try { ok=h.checkValidity(); } catch(e) { ok='threw:' + e.message; } window.RegExp=Orig; return String(ok);})()",
    );
    assert_eq!(got, "false");
}

#[test]
fn selection_sync_ignores_replaced_range_and_selection_methods() {
    let mut engine = page(r#"<input id=s value="abcd">"#);
    let got = eval(
        &mut engine,
        r#"(function(){
            var s=document.getElementById('s');
            var calls=[];
            var rp=Range.prototype, sp=Selection.prototype;
            var os=rp.setStart, oe=rp.setEnd, orm=sp.removeAllRanges, oa=sp.addRange;
            rp.setStart=function(){ calls.push('setStart'); return os.apply(this,arguments); };
            rp.setEnd=function(){ calls.push('setEnd'); return oe.apply(this,arguments); };
            sp.removeAllRanges=function(){ calls.push('removeAllRanges'); return orm.apply(this,arguments); };
            sp.addRange=function(){ calls.push('addRange'); return oa.apply(this,arguments); };
            s.focus(); s.setSelectionRange(1,3);
            rp.setStart=os; rp.setEnd=oe; sp.removeAllRanges=orm; sp.addRange=oa;
            return calls.join(',');
        })()"#,
    );
    assert_eq!(got, "");
}

#[test]
fn form_named_getter_matches_chrome() {
    let mut engine = page(
        r#"<form id=f><input id=i name=fieldname><input name="a-b" id=ab><input name=x id=nx><img name=im id=img1 src="data:,"><input name=action id=na><input name=submit id=ns></form><form id=k><input name=length id=nl></form><form id=g><input name=m id=m1><input name=m id=m2></form><form id=j><input id=dup name=a><input id=b name=dup><img id=onlyid src="data:,"><img name=onlyname src="data:,"><div id=div1 name=divname></div><fieldset name=fs id=fsid></fieldset></form>"#,
    );
    let got = eval(
        &mut engine,
        r#"(function(){
            var f=document.getElementById('f');
            var k=document.getElementById('k');
            var g=document.getElementById('g');
            var j=document.getElementById('j');
            return [
                f.fieldname.tagName,
                f['a-b'].tagName,
                f[0].id,
                f.length,
                f.x.id,
                f.im.id,
                f.img1.id,
                f.action.id,
                f.submit.id,
                'x' in f,
                'nope' in f,
                k.length.id,
                g.m.constructor.name + ':' + g.m.length + ':' + g.m[0].id,
                j.dup.constructor.name + ':' + j.dup.length,
                j.onlyid.tagName,
                j.onlyname.tagName,
                j.fs.id,
                j[0].id,
                String(j.div1),
                String(j.divname)
            ].join(',');
        })()"#,
    );
    assert_eq!(
        got,
        "INPUT,INPUT,i,5,nx,img1,img1,na,ns,true,false,nl,RadioNodeList:2:m1,RadioNodeList:2,IMG,IMG,fsid,dup,undefined,undefined"
    );
}

#[test]
fn form_past_names_match_chrome() {
    let mut engine = page(r#"<form id=h><input id=c name=old></form>"#);
    let got = eval(
        &mut engine,
        r#"(function(){
            var h=document.getElementById('h');
            var c=document.getElementById('c');
            var before=h.old && h.old.id;
            c.setAttribute('name','new');
            var afterOld=h.old ? h.old.id : 'none';
            var afterNew=h.new ? h.new.id : 'none';
            c.remove();
            var removedOld=h.old ? 'found' : 'none';
            var removedNew=h.new ? 'found' : 'none';
            return [before, afterOld, afterNew, removedOld, removedNew].join(',');
        })()"#,
    );
    assert_eq!(got, "c,c,c,none,none");
}

#[test]
fn renamed_control_without_prior_lookup_is_not_in_past_names() {
    let mut engine = page(r#"<form id=h><input id=c name=old></form>"#);
    let got = eval(
        &mut engine,
        r#"(function(){
            var h=document.getElementById('h');
            var c=document.getElementById('c');
            c.setAttribute('name','new');
            return String(h.old) + ',' + (h.new ? h.new.id : 'none');
        })()"#,
    );
    assert_eq!(got, "undefined,c");
}

#[test]
fn radio_group_lookups_walk_once_over_2000_radios() {
    let mut html = String::from(r#"<form id=f>"#);
    for k in 0..2000 {
        html.push_str(&format!(
            r#"<input type=radio name=g form="f" id=r{k} required>"#
        ));
    }
    html.push_str("</form>");
    let mut engine = page(&html);
    super::nearest_form_calls(true);
    let got = eval(
        &mut engine,
        "(function(){var r=document.getElementById('r0'); return String(r.checkValidity());})()",
    );
    assert_eq!(got, "false");
    let missing_calls = super::nearest_form_calls(true);
    let got = eval(
        &mut engine,
        "(function(){var r=document.getElementById('r1'); r.checked=true; return String(r.checked);})()",
    );
    assert_eq!(got, "true");
    let uncheck_calls = super::nearest_form_calls(false);
    assert!(
        missing_calls <= 10,
        "radio_group_missing called nearest_form {missing_calls} times"
    );
    assert!(
        uncheck_calls <= 10,
        "uncheck_radio_group called nearest_form {uncheck_calls} times"
    );
}
