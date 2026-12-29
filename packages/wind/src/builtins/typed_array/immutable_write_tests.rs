// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

fn run(source: &str) -> String {
    crate::eval_fresh_with_options(source, crate::RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn writes_to_immutable_typed_arrays_are_refused() {
    let rows: &[(&str, &str)] = &[
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable()); ta[0]=7; ta[0]",
            "0",
        ),
        (
            "(function(){\"use strict\";var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable());try{ta[0]=7;return \"no\"}catch(e){return e.name+\":\"+ta[0]}})()",
            "TypeError:0",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable()); [Reflect.set(ta,0,7), ta[0]].join()",
            "false,0",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable()); var calls=0; var v={valueOf:function(){calls++;return 7}}; [Reflect.set(ta,0,v), calls, ta[0]].join()",
            "false,0,0",
        ),
        (
            "(function(){\"use strict\";var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable());try{ta[\"-1\"]=7;return \"no\"}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable()); [Reflect.set(ta,\"-1\",7), Reflect.set(ta,\"1.5\",7), Reflect.set(ta,\"NaN\",7)].join()",
            "false,false,false",
        ),
        (
            "var ta=new BigInt64Array(new ArrayBuffer(8).transferToImmutable()); Reflect.set(ta,0,7n)",
            "false",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4)); ta[0]=7; [ta[0], Reflect.set(ta,0,8), ta[0]].join()",
            "7,true,8",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable(),0,1); Reflect.set(ta,1,7)",
            "false",
        ),
        (
            "var ta=new Int32Array(new ArrayBuffer(4).transferToImmutable()); ta[0]=7; Object.getOwnPropertyDescriptor(ta,\"0\").value",
            "0",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn dataview_set_checks_mutability_before_converting_arguments() {
    let source = "var names=['setInt8','setUint8','setInt16','setUint16','setInt32',\
        'setUint32','setFloat16','setFloat32','setFloat64','setBigInt64','setBigUint64'];\
        var view=new DataView((new ArrayBuffer(8)).transferToImmutable());\
        var calls=[];\
        var offset={valueOf:function(){calls.push('offset');return 0;}};\
        var value={valueOf:function(){calls.push('value');return '1';}};\
        var out=names.map(function(name){calls=[];var threw=false;\
        try{view[name](offset,value)}catch(e){threw=e instanceof TypeError}\
        return name+':'+threw+':'+calls.length});\
        out.push('get:'+view.getUint8(offset)+':'+calls.join(','));\
        out.join('|')";
    let expected = [
        "setInt8:true:0",
        "setUint8:true:0",
        "setInt16:true:0",
        "setUint16:true:0",
        "setInt32:true:0",
        "setUint32:true:0",
        "setFloat16:true:0",
        "setFloat32:true:0",
        "setFloat64:true:0",
        "setBigInt64:true:0",
        "setBigUint64:true:0",
        "get:0:offset",
    ]
    .join("|");
    assert_eq!(run(source), expected);
    assert_eq!(
        run("var calls=[];var view=new DataView(new ArrayBuffer(8));\
             var offset={valueOf:function(){calls.push('offset');return 0;}};\
             var value={valueOf:function(){calls.push('value');return 7;}};\
             view.setUint8(offset,value);\
             [calls.join(','),view.getUint8(0)].join('|')"),
        "offset,value|7"
    );
}
