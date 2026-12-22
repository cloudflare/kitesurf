// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache License 2.0.

fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(crate::eval_fresh(source).expect(source), *expected, "{source}");
    }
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
