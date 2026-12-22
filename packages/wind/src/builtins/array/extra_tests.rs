// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::eval_fresh;

#[test]
fn map_constructs_species_before_applying_materialize_cap() {
    let rows: &[(&str, &str)] = &[
        (
            "var proxy = new Proxy([], { get(t, property) { if (property === \"length\") return Infinity; function fake(length) { throw new Error(\"invoked:\" + length) } fake[Symbol.species] = fake; return fake } }); try { Array.prototype.map.call(proxy, function(){}) } catch (e) { e.message }",
            "invoked:9007199254740991",
        ),
        (
            "try { Array.prototype.map.call({length: Infinity}, function(){}) } catch (e) { e.constructor.name }",
            "RangeError",
        ),
        (
            "[1,2,3].map(function(x){ return x * 2 }).join(\",\")",
            "2,4,6",
        ),
        (
            "var a = [1,2]; a.constructor = { [Symbol.species]: function(n){ return { length: n, n: n } } }; var r = a.map(function(x){ return x }); r.n + \":\" + r.length",
            "2:2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(
            eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
            *expected,
            "{source}"
        );
    }
}
