// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn percent_style_uses_nbsp_before_percent_sign_for_locales() {
    let rows: &[(&str, &str)] = &[
        (
            "new Intl.NumberFormat('de-DE',{style:'percent'}).format(88776655)",
            "8.877.665.500\u{a0}%",
        ),
        (
            "new Intl.NumberFormat('de-DE',{style:'percent'}).format(NaN)+'|'+new Intl.NumberFormat('de-DE',{style:'percent'}).format(Infinity)",
            "NaN\u{a0}%|\u{221e}\u{a0}%",
        ),
        (
            "new Intl.NumberFormat('es-ES',{style:'percent'}).format(88776655)",
            "8.877.665.500\u{a0}%",
        ),
        (
            "new Intl.NumberFormat('de-DE',{style:'percent'}).formatToParts(0.5).map(function(p){return p.type+':'+p.value}).join('|')",
            "integer:50|literal:\u{a0}|percentSign:%",
        ),
        (
            r#"['de-DE','de-AT','de-LU','fr-FR','fr-CA','fr-BE','es-ES','ca-ES','gl-ES','lt-LT','cs-CZ','sk-SK','ro-RO','ru-RU','hr-HR','sl-SI','mk-MK','sv-SE','da-DK','fi-FI','nb-NO','nn-NO','no-NO'].every(function(l){return new Intl.NumberFormat(l,{style:'percent'}).format(88776655).endsWith('\u00a0%')})"#,
            "true",
        ),
        (
            r#"['de-CH','fr-CH','es-MX','es-419','pl-PL','hu-HU','pt-PT','pt-BR','it-IT','nl-NL','en-US'].every(function(l){return !new Intl.NumberFormat(l,{style:'percent'}).format(88776655).endsWith('\u00a0%')})"#,
            "true",
        ),
        (
            "new Intl.NumberFormat('en-US',{style:'percent'}).format(0.25)+'|'+new Intl.NumberFormat('en-US',{style:'percent'}).format(NaN)",
            "25%|NaN%",
        ),
        (
            "new Intl.NumberFormat('de-CH',{style:'percent'}).formatToParts(0.5).map(function(p){return p.type+':'+p.value}).join('|')",
            "integer:50|percentSign:%",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
