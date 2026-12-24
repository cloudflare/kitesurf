// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Installs the observer constructors and prototype methods on the Wind global object.

use wind::host::HostHooks;
use wind::vm::Vm;

use super::common::{
    alloc_ordinary, js_illegal_constructor, js_intersection_observer_ctor,
    js_mutation_observer_ctor, js_performance_observer_ctor, js_reporting_observer_ctor,
    js_resize_observer_ctor, js_undefined_getter,
};
use super::layout::{
    js_empty_take_records, js_intersection_observer_disconnect, js_intersection_observer_observe,
    js_intersection_observer_take_records, js_intersection_observer_unobserve,
    js_intersection_root_get, js_intersection_root_margin_get, js_intersection_thresholds_get,
    js_noop_disconnect, js_noop_observe, js_resize_observer_disconnect, js_resize_observer_observe,
    js_resize_observer_unobserve,
};
use super::mutation::{
    js_mutation_observer_disconnect, js_mutation_observer_observe,
    js_mutation_observer_take_records,
};
use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_js_array, with_state_mut,
};

pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let object_proto = vm.intrinsics.object_proto;
    let mutation_proto = alloc_ordinary(vm, object_proto);
    let resize_proto = alloc_ordinary(vm, object_proto);
    let intersection_proto = alloc_ordinary(vm, object_proto);
    let intersection_entry_proto = alloc_ordinary(vm, object_proto);
    let performance_proto = alloc_ordinary(vm, object_proto);
    let reporting_proto = alloc_ordinary(vm, object_proto);

    with_state_mut(|s| {
        s.protos.mutation_observer = Some(mutation_proto);
        s.protos.resize_observer = Some(resize_proto);
        s.protos.intersection_observer = Some(intersection_proto);
        s.protos.intersection_observer_entry = Some(intersection_entry_proto);
    });

    // MutationObserver.prototype
    install_method(
        vm,
        host,
        mutation_proto,
        "observe",
        js_mutation_observer_observe,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "disconnect",
        js_mutation_observer_disconnect,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "takeRecords",
        js_mutation_observer_take_records,
    );
    install_ctor(
        vm,
        host,
        "MutationObserver",
        mutation_proto,
        js_mutation_observer_ctor,
    );

    // ResizeObserver.prototype
    install_method(
        vm,
        host,
        resize_proto,
        "observe",
        js_resize_observer_observe,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "unobserve",
        js_resize_observer_unobserve,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "disconnect",
        js_resize_observer_disconnect,
    );
    install_ctor(
        vm,
        host,
        "ResizeObserver",
        resize_proto,
        js_resize_observer_ctor,
    );

    // IntersectionObserver.prototype
    install_accessor(
        vm,
        host,
        intersection_proto,
        "root",
        Some(js_intersection_root_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "rootMargin",
        Some(js_intersection_root_margin_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "thresholds",
        Some(js_intersection_thresholds_get),
        None,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "observe",
        js_intersection_observer_observe,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "unobserve",
        js_intersection_observer_unobserve,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "disconnect",
        js_intersection_observer_disconnect,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "takeRecords",
        js_intersection_observer_take_records,
    );
    install_ctor(
        vm,
        host,
        "IntersectionObserver",
        intersection_proto,
        js_intersection_observer_ctor,
    );

    // IntersectionObserverEntry.prototype: `intersectionRatio` and `isIntersecting` are
    // feature-detected by Next.js's bundled intersection-observer polyfill.
    for name in [
        "boundingClientRect",
        "intersectionRect",
        "rootBounds",
        "intersectionRatio",
        "isIntersecting",
        "target",
        "time",
    ] {
        install_accessor(
            vm,
            host,
            intersection_entry_proto,
            name,
            Some(js_undefined_getter),
            None,
        );
    }
    install_ctor(
        vm,
        host,
        "IntersectionObserverEntry",
        intersection_entry_proto,
        js_illegal_constructor,
    );

    // PerformanceObserver.prototype + static supportedEntryTypes
    install_method(vm, host, performance_proto, "observe", js_noop_observe);
    install_method(
        vm,
        host,
        performance_proto,
        "disconnect",
        js_noop_disconnect,
    );
    install_method(
        vm,
        host,
        performance_proto,
        "takeRecords",
        js_empty_take_records,
    );
    let perf_ctor = install_ctor(
        vm,
        host,
        "PerformanceObserver",
        performance_proto,
        js_performance_observer_ctor,
    );
    let supported = make_js_array(vm, host, &[], None);
    install_data(
        vm,
        host,
        perf_ctor,
        "supportedEntryTypes",
        supported,
        false,
        true,
        true,
    );

    // ReportingObserver.prototype
    install_method(vm, host, reporting_proto, "observe", js_noop_observe);
    install_method(vm, host, reporting_proto, "disconnect", js_noop_disconnect);
    install_method(
        vm,
        host,
        reporting_proto,
        "takeRecords",
        js_empty_take_records,
    );
    install_ctor(
        vm,
        host,
        "ReportingObserver",
        reporting_proto,
        js_reporting_observer_ctor,
    );
}
