// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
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
