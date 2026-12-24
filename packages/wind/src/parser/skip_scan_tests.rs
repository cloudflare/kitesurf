// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

fn invoked(source: &str) -> bool {
    let close = source.find('}').expect("brace") + 1;
    is_immediately_invoked(source, close)
}

#[test]
fn immediate_call_shapes_and_negatives() {
    for source in [
        "function(){}()",
        "function(){}.call(null)",
        "function(){}.apply(null, [])",
        "function(){}.bind(null)()",
        "(function(){})()",
        "(0, function(){})()",
        "(function(){}).call(null)",
        "function(){} /* c */ ()",
        "function(){} // c\n()",
    ] {
        assert!(invoked(source), "source {source}");
    }
    for source in [
        "function f(){}; f();",
        "const f = function(){}; return f;",
        "function(){}",
        "function(){}.callback()",
    ] {
        assert!(!invoked(source), "source {source}");
    }
}
