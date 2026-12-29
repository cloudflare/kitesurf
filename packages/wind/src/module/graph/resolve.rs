// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iterative ResolveExport so long re-export chains do not recurse on the native stack.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use super::*;

enum Step {
    Return(RawRes),
    Tail(ModuleId, String),
    Star(Vec<ModuleId>),
}

fn import_step(target: Option<ModuleId>, import: &ImportName) -> Step {
    let Some(imported) = target else {
        return Step::Return(Ok(None));
    };
    match import {
        ImportName::Namespace => Step::Return(Ok(Some(rb(imported, BindingName::Namespace)))),
        ImportName::DeferredNamespace => {
            Step::Return(Ok(Some(rb(imported, BindingName::DeferredNamespace))))
        }
        ImportName::Named(name) => Step::Tail(imported, name.clone()),
    }
}

fn local_export_step(record: &CyclicModuleRecord, m: ModuleId, name: &str) -> Option<Step> {
    let local = record
        .info
        .local_exports
        .iter()
        .find_map(|e| (e.0 == name).then_some(e.1))?;
    let imported = record.info.imports.iter().find(|e| e.2 == local);
    let Some((request, import, _)) = imported else {
        return Some(Step::Return(Ok(Some(rb(m, BindingName::Name(local))))));
    };
    Some(import_step(record.target(*request), import))
}

fn indirect_export_step(record: &CyclicModuleRecord, name: &str) -> Option<Step> {
    let entry = record.info.indirect_exports.iter().find(|e| e.0 == name)?;
    Some(import_step(record.target(entry.1), &entry.2))
}

fn star_export_step(record: &CyclicModuleRecord) -> Step {
    let targets = record
        .info
        .star_exports
        .iter()
        .filter_map(|&request| record.target(request))
        .collect();
    Step::Star(targets)
}

fn export_step(graph: &ModuleGraph, m: ModuleId, name: &str) -> Step {
    let record = graph.record(m);
    if let Some(step) = local_export_step(&record, m, name) {
        return step;
    }
    if let Some(step) = indirect_export_step(&record, name) {
        return step;
    }
    if name == "default" {
        return Step::Return(Ok(None));
    }
    star_export_step(&record)
}

pub(super) fn resolve_export_raw(
    graph: &ModuleGraph,
    m: ModuleId,
    name: &str,
    seen: &mut Seen,
) -> RawRes {
    struct Frame {
        name: String,
        targets: Vec<ModuleId>,
        next: usize,
        resolved: Option<ResolvedBinding>,
    }
    let mut frames: Vec<Frame> = Vec::new();
    let mut m = m;
    let mut name = name.to_owned();
    let mut result: RawRes;
    'resolve: loop {
        if !seen.insert((m, name.clone())) {
            result = Ok(None);
        } else {
            let step = export_step(graph, m, &name);
            match step {
                Step::Return(value) => result = value,
                Step::Tail(next_m, next_name) => {
                    m = next_m;
                    name = next_name;
                    continue 'resolve;
                }
                Step::Star(targets) if targets.is_empty() => result = Ok(None),
                Step::Star(targets) => {
                    let first = targets[0];
                    frames.push(Frame {
                        name: name.clone(),
                        targets,
                        next: 1,
                        resolved: None,
                    });
                    m = first;
                    continue 'resolve;
                }
            }
        }
        loop {
            let Some(frame) = frames.last_mut() else {
                return result;
            };
            match &result {
                Err(ResolveFailure::Ambiguous) => return Err(ResolveFailure::Ambiguous),
                Ok(None) => {}
                Ok(Some(binding)) => {
                    let binding = *binding;
                    if frame.resolved.is_some_and(|star| star != binding) {
                        return Err(ResolveFailure::Ambiguous);
                    }
                    frame.resolved = Some(binding);
                }
            }
            if frame.next < frame.targets.len() {
                m = frame.targets[frame.next];
                frame.next += 1;
                name = frame.name.clone();
                continue 'resolve;
            }
            result = Ok(frame.resolved);
            frames.pop();
        }
    }
}
