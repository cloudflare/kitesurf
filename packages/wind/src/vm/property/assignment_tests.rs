// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use alloc::format;
use alloc::vec::Vec;

use crate::heap::SlabClass;
use crate::host::{HostHandle, PropDesc};

fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            *expected,
            "{source}"
        );
    }
}

#[test]
fn own_accessors_without_a_setter_refuse_writes() {
    eval_cases(&[
        (
            "(function(){var o={get x(){return 1},get 0(){return 2}};o.x=3;o[0]=3;return [Reflect.set(o,'x',3),Reflect.set(o,0,3),o.x,o[0]].join('|')})()",
            "false|false|1|2",
        ),
        (
            "(function(){'use strict';var o={get x(){return 1},get 0(){return 2}},seen=[];for(var key of ['x',0])try{o[key]=3}catch(e){seen.push(e.name)}return seen.join('|')})()",
            "TypeError|TypeError",
        ),
        (
            "(function(){var hit=[],o={set x(v){hit.push(v)},set 0(v){hit.push(v)}};return [Reflect.set(o,'x',3),Reflect.set(o,0,4),hit].join('|')})()",
            "true|true|3,4",
        ),
    ]);
}

#[test]
fn inherited_setter_and_readonly_prototype_properties() {
    eval_cases(&[
        (
            "(function(){var p={};Object.defineProperty(p,'y',{value:1,writable:false,configurable:true});var o=Object.create(p);o.y=2;return [o.y,o.hasOwnProperty('y'),Reflect.set(o,'y',3),o.hasOwnProperty('y')].join('|')})()",
            "1|false|false|false",
        ),
        (
            "(function(){var p={};Object.defineProperty(p,'y',{value:1,writable:false,configurable:true});var o=Object.create(p);try{(function(){'use strict';o.y=2})();return 'none'}catch(e){return e.name+'|'+o.hasOwnProperty('y')}})()",
            "TypeError|false",
        ),
        (
            "(function(){var sym=Symbol.for('moon'),x={};Object.defineProperty(x,sym,{value:'cheese',writable:false,configurable:true});var y=Object.create(x);y[sym]='portals';var threw=false;try{(function(){'use strict';y[sym]='robots'})()}catch(e){threw=e instanceof TypeError}return [y[sym],y.hasOwnProperty(sym),threw].join('|')})()",
            "cheese|false|true",
        ),
        (
            "(function(){var hit=0;function c(){this.x=3}new c();Object.prototype.__defineSetter__('x',function(){hit++});var o=new c();delete Object.prototype.x;return [hit,o.hasOwnProperty('x'),o.x].join('|')})()",
            "1|false|",
        ),
        (
            "(function(){var hit=0;var a={y:1};function B(){}B.prototype.__defineSetter__('x',function(){hit++});var b=new B();b.y=1;var arr=[a,b];for(var i=0;i<arr.length;i++)arr[i].x=2;return [hit,b.hasOwnProperty('x'),a.x].join('|')})()",
            "1|false|2",
        ),
        (
            "(function(){var f=function(a,b){};Object.defineProperty(Function.prototype,'length',{value:0,writable:false,configurable:true});delete f.length;f.length=12;var r=[f.hasOwnProperty('length'),f.length];delete Function.prototype.length;return r.join('|')})()",
            "false|0",
        ),
        (
            "(function(){var f=Math.sin;delete f.length;var r=[f.hasOwnProperty('length'),f.length];f.length=7;r.push(f.hasOwnProperty('length'),f.length);return r.join('|')})()",
            "false|0|false|0",
        ),
        (
            "(function(){var p={y:1};var o=Object.create(p);o.y=2;return [o.y,o.hasOwnProperty('y'),p.y].join('|')})()",
            "2|true|1",
        ),
        (
            "(function(){var p={};Object.defineProperty(p,'y',{get:function(){return 5},configurable:true});var o=Object.create(p);o.y=2;return [o.y,o.hasOwnProperty('y')].join('|')})()",
            "5|false",
        ),
        (
            "(function(){var p={};Object.defineProperty(p,'y',{get:function(){return 5},set:function(v){this._y=v},configurable:true});var o=Object.create(p);o.y=2;return [o.y,o._y,o.hasOwnProperty('y')].join('|')})()",
            "5|2|false",
        ),
    ]);
}

#[test]
fn array_length_assignment_converts_and_stops_at_nonconfigurable_indices() {
    eval_cases(&[
        (
            "(function(){var c=0;[].length={valueOf:function(){c++;return 1}};return c})()",
            "2",
        ),
        (
            "(function(){var c=0;[].length={toString:function(){c++;return 1},valueOf:null};return c})()",
            "2",
        ),
        (
            "(function(){try{[].length={valueOf:{},toString:{}};return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "(function(){var e;try{[].length={valueOf:function(){throw 'error'}}}catch(x){e=x}return e})()",
            "error",
        ),
        (
            "(function(){var array=[1,2,3],hints=[];var length={};length[Symbol.toPrimitive]=function(h){hints.push(h);Object.defineProperty(array,'length',{writable:false});return 0};try{(function(){'use strict';array.length=length})();return 'none'}catch(e){return e.name+'|'+hints.join(',')+'|'+array.length}})()",
            "TypeError|number,number|3",
        ),
        (
            "(function(){var array=[1,2,3],hints=[];var length={};length[Symbol.toPrimitive]=function(h){hints.push(h);if(hints.length===2)Object.defineProperty(array,'length',{writable:false});return 0};var r=Reflect.set(array,'length',length);return r+'|'+hints.join(',')+'|'+array.length})()",
            "false|number,number|3",
        ),
        (
            "(function(){var a=[];a[987654321]=1;a.length=8;return [987654321 in a,String(a[987654321]),a.length,Object.keys(a).length].join('|')})()",
            "false|undefined|8|0",
        ),
        (
            "(function(){var a=[0,,2,,,5];Object.defineProperty(a,27182818,{value:1,writable:false,configurable:false});Object.defineProperty(a,8675309,{value:2,writable:true,configurable:true});a.length=1;return [a.length,27182818 in a,8675309 in a,0 in a,2 in a].join('|')})()",
            "27182819|true|true|true|true",
        ),
        (
            "(function(){var a=[1,2,3];a.length=2;return [a.length,a.join(','),2 in a].join('|')})()",
            "2|1,2|false",
        ),
        (
            "(function(){var a=[];a.length=3;return [a.length,Object.keys(a).length,0 in a].join('|')})()",
            "3|0|false",
        ),
        (
            "(function(){var a=[1];Object.defineProperty(a,'length',{writable:false});try{(function(){'use strict';a.length=1})();return 'none'}catch(e){return e.name+'|'+Reflect.set(a,'length',1)}})()",
            "TypeError|false",
        ),
    ]);
}

/// A window whose `fetch` has only a getter, or is a writable value, and that accepts writes.
#[derive(Default)]
struct WindowHost {
    writes: Vec<f64>,
    refuse: bool,
    is_value: bool,
}

impl HostHooks<Vm> for WindowHost {
    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        let mut desc = PropDesc::default();
        if self.is_value {
            desc.value = Some(Value::NULL);
            desc.writable = Some(true);
        } else {
            desc.get = Some(Value::UNDEFINED);
        }
        Ok(Some(desc))
    }

    fn host_set_prop(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _receiver: Value,
        _key: Atom,
        value: Value,
    ) -> Result<bool, JsError> {
        self.writes.push(value.as_f64().unwrap_or(f64::NAN));
        Ok(!self.refuse)
    }
}

#[test]
fn global_writes_go_to_the_window_and_heir_writes_stay_on_the_heir() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let window = vm.alloc_host_object(HostHandle::new(5), false);
    let global = vm.global_object.expect("global");
    let mut header = vm.heap.header(global);
    header.proto = window.as_object();
    vm.heap.set_header(global, &header);
    let fetch = vm.intern("fetch");
    let target = Value::from_object(global);
    let mut host = WindowHost::default();

    let write = |vm: &mut Vm, host: &mut WindowHost, target: Value, strict: bool| {
        set_property(vm, host, target, fetch, Value::from_i32(7), strict)
    };
    assert!(write(vm, &mut host, target, true).expect("accepted"));
    assert_eq!(host.writes, [7.0]);

    host.refuse = true;
    assert!(!write(vm, &mut host, target, false).expect("sloppy"));
    assert!(write(vm, &mut host, target, true).is_err());
    assert_eq!(host.writes.len(), 3);

    let child = vm.alloc_plain_object(SlabClass::Class3, ShapeId::EMPTY);
    let child_id = child.as_object().expect("object");
    let mut header = vm.heap.header(child_id);
    header.proto = window.as_object();
    vm.heap.set_header(child_id, &header);
    assert!(write(vm, &mut host, child, true).is_err());
    assert_eq!(host.writes.len(), 3);

    host.is_value = true;
    host.refuse = false;
    assert!(write(vm, &mut host, target, true).expect("global"));
    assert_eq!(host.writes.len(), 4);
    assert!(write(vm, &mut host, child, true).expect("heir"));
    assert_eq!(host.writes.len(), 4);
}

#[test]
fn sparse_element_keys_visit_only_present_indices() {
    let adjacent = "var o = { b: 2 }; var k = 2; o[k] = 3; JSON.stringify(o)";
    assert_eq!(
        crate::eval_fresh(adjacent).expect(adjacent),
        r#"{"2":3,"b":2}"#
    );
    for (index, json) in [
        ("50000", r#"{"50000":1}"#),
        ("400000000", r#"{"400000000":1}"#),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(&format!("var o = {{}}; var k = {index}; o[k] = 1;"))
            .expect("setup");
        // Plain JSON.stringify walks sparse maps directly; a replacer hits own_enumerable_keys.
        // Counting visits on the replacer and Reflect.ownKeys paths avoids any wall-clock check.
        assert_eq!(
            engine.eval_script("JSON.stringify(o)").expect("stringify"),
            json
        );
        let before = crate::counters::total(crate::counters::Event::ElementKeyVisit);
        assert_eq!(
            engine
                .eval_script("JSON.stringify(o, function(_, v) { return v; })")
                .expect("stringify replacer"),
            json
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::ElementKeyVisit).saturating_sub(before),
            1,
            "stringify replacer index={index}"
        );
        let before = crate::counters::total(crate::counters::Event::ElementKeyVisit);
        engine.realm_mut().vm.reset_fuel(1_000);
        assert_eq!(
            engine
                .eval_script("Reflect.ownKeys(o).join(',')")
                .expect("ownKeys"),
            index
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::ElementKeyVisit).saturating_sub(before),
            1,
            "ownKeys index={index}"
        );
    }
}

#[test]
fn a_function_on_the_prototype_chain_protects_its_name() {
    let source = "(() => { const heir = Object.create(function f() {}); heir.name = 'x'; \
        const failed = (() => { 'use strict'; \
            try { Object.create(function g() {}).length = 1 } catch (e) { return e.name } })(); \
        return [heir.name, heir.hasOwnProperty('name'), failed].join() })()";
    assert_eq!(
        crate::eval_fresh(source).expect("eval"),
        "f,false,TypeError"
    );
}

#[test]
fn convert_to_dict_releases_overwritten_inline_properties() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var kept = { a: {}, b: {}, c: 1 }; \
             var refs = [new WeakRef(kept.a), new WeakRef(kept.b)]; \
             delete kept.b; kept.a = null; 0",
        )
        .expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let source = "[kept.a === null, kept.b === undefined, refs[0].deref() === undefined, \
        refs[1].deref() === undefined].join()";
    assert_eq!(
        engine.eval_script(source).expect(source),
        "true,true,true,true"
    );
}
