// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Long conditional and else-if chains in modules, with and without top-level await.

use std::collections::HashMap;
use std::thread;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};

use crate::DefaultHost;
use crate::error::{ErrorKind, JsError};
use crate::module::runtime::{ModuleRuntime, ModuleSource, ModuleSourceLoader};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::get_property;

const SMALL_STACK: usize = 1024 * 1024;
const CHAIN: usize = 15_000;

struct Sources(HashMap<String, String>);

impl ModuleSourceLoader for Sources {
    fn resolve_specifier(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
        _mod_type: Option<&str>,
    ) -> Result<String, JsError> {
        if let Some(rest) = specifier.strip_prefix("./")
            && let Some((dir, _)) = referrer.and_then(|url| url.rsplit_once('/'))
        {
            return Ok(format!("{dir}/{rest}"));
        }
        Ok(specifier.to_owned())
    }

    fn load_source(&mut self, url: &str, _mod_type: Option<&str>) -> Result<ModuleSource, JsError> {
        let text =
            self.0.get(url).cloned().ok_or_else(|| {
                JsError::new(ErrorKind::TypeError, format!("missing module {url}"))
            })?;
        Ok(ModuleSource::Source(text))
    }
}

fn run_module_on_small_stack(source: String) -> Result<String, String> {
    thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(move || {
            let mut realm = Realm::new().map_err(|error| error.to_string())?;
            let mut runtime = ModuleRuntime::new();
            let mut sources = Sources(HashMap::from([("entry".to_owned(), source)]));
            let namespace = runtime
                .load_and_evaluate(&mut realm, &mut sources, "entry")
                .map_err(|error| error.to_string())?;
            let atom = realm.vm.atoms.intern("result");
            let mut host = DefaultHost;
            let value: Value = get_property(&mut realm.vm, &mut host, namespace, atom)
                .map_err(|error| error.to_string())?;
            let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
                .map_err(|error| error.to_string())?;
            let id = text
                .as_string()
                .ok_or_else(|| "module result is not a string".to_owned())?;
            Ok(realm.vm.heap.strings.to_rust_string_lossy(id))
        })
        .expect("spawn small stack thread")
        .join()
        .map_err(|_| "small stack thread panicked".to_owned())?
}

fn module_conditional(with_tla: bool) -> String {
    let mut chain = String::new();
    for i in 0..CHAIN {
        chain.push_str(&format!("x === {i} ? {i} : "));
    }
    chain.push_str("-1");
    let mut source = format!("let x = 14999; export const result = {chain};");
    if with_tla {
        source.push_str(" await 0;");
    }
    source
}

fn module_else_if(with_tla: bool) -> String {
    let mut source = String::from("var x = 14999; var r = -1; if (x === 0) { var r = 0; }");
    for i in 1..CHAIN {
        source.push_str(&format!(" else if (x === {i}) {{ var r = {i}; }}"));
    }
    source.push_str(" export const result = r;");
    if with_tla {
        source.push_str(" await 0;");
    }
    source
}

#[test]
fn module_chains_run_with_and_without_top_level_await() {
    for with_tla in [false, true] {
        for source in [module_conditional(with_tla), module_else_if(with_tla)] {
            assert_eq!(
                run_module_on_small_stack(source),
                Ok("14999".to_owned()),
                "tla={with_tla}"
            );
        }
    }
}
