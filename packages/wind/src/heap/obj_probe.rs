// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::fmt::Write as _;
use rustc_hash::FxHashMap;

use super::super::outside::{PAGE_OF_BUFFERS, ROOMS, SIZES, granules_of};
use super::super::promise::PROMISE_SPILLED;
use super::super::{
    FLAG_SHARED_ELEMENTS, GRANULE_BYTES, Heap, ObjHeader, ObjectKind, PAGE_GRANULES, PAGE_SHIFT,
    SLAB_CLASSES, SlabClass,
};
use crate::atom::Atom;
use crate::compiler::bytecode::ChunkStorage;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

const PROP_BUCKETS: usize = 16; // 0..=12, 13..=16, 17+, dict
const OV_USED_BUCKETS: usize = 15; // 0..=8, 9..=10, 11..=12, 13..=16, 17..=24, 25..=32, 33+
const PROTO_RECORD_TAG: u32 = 0xA5 << 24;

#[derive(Clone, Copy, Default)]
struct PageStats {
    total_pages: usize,
    empty_pages: usize,
    empty_bytes: usize,
    full_pages: usize,
    partial_pages: [usize; 4],
    partial_free: [usize; 4],
}

#[derive(Clone, Copy, Default)]
struct ClassStats {
    live: usize,
    inline_used: usize,
    inline_free: usize,
    ov_bytes: usize,
    props: [usize; PROP_BUCKETS],
}

#[derive(Clone, Copy, Default)]
struct OvSizeStats {
    count: usize,
    used_bytes: usize,
    free_bytes: usize,
}

struct ProtoBucket {
    total: usize,
    wasted_in: usize,
    wasted_ov: usize,
    cell_bytes: usize,
    ov_bytes: usize,
    classes: [usize; SLAB_CLASSES],
    min_props: usize,
    max_props: usize,
    sum_props: usize,
    prop_groups: [usize; 7],
}

#[derive(Default)]
struct Probe {
    tails: usize,
    live_obj: usize,
    live_buf: usize,
    live_count: usize,
    headers: usize,
    inline_used: usize,
    inline_free: usize,
    inline_free_shaped: usize,
    inline_free_dict: usize,
    inline_free_non_ord: usize,
    ov_count: usize,
    ov_used: usize,
    ov_free: usize,
    obj_pages: [PageStats; SLAB_CLASSES],
    buf_pages: PageStats,
    buf_free_by_size: [usize; SIZES],
    classes: [ClassStats; SLAB_CLASSES],
    ov_sizes: [OvSizeStats; SIZES],
    ov_used_hist: [usize; OV_USED_BUCKETS],
    protos: FxHashMap<(ObjectKind, Option<ObjectId>), ProtoBucket>,
    kind_live: [usize; 22],
    kind_cell_bytes: [usize; 22],
    empty_arrays: usize,
    shared_arrays: usize,
    owned_arrays: usize,
    empty_maps: usize,
    slotted_maps: usize,
    empty_sets: usize,
    slotted_sets: usize,
    plain_closures: usize,
    slotted_closures: usize,
    inline_promises: usize,
    slotted_promises: usize,
}

fn fill_bucket(live: usize, cap: usize) -> usize {
    if live * 4 < cap {
        0
    } else if live * 2 < cap {
        1
    } else if live * 4 < cap * 3 {
        2
    } else {
        3
    }
}

fn prop_bucket(count: usize) -> usize {
    if count <= 12 {
        count
    } else if count <= 16 {
        13
    } else {
        14
    }
}

fn ov_used_bucket(used: usize) -> usize {
    match used {
        0..=8 => used,
        9..=10 => 9,
        11..=12 => 10,
        13..=16 => 11,
        17..=24 => 12,
        25..=32 => 13,
        _ => 14,
    }
}

fn proto_prop_group(is_dict: bool, prop_count: usize) -> usize {
    if is_dict {
        return 6;
    }
    match prop_count {
        0 => 0,
        1..=2 => 1,
        3..=4 => 2,
        5..=6 => 3,
        7..=8 => 4,
        _ => 5,
    }
}

fn scan_buffer_pages(heap: &Heap, probe: &mut Probe) {
    let mut free_g = vec![0usize; heap.page_class.len()];
    for (size, &head) in heap.buffers.free.iter().enumerate() {
        let g = granules_of(size);
        let mut next = head as usize;
        while next != 0 {
            free_g[next >> PAGE_SHIFT] += g;
            probe.buf_free_by_size[size] += g * GRANULE_BYTES;
            next = heap.cells[next][0] as u32 as usize;
        }
    }
    for (page, &cls) in heap.page_class.iter().enumerate().skip(1) {
        if cls != PAGE_OF_BUFFERS {
            continue;
        }
        let fg = free_g[page];
        let cap = PAGE_GRANULES as usize;
        let lg = cap.saturating_sub(fg);
        probe.live_buf += lg * GRANULE_BYTES;
        let stats = &mut probe.buf_pages;
        stats.total_pages += 1;
        if lg == 0 {
            stats.empty_pages += 1;
            stats.empty_bytes += fg * GRANULE_BYTES;
        } else if fg == 0 {
            stats.full_pages += 1;
        } else {
            let b = fill_bucket(lg, cap);
            stats.partial_pages[b] += 1;
            stats.partial_free[b] += fg * GRANULE_BYTES;
        }
    }
}

fn scan_object_pages(heap: &Heap, probe: &mut Probe) {
    for (page, &cls) in heap.page_class.iter().enumerate().skip(1) {
        if let Some(class) = SlabClass::from_u8(cls) {
            scan_object_page(heap, page, class, probe);
        }
    }
}

fn scan_object_page(heap: &Heap, page: usize, class: SlabClass, probe: &mut Probe) {
    let stride = class.granules_per_cell();
    let cell_bytes = class.cell_bytes() as usize;
    let cap = (PAGE_GRANULES / stride) as usize;
    probe.tails += (PAGE_GRANULES % stride) as usize * GRANULE_BYTES;
    let first = (page as u32) << PAGE_SHIFT;
    let mut live = 0usize;
    for at in 0..cap {
        let header = heap.read_header_raw(first + at as u32 * stride);
        if header.kind != ObjectKind::Free {
            live += 1;
            record_live_object(heap, class, &header, probe);
        }
    }
    let stats = &mut probe.obj_pages[class.index()];
    stats.total_pages += 1;
    if live == 0 {
        stats.empty_pages += 1;
        stats.empty_bytes += cap * cell_bytes;
    } else if live == cap {
        stats.full_pages += 1;
    } else {
        let b = fill_bucket(live, cap);
        stats.partial_pages[b] += 1;
        stats.partial_free[b] += (cap - live) * cell_bytes;
    }
}

fn classify_inline_free(header: &ObjHeader, is_dict: bool, in_free_b: usize, probe: &mut Probe) {
    if is_dict {
        probe.inline_free_dict += in_free_b;
    } else if header.kind != ObjectKind::Ordinary {
        probe.inline_free_non_ord += in_free_b;
    } else {
        probe.inline_free_shaped += in_free_b;
    }
}

fn record_overflow(
    heap: &Heap,
    header: &ObjHeader,
    cap: usize,
    prop_count: usize,
    probe: &mut Probe,
) -> (usize, usize) {
    let Some(buf) = heap.overflow_of(header) else {
        return (0, 0);
    };
    let sz = buf.size();
    let room = buf.room();
    let used = if header.shape.is_dynamic() {
        prop_count.saturating_sub(cap).min(room)
    } else {
        0
    };
    let free = room - used;
    let used_b = used * 8;
    let ov_b = room * 8;
    let ov_free_b = free * 8;
    probe.ov_count += 1;
    probe.ov_used += used_b;
    probe.ov_free += ov_free_b;
    let stats = &mut probe.ov_sizes[sz];
    stats.count += 1;
    stats.used_bytes += used_b;
    stats.free_bytes += ov_free_b;
    probe.ov_used_hist[ov_used_bucket(used)] += 1;
    (ov_b, ov_free_b)
}

fn record_proto(
    header: &ObjHeader,
    class: SlabClass,
    prop_count: usize,
    in_free_b: usize,
    ov_b: usize,
    ov_free_b: usize,
    probe: &mut Probe,
) {
    let ci = class.index();
    let cell_bytes = class.cell_bytes() as usize;
    let is_dict = header.shape == ShapeId::DICT;
    let bucket = probe
        .protos
        .entry((header.kind, header.proto))
        .or_insert_with(|| ProtoBucket {
            total: 0,
            wasted_in: 0,
            wasted_ov: 0,
            cell_bytes: 0,
            ov_bytes: 0,
            classes: [0; SLAB_CLASSES],
            min_props: usize::MAX,
            max_props: 0,
            sum_props: 0,
            prop_groups: [0; 7],
        });
    bucket.total += 1;
    bucket.wasted_in += in_free_b;
    bucket.wasted_ov += ov_free_b;
    bucket.cell_bytes += cell_bytes;
    bucket.ov_bytes += ov_b;
    bucket.classes[ci] += 1;
    bucket.min_props = bucket.min_props.min(prop_count);
    bucket.max_props = bucket.max_props.max(prop_count);
    bucket.sum_props += prop_count;
    bucket.prop_groups[proto_prop_group(is_dict, prop_count)] += 1;
}

fn record_live_object(heap: &Heap, class: SlabClass, header: &ObjHeader, probe: &mut Probe) {
    let ci = class.index();
    let cell_bytes = class.cell_bytes() as usize;
    let cap = usize::from(class.inline_slots());
    let is_dict = header.shape == ShapeId::DICT;
    let prop_count = if header.shape.is_dynamic() {
        heap.shapes
            .shape(header.shape)
            .map_or(0, |s| usize::from(s.prop_count()))
    } else {
        0
    };
    let in_used = if header.shape.is_dynamic() {
        prop_count.min(cap)
    } else {
        0
    };
    let in_free = cap - in_used;
    let (in_used_b, in_free_b) = (in_used * 8, in_free * 8);
    probe.live_obj += cell_bytes;
    probe.live_count += 1;
    probe.headers += 32;
    probe.inline_used += in_used_b;
    probe.inline_free += in_free_b;
    let ki = header.kind as usize;
    probe.kind_live[ki] += 1;
    probe.kind_cell_bytes[ki] += cell_bytes;
    match header.kind {
        ObjectKind::Array => {
            if header.elements.is_none() {
                probe.empty_arrays += 1;
            } else if header.flags & FLAG_SHARED_ELEMENTS != 0 {
                probe.shared_arrays += 1;
            } else {
                probe.owned_arrays += 1;
            }
        }
        ObjectKind::Map => {
            if header.payload == 0 {
                probe.empty_maps += 1;
            } else {
                probe.slotted_maps += 1;
            }
        }
        ObjectKind::Set => {
            if header.payload == 0 {
                probe.empty_sets += 1;
            } else {
                probe.slotted_sets += 1;
            }
        }
        ObjectKind::Closure => {
            if header.payload as u32 == 0 {
                probe.plain_closures += 1;
            } else {
                probe.slotted_closures += 1;
            }
        }
        ObjectKind::Promise => {
            if header.aux_u32 == PROMISE_SPILLED {
                probe.slotted_promises += 1;
            } else {
                probe.inline_promises += 1;
            }
        }
        _ => {}
    }
    classify_inline_free(header, is_dict, in_free_b, probe);
    let pb = if is_dict { 15 } else { prop_bucket(prop_count) };
    let cs = &mut probe.classes[ci];
    cs.live += 1;
    cs.inline_used += in_used_b;
    cs.inline_free += in_free_b;
    cs.props[pb] += 1;
    let (ov_b, ov_free_b) = record_overflow(heap, header, cap, prop_count, probe);
    probe.classes[ci].ov_bytes += ov_b;
    record_proto(header, class, prop_count, in_free_b, ov_b, ov_free_b, probe);
}

fn own_prop_value(heap: &Heap, id: ObjectId, atom: Atom) -> Option<Value> {
    let header = heap.header(id);
    if header.shape == ShapeId::DICT {
        let dict = heap.dicts.get_raw(header.aux)?;
        return dict.get(atom).map(|entry| entry.value);
    }
    let slot = heap.shapes.lookup(header.shape, atom)?;
    let offset = u32::from(slot.offset);
    let inline_cap = u32::from(header.inline_cap);
    if offset < inline_cap {
        Some(heap.inline_value(id, offset as u8))
    } else {
        heap.outside_value(id, offset - inline_cap)
    }
}

fn push_name(vm: &Vm, atom: Atom, names: &mut Vec<String>) {
    if names.len() == 3 || atom.is_symbol() || atom.is_invalid() {
        return;
    }
    if let Some(name) = vm.atoms.resolve(atom)
        && !name.is_empty()
    {
        names.push(name.to_owned());
    }
}

fn own_key_names(vm: &Vm, id: ObjectId) -> String {
    let header = vm.heap.header(id);
    let mut names = Vec::new();
    if header.shape == ShapeId::DICT {
        if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
            for entry in dict.iter() {
                push_name(vm, entry.atom, &mut names);
                if names.len() == 3 {
                    break;
                }
            }
        }
        return names.join(",");
    }
    let mut cursor = header.shape;
    while cursor.is_dynamic() && names.len() < 3 {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            break;
        };
        push_name(vm, shape.last_atom(), &mut names);
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    names.join(",")
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '=' && c != ',' {
                c
            } else {
                '_'
            }
        })
        .take(36)
        .collect()
}

fn proto_record(vm: &Vm, pid: ObjectId) -> String {
    let word = vm.heap.header(pid).aux_u32;
    if word & (0xFF << 24) != PROTO_RECORD_TAG {
        return "none".to_owned();
    }
    format!(
        "s:{},n:{},l:{}",
        (word >> 8) & 0xFF,
        (word >> 16) & 0xFF,
        word & 0xFF
    )
}

fn constructor_name(vm: &Vm, pid: ObjectId) -> Option<String> {
    let value = own_prop_value(&vm.heap, pid, Atom::CONSTRUCTOR)?;
    let cid = value.as_object()?;
    let ctor_hdr = vm.heap.header(cid);
    if ctor_hdr.kind != ObjectKind::Closure {
        return None;
    }
    let chunk_id = crate::vm::upvalue::closure_chunk_of_id(vm, cid)?;
    let chunk = vm.chunks.get(chunk_id)?;
    let atom = match &chunk.storage {
        ChunkStorage::Resident(b) => b.property_name(),
        ChunkStorage::Swapped(s) => {
            if s.name.is_invalid() {
                s.inferred_name
            } else {
                s.name
            }
        }
        ChunkStorage::Freed(a) => *a,
        ChunkStorage::Lazy(lazy_id) => vm
            .lazy_store
            .entry(*lazy_id)
            .map_or(Atom::INVALID, |e| e.property_name()),
    };
    let name = vm.atoms.resolve(atom)?;
    (!name.is_empty()).then(|| name.to_owned())
}

fn proto_label(vm: &Vm, kind: ObjectKind, proto: Option<ObjectId>) -> (String, String) {
    if kind != ObjectKind::Ordinary {
        return (format!("kind:{kind:?}"), "none".to_owned());
    }
    let Some(pid) = proto else {
        return ("proto:null".to_owned(), "none".to_owned());
    };
    let rec = proto_record(vm, pid);
    if proto == vm.intrinsics.object_proto {
        return ("proto:Object.prototype".to_owned(), rec);
    }
    if let Some(ctor) = constructor_name(vm, pid) {
        return (format!("ctor:{}", sanitize(&ctor)), rec);
    }
    let keys = own_key_names(vm, pid);
    (format!("proto#{}({})", pid.raw(), sanitize(&keys)), rec)
}

fn write_room(heap: &Heap, probe: &Probe, out: &mut String) {
    let cells_cap = heap.cells.capacity() * GRANULE_BYTES;
    let cells_len = heap.cells.len() * GRANULE_BYTES;
    let vec_spare = cells_cap - cells_len;
    let page0 = if heap.page_class.is_empty() {
        0
    } else {
        PAGE_GRANULES as usize * GRANULE_BYTES
    };
    let empty_obj_free: usize = probe.obj_pages.iter().map(|p| p.empty_bytes).sum();
    let partial_obj_free: usize = probe
        .obj_pages
        .iter()
        .map(|p| p.partial_free.iter().sum::<usize>())
        .sum();
    let empty_buf_free = probe.buf_pages.empty_bytes;
    let partial_buf_free: usize = probe.buf_pages.partial_free.iter().sum();
    let real_alloc = heap.live_bytes
        + heap.buffers.bytes
        + page0
        + probe.tails
        + empty_obj_free
        + partial_obj_free
        + empty_buf_free
        + partial_buf_free;
    let room_check = cells_cap.saturating_sub(heap.live_bytes + heap.buffers.bytes) as isize
        - (vec_spare
            + page0
            + probe.tails
            + empty_obj_free
            + partial_obj_free
            + empty_buf_free
            + partial_buf_free) as isize;
    let _ = writeln!(
        out,
        "NAMES\tOBJ_ROOM\tcells_cap={cells_cap} cells_len={cells_len} vec_spare={vec_spare} \
page0={page0} tails={} live_obj={} live_buf={} empty_obj_free={empty_obj_free} \
partial_obj_free={partial_obj_free} empty_buf_free={empty_buf_free} \
partial_buf_free={partial_buf_free} real_alloc={real_alloc} room_check={room_check}",
        probe.tails, probe.live_obj, probe.live_buf
    );
}

fn write_page_stats(out: &mut String, kind: &str, p: &PageStats, sizes: Option<&str>) {
    let _ = write!(
        out,
        "NAMES\tOBJ_PAGES\tkind={kind} total={} empty={}:{} f0_25={}:{} \
f25_50={}:{} f50_75={}:{} f75_100={}:{} full={}",
        p.total_pages,
        p.empty_pages,
        p.empty_bytes,
        p.partial_pages[0],
        p.partial_free[0],
        p.partial_pages[1],
        p.partial_free[1],
        p.partial_pages[2],
        p.partial_free[2],
        p.partial_pages[3],
        p.partial_free[3],
        p.full_pages
    );
    if let Some(sizes) = sizes {
        let _ = write!(out, " free_by_size={sizes}");
    }
    out.push('\n');
}

fn write_pages(probe: &Probe, out: &mut String) {
    for (ci, stats) in probe.obj_pages.iter().enumerate() {
        write_page_stats(out, &format!("c{ci}"), stats, None);
    }
    let sizes: String = (0..SIZES)
        .map(|sz| format!("s{}:{}", usize::from(ROOMS[sz]), probe.buf_free_by_size[sz]))
        .collect::<Vec<_>>()
        .join(",");
    write_page_stats(out, "buf", &probe.buf_pages, Some(&sizes));
}

fn write_slots(heap: &Heap, probe: &Probe, out: &mut String) {
    let obj_check =
        heap.live_bytes as isize - (probe.headers + probe.inline_used + probe.inline_free) as isize;
    let buf_check = heap.buffers.bytes as isize - (probe.ov_used + probe.ov_free) as isize;
    let _ = writeln!(
        out,
        "NAMES\tOBJ_SLOTS\tlive_count={} headers={} inline_used={} inline_free={} \
free_shaped={} free_dict={} free_non_ord={} ov_count={} ov_used={} ov_free={} \
obj_check={obj_check} buf_check={buf_check}",
        probe.live_count,
        probe.headers,
        probe.inline_used,
        probe.inline_free,
        probe.inline_free_shaped,
        probe.inline_free_dict,
        probe.inline_free_non_ord,
        probe.ov_count,
        probe.ov_used,
        probe.ov_free
    );
}

fn write_classes(probe: &Probe, out: &mut String) {
    for (ci, stats) in probe.classes.iter().enumerate() {
        let cell_bytes = SlabClass::from_u8(ci as u8).map_or(0, SlabClass::cell_bytes);
        let _ = write!(
            out,
            "NAMES\tOBJ_CLASS\tclass=c{ci} cell_B={cell_bytes} live={} in_used={} \
in_free={} ov_B={}",
            stats.live, stats.inline_used, stats.inline_free, stats.ov_bytes
        );
        for (i, &count) in stats.props.iter().take(13).enumerate() {
            let _ = write!(out, " p{i}={count}");
        }
        let _ = writeln!(
            out,
            " p13_16={} p17p={} dict={}",
            stats.props[13], stats.props[14], stats.props[15]
        );
    }
}

fn write_overflow(probe: &Probe, out: &mut String) {
    for (sz, stats) in probe.ov_sizes.iter().enumerate() {
        if stats.count == 0 {
            continue;
        }
        let room = usize::from(ROOMS[sz]);
        let total = stats.used_bytes + stats.free_bytes;
        let _ = writeln!(
            out,
            "NAMES\tOBJ_OV\troom={room} count={} total_B={total} used_B={} free_B={}",
            stats.count, stats.used_bytes, stats.free_bytes
        );
    }
}

fn write_overflow_used(probe: &Probe, out: &mut String) {
    let h = &probe.ov_used_hist;
    let _ = writeln!(
        out,
        "NAMES\tOBJ_OV_USED\tu0={} u1={} u2={} u3={} u4={} u5={} u6={} u7={} u8={} \
u9_10={} u11_12={} u13_16={} u17_24={} u25_32={} u33p={}",
        h[0],
        h[1],
        h[2],
        h[3],
        h[4],
        h[5],
        h[6],
        h[7],
        h[8],
        h[9],
        h[10],
        h[11],
        h[12],
        h[13],
        h[14]
    );
}

fn write_protos(vm: &Vm, probe: &Probe, out: &mut String) {
    let mut rows: Vec<_> = probe
        .protos
        .iter()
        .filter(|(_, b)| b.wasted_in + b.wasted_ov > 0)
        .map(|(key, b)| (*key, b))
        .collect();
    rows.sort_by(|a, b| {
        let aw = a.1.wasted_in + a.1.wasted_ov;
        let bw = b.1.wasted_in + b.1.wasted_ov;
        bw.cmp(&aw).then_with(|| b.1.total.cmp(&a.1.total))
    });
    for (i, ((kind, proto), bucket)) in rows.into_iter().take(15).enumerate() {
        let (label, rec) = proto_label(vm, kind, proto);
        let min = if bucket.min_props == usize::MAX {
            0
        } else {
            bucket.min_props
        };
        let avg = if bucket.total == 0 {
            0.0
        } else {
            bucket.sum_props as f64 / bucket.total as f64
        };
        let g = &bucket.prop_groups;
        let _ = writeln!(
            out,
            "NAMES\tOBJ_PROTO\trank={} label={label} rec={rec} total={} wasted_in={} \
wasted_ov={} cell_B={} ov_B={} classes=c0:{},c1:{},c2:{},c3:{},c4:{} min={min} max={} avg={avg:.1} \
p0={} p1_2={} p3_4={} p5_6={} p7_8={} p9p={} dict={}",
            i + 1,
            bucket.total,
            bucket.wasted_in,
            bucket.wasted_ov,
            bucket.cell_bytes,
            bucket.ov_bytes,
            bucket.classes[0],
            bucket.classes[1],
            bucket.classes[2],
            bucket.classes[3],
            bucket.classes[4],
            bucket.max_props,
            g[0],
            g[1],
            g[2],
            g[3],
            g[4],
            g[5],
            g[6]
        );
    }
}

fn write_kinds(probe: &Probe, out: &mut String) {
    for i in 1..22 {
        let kind = ObjectKind::from_u8(i as u8);
        let live = probe.kind_live[i];
        if live == 0 {
            continue;
        }
        let _ = write!(
            out,
            "NAMES\tOBJ_KIND\tkind={kind:?} live={live} cell_B={}",
            probe.kind_cell_bytes[i]
        );
        match kind {
            ObjectKind::Array => {
                let _ = write!(
                    out,
                    " empty={} owned={} shared={}",
                    probe.empty_arrays, probe.owned_arrays, probe.shared_arrays
                );
            }
            ObjectKind::Map => {
                let _ = write!(
                    out,
                    " empty={} slotted={}",
                    probe.empty_maps, probe.slotted_maps
                );
            }
            ObjectKind::Set => {
                let _ = write!(
                    out,
                    " empty={} slotted={}",
                    probe.empty_sets, probe.slotted_sets
                );
            }
            ObjectKind::Closure => {
                let _ = write!(
                    out,
                    " plain={} slotted={}",
                    probe.plain_closures, probe.slotted_closures
                );
            }
            ObjectKind::Promise => {
                let _ = write!(
                    out,
                    " inline={} slotted={}",
                    probe.inline_promises, probe.slotted_promises
                );
            }
            _ => {}
        }
        out.push('\n');
    }
}

pub(crate) fn array_counts(heap: &Heap) -> (usize, usize) {
    let mut probe = Probe::default();
    scan_object_pages(heap, &mut probe);
    (probe.empty_arrays, probe.shared_arrays)
}

pub(crate) fn format_obj_parts(vm: &Vm) -> String {
    let heap = &vm.heap;
    let mut probe = Probe::default();
    scan_object_pages(heap, &mut probe);
    scan_buffer_pages(heap, &mut probe);
    let mut out = String::new();
    write_room(heap, &probe, &mut out);
    write_pages(&probe, &mut out);
    write_slots(heap, &probe, &mut out);
    write_classes(&probe, &mut out);
    write_overflow(&probe, &mut out);
    write_overflow_used(&probe, &mut out);
    write_kinds(&probe, &mut out);
    write_protos(vm, &probe, &mut out);
    if out.ends_with('\n') {
        out.pop();
    }
    out
}
