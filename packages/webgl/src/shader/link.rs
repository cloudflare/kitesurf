// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Program linker matching vertex outputs to fragment inputs, attributes, and uniforms.
//! The linker owns the final slot layout: attribute locations become `location * 4 + comp`
//! vertex input slots, varyings are compacted into `0..total_varying_slots`, and vertex
//! `StoreOutput` slots are shifted past `vert_out::VARYING_BASE`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::shader::ir::{
    builtin_id, invariant_builtin, vert_out, AttribDesc, CompiledShader, GlType, Op, Precision,
    RawShader, ShaderReflection, ShaderStage, TrivialFragment, UniformDesc, VaryingDesc,
    MAX_VARYING_SLOTS,
};
use crate::shader::opt;

/// Maximum vertex attribute locations WebGL guarantees.
const MAX_ATTRIB_LOCATIONS: u32 = 16;

/// Default-block uniform limits reported by `gl.getParameter`.
const MAX_VERTEX_UNIFORM_VECTORS: u32 = 256;
const MAX_FRAGMENT_UNIFORM_VECTORS: u32 = 224;
const MAX_VARYING_VECTORS: u32 = (MAX_VARYING_SLOTS / 4) as u32;

/// One variable's grid footprint: rows tall and columns wide in the 4-column pack.
#[derive(Clone, Copy)]
struct PackVar {
    rows: u32,
    cols: u32,
}

/// GLES Appendix A.7 packing shape: rows tall and columns wide per element.
fn packing_shape(ty: GlType) -> (u32, u32) {
    match ty {
        GlType::Vec2 | GlType::IVec2 | GlType::UVec2 | GlType::BVec2 => (1, 2),
        GlType::Vec3 | GlType::IVec3 | GlType::UVec3 | GlType::BVec3 => (1, 3),
        GlType::Vec4 | GlType::IVec4 | GlType::UVec4 | GlType::BVec4 => (1, 4),
        GlType::Mat2 => (2, 4),
        GlType::Mat3 | GlType::Mat2x3 | GlType::Mat3x2 => (3, 3),
        GlType::Mat4 | GlType::Mat2x4 | GlType::Mat3x4 | GlType::Mat4x2 | GlType::Mat4x3 => (4, 4),
        _ => (1, 1),
    }
}

fn uniform_pack_vars(uniforms: &[UniformDesc]) -> Vec<PackVar> {
    uniforms
        .iter()
        .filter(|u| u.block_name.is_none() && !u.is_std140)
        .map(|u| {
            let (rows, cols) = packing_shape(u.ty);
            PackVar {
                rows: rows.saturating_mul(u.array_len.max(1)),
                cols,
            }
        })
        .collect()
}

fn varying_pack_vars(varyings: &[VaryingDesc]) -> Vec<PackVar> {
    varyings
        .iter()
        .filter(|v| v.active)
        .map(|v| {
            let (rows, cols) = packing_shape(v.ty);
            PackVar {
                rows: rows.saturating_mul(v.array_len.max(1)),
                cols,
            }
        })
        .collect()
}

/// Fits variables into a `max_rows` by 4 grid using the Appendix A.7 packing order.
fn pack_rows(vars: impl IntoIterator<Item = PackVar>, max_rows: u32) -> bool {
    let mut vars: Vec<PackVar> = vars.into_iter().collect();
    crate::keyed_sort::sort_by_u64_key(&mut vars, |v| {
        (u64::from(u32::MAX - v.cols) << 32) | u64::from(u32::MAX - v.rows)
    });
    let max_rows = max_rows as usize;
    let mut grid = vec![0u8; max_rows];
    for var in vars {
        let height = var.rows as usize;
        let cols = var.cols as usize;
        if height == 0 {
            continue;
        }
        if height > max_rows || cols == 0 || cols > 4 {
            return false;
        }
        let mut best: Option<(usize, usize, usize)> = None;
        for start_col in 0..=(4 - cols) {
            let mask = (((1u16 << cols) - 1) << start_col) as u8;
            let mut run_start = 0usize;
            let mut row = 0usize;
            while row <= max_rows {
                let free = row < max_rows && (grid[row] & mask) == 0;
                if free {
                    row += 1;
                    continue;
                }
                let run = row - run_start;
                if run >= height && best.is_none_or(|(best_len, ..)| run < best_len) {
                    best = Some((run, run_start, start_col));
                }
                run_start = row + 1;
                row += 1;
            }
        }
        let Some((_, start_row, start_col)) = best else {
            return false;
        };
        let mask = (((1u16 << cols) - 1) << start_col) as u8;
        for slot in grid.iter_mut().skip(start_row).take(height) {
            *slot |= mask;
        }
    }
    true
}

fn check_packing(vs: &RawShader, fs: &RawShader, err: &mut String) -> bool {
    if !pack_rows(
        uniform_pack_vars(&vs.reflection.uniforms),
        MAX_VERTEX_UNIFORM_VECTORS,
    ) {
        err.clear();
        err.push_str("vertex shader uses too many uniform vectors");
        return false;
    }
    if !pack_rows(
        uniform_pack_vars(&fs.reflection.uniforms),
        MAX_FRAGMENT_UNIFORM_VECTORS,
    ) {
        err.clear();
        err.push_str("fragment shader uses too many uniform vectors");
        return false;
    }
    if !pack_rows(
        varying_pack_vars(&vs.reflection.varyings),
        MAX_VARYING_VECTORS,
    ) {
        err.clear();
        err.push_str("vertex shader uses too many varying vectors");
        return false;
    }
    if !pack_rows(
        varying_pack_vars(&fs.reflection.varyings),
        MAX_VARYING_VECTORS,
    ) {
        err.clear();
        err.push_str("fragment shader uses too many varying vectors");
        return false;
    }
    true
}

/// Writes `prefix + name + suffix` to `err` and returns `false` for a failed link step.
#[inline(never)]
fn set_error_named(err: &mut String, prefix: &str, name: &str, suffix: &str) -> bool {
    err.clear();
    err.push_str(prefix);
    err.push_str(name);
    err.push_str(suffix);
    false
}

/// Writes an attribute location-range error to `err` and returns `false`.
#[inline(never)]
fn fail_attribute_range(err: &mut String, name: &str, location: u32, count: u32) -> bool {
    err.clear();
    let _ = write!(
        err,
        "attribute '{}' location {location} is out of range for {count} location(s)",
        name
    );
    false
}

/// Writes a duplicate attribute location error to `err` and returns `false`.
#[inline(never)]
fn fail_shared_location(err: &mut String, location: u32) -> bool {
    err.clear();
    let _ = write!(err, "two attributes share location {location}");
    false
}

/// Writes a bound attribute location-range error to `err` and returns `false`.
#[inline(never)]
fn fail_bound_range(err: &mut String, name: &str, location: u32, count: u32) -> bool {
    err.clear();
    let _ = write!(
        err,
        "bindAttribLocation('{name}') location {location} is out of range for {count} location(s)"
    );
    false
}

/// Writes a bound attribute location-taken error to `err` and returns `false`.
#[inline(never)]
fn fail_bound_taken(err: &mut String, name: &str, location: u32) -> bool {
    err.clear();
    let _ = write!(
        err,
        "bindAttribLocation('{name}') location {location} is already taken"
    );
    false
}

/// Writes a varying type-mismatch error to `err` and returns `false`.
#[inline(never)]
fn fail_varying_type(err: &mut String, name: &str, v_ty: GlType, f_ty: GlType) -> bool {
    err.clear();
    let _ = write!(
        err,
        "varying '{}' is {:?} in the vertex shader but {:?} in the fragment shader",
        name, v_ty, f_ty
    );
    false
}

/// Writes a varying invariance mismatch error to `err` and returns `false`.
#[inline(never)]
fn fail_varying_invariance(err: &mut String, name: &str) -> bool {
    err.clear();
    let _ = write!(
        err,
        "varying '{}' must be invariant in both shaders or neither",
        name
    );
    false
}

/// Writes a builtin invariant pairing error to `err` and returns `false`.
#[inline(never)]
fn fail_builtin_invariance(err: &mut String, fragment: &str, vertex: &str) -> bool {
    err.clear();
    let _ = write!(
        err,
        "invariant {fragment} requires invariant {vertex} in the vertex shader"
    );
    false
}

/// Writes a too-many-varying-slots error to `err` and returns `false`.
#[inline(never)]
fn fail_varying_slots(err: &mut String) -> bool {
    err.clear();
    let _ = write!(
        err,
        "varyings need more than {MAX_VARYING_SLOTS} scalar slots"
    );
    false
}

/// An empty stage used to construct a `LinkedProgram` without a large stack temporary.
fn empty_shader() -> RawShader {
    RawShader {
        stage: ShaderStage::Vertex,
        ops: Vec::new(),
        num_regs: 0,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        one_reg: 0,
        reflection: ShaderReflection::default(),
    }
}

/// One varying present in both stages, after compaction.
#[derive(Clone, Debug)]
pub struct LinkedVarying {
    pub name: String,
    pub ty: GlType,
    pub array_len: u32,
    pub flat: bool,
    pub vs_slot: u16,
    pub fs_slot: u16,
    pub scalar_count: u16,
}

/// One uniform merged across both stages.
#[derive(Clone, Debug)]
pub struct LinkedUniform {
    pub name: String,
    pub ty: GlType,
    pub array_len: u32,
    /// True when the declaration wrote `[N]`, even for `N == 1`.
    pub is_array: bool,
    pub vs_offset: Option<u16>,
    pub fs_offset: Option<u16>,
    pub vs_sampler: Option<u8>,
    pub fs_sampler: Option<u8>,
    pub block_name: Option<String>,
    /// std140 element stride in `f32` slots for a block array; `0` means packed.
    pub array_stride: u16,
    /// std140 matrix vector stride in bytes (`16` for std140 matrices, `0` otherwise).
    pub matrix_stride: u32,
    /// True when a std140 matrix member is stored row-major.
    pub is_row_major: bool,
    /// Padded std140 byte size of the owning uniform block (`0` outside blocks).
    pub block_data_size: u32,
    /// True when the uniform is a `std140` uniform-block member.
    pub is_std140: bool,
    /// Resolved precision, compared across stages during linking.
    pub precision: Option<Precision>,
}

/// One active uniform block of a linked program, including instance-array elements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedUniformBlock {
    /// Block name (`Block` or `Block[i]` for an instance array element).
    pub name: String,
    /// Padded std140 byte size of one block instance.
    pub data_size: u32,
    /// Indices into `LinkedProgram::uniforms` of this block's active members.
    pub active_uniform_indices: Vec<u32>,
    /// First stage uniform slot of this block when referenced by the vertex stage.
    pub vs_base: Option<u16>,
    /// First stage uniform slot of this block when referenced by the fragment stage.
    pub fs_base: Option<u16>,
}

/// One vertex attribute with its final location.
#[derive(Clone, Debug)]
pub struct LinkedAttrib {
    pub name: String,
    pub ty: GlType,
    pub location: u32,
    pub vs_slot: u16,
    /// Built-in inputs (`gl_VertexID`, `gl_InstanceID`) count as active attributes but have no
    /// bindable location and no vertex attribute slot.
    pub builtin: bool,
}

/// A linked program: both stages with rewritten slot indices plus merged reflection.
#[derive(Clone, Debug)]
pub struct LinkedProgram {
    pub vs: RawShader,
    pub fs: RawShader,
    pub attributes: Vec<LinkedAttrib>,
    pub uniforms: Vec<LinkedUniform>,
    pub varyings: Vec<LinkedVarying>,
    pub total_varying_slots: u16,
    pub vs_uniform_f32s: u16,
    pub fs_uniform_f32s: u16,
    /// Bit `i` is set when varying scalar slot `i` uses flat interpolation.
    pub flat_varying_mask: u64,
}

impl LinkedProgram {
    /// Active uniform blocks in declaration order, with their std140 sizes and member lists.
    pub fn uniform_blocks(&self) -> Vec<LinkedUniformBlock> {
        uniform_blocks(&self.uniforms)
    }
}

/// Active uniform blocks for a linked uniform list, in declaration order.
pub fn uniform_blocks(uniforms: &[LinkedUniform]) -> Vec<LinkedUniformBlock> {
    let mut blocks: Vec<LinkedUniformBlock> = Vec::new();
    for (index, uniform) in uniforms.iter().enumerate() {
        let Some(name) = &uniform.block_name else {
            continue;
        };
        let block_index = match blocks.iter().position(|block| &block.name == name) {
            Some(index) => index,
            None => {
                blocks.push(LinkedUniformBlock {
                    name: name.clone(),
                    data_size: uniform.block_data_size,
                    active_uniform_indices: Vec::new(),
                    vs_base: None,
                    fs_base: None,
                });
                blocks.len() - 1
            }
        };
        let block = &mut blocks[block_index];
        block.active_uniform_indices.push(index as u32);
        if let Some(offset) = uniform.vs_offset {
            block.vs_base = Some(block.vs_base.map_or(offset, |base| base.min(offset)));
        }
        if let Some(offset) = uniform.fs_offset {
            block.fs_base = Some(block.fs_base.map_or(offset, |base| base.min(offset)));
        }
    }
    blocks
}

/// Links a vertex and fragment stage.
pub fn link_raw(
    vs: RawShader,
    fs: RawShader,
    bound_attribs: &[(String, u32)],
) -> Result<LinkedProgram, String> {
    link_raw_capturing(vs, fs, bound_attribs, &[])
}

/// Links a vertex and fragment stage, keeping the vertex outputs `transform_feedback_varyings`
/// captures even when the fragment stage never reads them.
#[optimize(size)]
pub fn link_raw_capturing(
    vs: RawShader,
    fs: RawShader,
    bound_attribs: &[(String, u32)],
    transform_feedback_varyings: &[String],
) -> Result<LinkedProgram, String> {
    let mut program = Box::new(LinkedProgram {
        vs_uniform_f32s: 0,
        fs_uniform_f32s: 0,
        vs: empty_shader(),
        fs: empty_shader(),
        attributes: Vec::new(),
        uniforms: Vec::new(),
        varyings: Vec::new(),
        total_varying_slots: 0,
        flat_varying_mask: 0,
    });
    // Replacing the empty defaults and forgetting them drops no heap state and lets LLVM
    // write both stages straight into the boxed program.
    core::mem::forget(core::mem::replace(&mut program.vs, vs));
    core::mem::forget(core::mem::replace(&mut program.fs, fs));
    let mut error = Box::new(String::new());
    let mut ok = true;
    if program.vs.stage != ShaderStage::Vertex {
        error.push_str("the first stage must be a vertex shader");
        ok = false;
    } else if program.fs.stage != ShaderStage::Fragment {
        error.push_str("the second stage must be a fragment shader");
        ok = false;
    } else if program.vs.reflection.glsl_version != program.fs.reflection.glsl_version {
        error.push_str("vertex and fragment shaders use different GLSL ES versions");
        ok = false;
    }
    if ok {
        ok = link_attributes(
            &mut program.vs,
            bound_attribs,
            &mut program.attributes,
            &mut error,
        );
    }
    if ok {
        ok = check_packing(&program.vs, &program.fs, &mut error);
    }
    if ok {
        ok = link_varyings(
            &mut program.vs,
            &mut program.fs,
            &mut program.varyings,
            &mut program.total_varying_slots,
            &mut program.flat_varying_mask,
            transform_feedback_varyings,
            &mut error,
        );
    }
    if ok {
        ok = link_builtin_invariance(&program.vs, &program.fs, &mut error);
    }
    if ok {
        prune_unread_varyings(
            &mut program.vs,
            &mut program.fs,
            &mut program.varyings,
            &mut program.total_varying_slots,
            &mut program.flat_varying_mask,
            transform_feedback_varyings,
        );
        ok = merge_uniforms(&program.vs, &program.fs, &mut program.uniforms, &mut error);
    }
    if !ok {
        return Err(core::mem::take(&mut *error));
    }
    program.vs_uniform_f32s = program.vs.reflection.uniform_f32_count;
    program.fs_uniform_f32s = program.fs.reflection.uniform_f32_count;
    program.attributes.shrink_to_fit();
    program.uniforms.shrink_to_fit();
    program.varyings.shrink_to_fit();
    Ok(*program)
}

/// Locations a vertex attribute consumes: one per matrix column, otherwise one.
fn attribute_locations(ty: GlType) -> u32 {
    match ty {
        GlType::Mat2 | GlType::Mat2x3 | GlType::Mat2x4 => 2,
        GlType::Mat3 | GlType::Mat3x2 | GlType::Mat3x4 => 3,
        GlType::Mat4 | GlType::Mat4x2 | GlType::Mat4x3 => 4,
        _ => 1,
    }
}

/// Resolves attribute locations, then rewrites vertex `LoadInput` slots to `location * 4`.
#[inline(never)]
#[optimize(size)]
fn link_attributes(
    vs: &mut RawShader,
    bound: &[(String, u32)],
    out: &mut Vec<LinkedAttrib>,
    err: &mut String,
) -> bool {
    let mut used: HashSet<u32> = HashSet::new();
    let mut explicit_used: HashSet<u32> = HashSet::new();
    for a in &vs.reflection.attributes {
        let Some(location) = a.location else { continue };
        let count = attribute_locations(a.ty);
        if location
            .checked_add(count)
            .is_none_or(|end| end > MAX_ATTRIB_LOCATIONS)
        {
            if a.active {
                return fail_attribute_range(err, &a.name, location, count);
            }
            continue;
        }
        for l in location..location + count {
            if !explicit_used.insert(l) {
                return fail_shared_location(err, l);
            }
            if a.active {
                used.insert(l);
            }
        }
    }
    for (name, location) in bound {
        let Some(a) = vs.reflection.attributes.iter().find(|a| &a.name == name) else {
            continue;
        };
        if a.location.is_some() {
            continue;
        }
        let count = attribute_locations(a.ty);
        if location
            .checked_add(count)
            .is_none_or(|end| end > MAX_ATTRIB_LOCATIONS)
        {
            if a.active {
                return fail_bound_range(err, name, *location, count);
            }
            continue;
        }
        for l in *location..location + count {
            if !explicit_used.insert(l) {
                return fail_bound_taken(err, name, l);
            }
            if a.active {
                used.insert(l);
            }
        }
    }

    out.clear();
    out.reserve(vs.reflection.attributes.len());
    let mut remap: HashMap<u16, u16> = HashMap::new();
    for a in &vs.reflection.attributes {
        if !a.active {
            continue;
        }
        let count = attribute_locations(a.ty);
        let location = match a.location {
            Some(location) => location,
            None => match bound.iter().find(|(name, _)| name == &a.name) {
                Some((_, location)) => *location,
                None => match (0..=MAX_ATTRIB_LOCATIONS.saturating_sub(count))
                    .find(|l| (0..count).all(|k| !used.contains(&(l + k))))
                {
                    Some(location) => location,
                    None => {
                        return set_error_named(
                            err,
                            "no free attribute location for '",
                            &a.name,
                            "'",
                        );
                    }
                },
            },
        };
        for l in location..location + count {
            used.insert(l);
        }
        let slot = (location * 4) as u16;
        for k in 0..a.ty.scalar_count() as u16 {
            remap.insert(a.slot_start + k, slot + k);
        }
        out.push(LinkedAttrib {
            name: a.name.clone(),
            ty: a.ty,
            location,
            vs_slot: slot,
            builtin: false,
        });
    }
    // Built-in vertex inputs are active attributes without user-visible locations. The
    // reflection mask is only filled during optimization, so scan the raw stage loads here.
    let mut builtin_mask = vs.reflection.builtin_mask;
    for op in &vs.ops {
        if let Op::LoadBuiltin { id, .. } = *op {
            builtin_mask |= 1 << id;
        }
    }
    for (name, id) in [
        ("gl_VertexID", builtin_id::VERTEX_ID),
        ("gl_InstanceID", builtin_id::INSTANCE_ID),
    ] {
        if builtin_mask & (1 << id) != 0 {
            out.push(LinkedAttrib {
                name: name.to_string(),
                ty: GlType::Int,
                location: 0,
                vs_slot: 0,
                builtin: true,
            });
        }
    }
    // One pass over a slot map: per-attribute rewrites could alias a later attribute's range.
    for op in &mut vs.ops {
        if let Op::LoadInput { slot, .. } = op {
            if let Some(&new_slot) = remap.get(slot) {
                *slot = new_slot;
            }
        }
    }

    // Keep reflection consistent with the rewritten bytecode.
    for desc in &mut vs.reflection.attributes {
        if let Some(linked) = out
            .iter()
            .find(|linked| !linked.builtin && linked.name == desc.name)
        {
            desc.slot_start = linked.vs_slot;
            desc.location = Some(linked.location);
        }
    }
    true
}

/// Matches fragment inputs to vertex outputs and compacts both into `0..total`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[optimize(size)]
fn link_varyings(
    vs: &mut RawShader,
    fs: &mut RawShader,
    out: &mut Vec<LinkedVarying>,
    total: &mut u16,
    flat_mask_out: &mut u64,
    captured: &[String],
    err: &mut String,
) -> bool {
    out.clear();
    out.reserve(vs.reflection.varyings.len());
    // Recorded before compaction rewrites `fs.ops`, which can move loads into other ranges.
    let loaded_slots = loaded_input_slots(fs);
    let mut linked_vs: Vec<Option<(u16, bool)>> = vec![None; vs.reflection.varyings.len()];
    let mut linked_fs: Vec<Option<(u16, bool)>> = vec![None; fs.reflection.varyings.len()];
    let mut vs_remap: HashMap<u16, Option<u16>> = HashMap::new();
    let mut fs_remap: HashMap<u16, u16> = HashMap::new();
    let mut next_slot: u16 = 0;
    let mut flat_mask: u64 = 0;

    for (vi, v) in vs.reflection.varyings.iter().enumerate() {
        let count = v.scalar_count;
        let Some(index) = fs
            .reflection
            .varyings
            .iter()
            .enumerate()
            .position(|(i, f)| linked_fs[i].is_none() && same_varying_key(v, f))
        else {
            if !varying_captured(captured, &v.name) {
                // Unmatched vertex outputs are legal in GLSL ES and dropped so DCE removes them.
                for k in 0..count {
                    vs_remap.insert(vert_out::VARYING_BASE + v.slot_start + k, None);
                }
                continue;
            }
            // A transform feedback output survives even when no fragment input names it.
            if next_slot + count > MAX_VARYING_SLOTS as u16 {
                return fail_varying_slots(err);
            }
            if v.flat {
                flat_mask |= slot_range_mask(next_slot, count);
            }
            for k in 0..count {
                vs_remap.insert(
                    vert_out::VARYING_BASE + v.slot_start + k,
                    Some(vert_out::VARYING_BASE + next_slot + k),
                );
            }
            out.push(LinkedVarying {
                name: v.name.clone(),
                ty: v.ty,
                array_len: v.array_len,
                flat: v.flat,
                vs_slot: next_slot,
                fs_slot: next_slot,
                scalar_count: count,
            });
            linked_vs[vi] = Some((next_slot, v.flat));
            next_slot += count;
            continue;
        };
        let f = &fs.reflection.varyings[index];
        if v.ty != f.ty
            || v.array_len != f.array_len
            || v.struct_sig != f.struct_sig
            || v.scalar_count != f.scalar_count
        {
            return fail_varying_type(err, &v.name, v.ty, f.ty);
        }
        if vs.reflection.glsl_version == 300 && v.flat != f.flat {
            err.clear();
            let _ = write!(
                err,
                "varying '{}' has different interpolation qualifiers in the two stages",
                v.name
            );
            return false;
        }
        if vs.reflection.glsl_version == 100 && v.is_invariant != f.is_invariant {
            return fail_varying_invariance(err, &v.name);
        }
        if next_slot + count > MAX_VARYING_SLOTS as u16 {
            return fail_varying_slots(err);
        }
        let flat = v.flat || f.flat;
        if flat {
            flat_mask |= slot_range_mask(next_slot, count);
        }
        for k in 0..count {
            vs_remap.insert(
                vert_out::VARYING_BASE + v.slot_start + k,
                Some(vert_out::VARYING_BASE + next_slot + k),
            );
            fs_remap.insert(f.slot_start + k, next_slot + k);
        }
        out.push(LinkedVarying {
            name: v.name.clone(),
            ty: v.ty,
            array_len: v.array_len,
            flat,
            vs_slot: next_slot,
            fs_slot: next_slot,
            scalar_count: count,
        });
        linked_vs[vi] = Some((next_slot, flat));
        linked_fs[index] = Some((next_slot, flat));
        next_slot += count;
    }

    // A fragment input that no op loads is never read, so it needs no vertex output.
    if let Some(f) = fs
        .reflection
        .varyings
        .iter()
        .enumerate()
        .find(|(i, f)| {
            let count = f.scalar_count;
            linked_fs[*i].is_none() && loaded_slots & slot_range_mask(f.slot_start, count) != 0
        })
        .map(|(_, f)| f)
    {
        return set_error_named(
            err,
            "fragment input '",
            &f.name,
            "' has no matching vertex output",
        );
    }

    // Single-pass remap avoids aliasing when compacted slots overlap original ranges.
    for op in &mut vs.ops {
        if let Op::StoreOutput { slot, src } = *op {
            if let Some(&mapped) = vs_remap.get(&slot) {
                *op = match mapped {
                    Some(new_slot) => Op::StoreOutput {
                        slot: new_slot,
                        src,
                    },
                    None => Op::Mov { dst: src, src },
                };
            }
        }
    }
    for op in &mut fs.ops {
        if let Op::LoadInput { slot, .. } = op {
            if let Some(&new_slot) = fs_remap.get(slot) {
                *slot = new_slot;
            }
        }
    }

    let mut kept_vs = Vec::with_capacity(out.len());
    for (mut desc, linked) in vs.reflection.varyings.drain(..).zip(linked_vs) {
        if let Some((slot, flat)) = linked {
            desc.slot_start = slot;
            desc.flat = flat;
            kept_vs.push(desc);
        }
    }
    vs.reflection.varyings = kept_vs;
    for (desc, linked) in fs.reflection.varyings.iter_mut().zip(&linked_fs) {
        if let Some((slot, flat)) = linked {
            desc.slot_start = *slot;
            desc.flat = *flat;
        }
    }
    *total = next_slot;
    *flat_mask_out = flat_mask;
    true
}

/// ESSL 1.00 requires an invariant fragment builtin input to have an invariant vertex counterpart.
#[inline(never)]
fn link_builtin_invariance(vs: &RawShader, fs: &RawShader, err: &mut String) -> bool {
    if vs.reflection.glsl_version != 100 {
        return true;
    }
    let vb = vs.reflection.invariant_builtins;
    let fb = fs.reflection.invariant_builtins;
    if fb & invariant_builtin::FRAG_COORD != 0 && vb & invariant_builtin::POSITION == 0 {
        return fail_builtin_invariance(err, "gl_FragCoord", "gl_Position");
    }
    if fb & invariant_builtin::POINT_COORD != 0 && vb & invariant_builtin::POINT_SIZE == 0 {
        return fail_builtin_invariance(err, "gl_PointCoord", "gl_PointSize");
    }
    true
}

/// Bitmask of the scalar slots in `start..start + count`, clamped to `MAX_VARYING_SLOTS`.
fn slot_range_mask(start: u16, count: u16) -> u64 {
    let start = usize::from(start);
    if start >= MAX_VARYING_SLOTS {
        return 0;
    }
    let count = usize::from(count).min(MAX_VARYING_SLOTS - start);
    let bits = if count == MAX_VARYING_SLOTS {
        u64::MAX
    } else {
        (1u64 << count) - 1
    };
    bits << start
}

/// Marks every varying slot some fragment op loads, in one pass over `fs.ops`.
#[inline(never)]
fn loaded_input_slots(fs: &RawShader) -> u64 {
    let mut slots = 0u64;
    for op in &fs.ops {
        if let Op::LoadInput { slot, .. } = *op {
            if usize::from(slot) < MAX_VARYING_SLOTS {
                slots |= 1u64 << slot;
            }
        }
    }
    slots
}

/// Every scalar varying slot a surviving fragment op loads, one bit per slot. A declaration's
/// loads are emitted even when nothing reads them, so liveness decides which slots count.
fn loaded_varying_slots(fs: &RawShader, live: &[bool]) -> u64 {
    let reads = |reg: u16| live.get(reg as usize).copied().unwrap_or(true);
    let mut slots = 0u64;
    for op in &fs.ops {
        let (slot, count) = match *op {
            Op::LoadInput { dst, slot } if reads(dst) => (slot, 1),
            Op::VecLoadInput { dst, slot, count } if (0..count as u16).any(|k| reads(dst + k)) => {
                (slot, count as u16)
            }
            _ => continue,
        };
        slots |= slot_range_mask(slot, count);
    }
    slots
}

/// Drops every varying no fragment load reads and compacts the survivors into `0..total`. A dead
/// vertex store becomes a self-`Mov` so jump targets stay put, and dead-op elimination then
/// removes the vertex math behind it. A varying transform feedback captures is never dropped.
#[inline(never)]
#[optimize(size)]
fn prune_unread_varyings(
    vs: &mut RawShader,
    fs: &mut RawShader,
    varyings: &mut Vec<LinkedVarying>,
    total_varying_slots: &mut u16,
    flat_varying_mask: &mut u64,
    captured: &[String],
) {
    let live = loaded_varying_slots(fs, &opt::live_registers(&fs.ops, fs.num_regs as usize));
    let reads = |v: &LinkedVarying| live & slot_range_mask(v.fs_slot, v.scalar_count) != 0;
    let captured_by_tf = |v: &LinkedVarying| varying_captured(captured, &v.name);
    if varyings.iter().all(|v| reads(v) || captured_by_tf(v)) {
        return;
    }

    let mut kept: Vec<LinkedVarying> = Vec::with_capacity(varyings.len());
    let mut vs_remap: HashMap<u16, u16> = HashMap::with_capacity(MAX_VARYING_SLOTS);
    let mut fs_remap: HashMap<u16, u16> = HashMap::with_capacity(MAX_VARYING_SLOTS);
    let mut next: u16 = 0;
    let mut flat: u64 = 0;
    for mut v in varyings.drain(..) {
        if !reads(&v) && !captured_by_tf(&v) {
            continue;
        }
        for k in 0..v.scalar_count {
            vs_remap.insert(
                vert_out::VARYING_BASE + v.vs_slot + k,
                vert_out::VARYING_BASE + next + k,
            );
            fs_remap.insert(v.fs_slot + k, next + k);
        }
        if v.flat {
            flat |= slot_range_mask(next, v.scalar_count);
        }
        v.vs_slot = next;
        v.fs_slot = next;
        next += v.scalar_count;
        kept.push(v);
    }

    // `gl_Position` and `gl_PointSize` sit below `VARYING_BASE` and are never touched here.
    for op in &mut vs.ops {
        *op = match *op {
            Op::StoreOutput { slot, src } if slot >= vert_out::VARYING_BASE => {
                match vs_remap.get(&slot) {
                    Some(&slot) => Op::StoreOutput { slot, src },
                    None => Op::Mov { dst: src, src },
                }
            }
            Op::VecStoreOutput { src, slot, count } if slot >= vert_out::VARYING_BASE => {
                match vs_remap.get(&slot) {
                    Some(&slot) => Op::VecStoreOutput { src, slot, count },
                    None => Op::Mov { dst: src, src },
                }
            }
            op => op,
        };
    }
    // A dropped slot's loads are dead too, so they become self-`Mov`s that keep op indices.
    for op in &mut fs.ops {
        *op = match *op {
            Op::LoadInput { dst, slot } => match fs_remap.get(&slot) {
                Some(&slot) => Op::LoadInput { dst, slot },
                None => Op::Mov { dst, src: dst },
            },
            Op::VecLoadInput { dst, slot, count } => match fs_remap.get(&slot) {
                Some(&slot) => Op::VecLoadInput { dst, slot, count },
                None => Op::Mov { dst, src: dst },
            },
            op => op,
        };
    }

    vs.reflection
        .varyings
        .retain_mut(|desc| match kept.iter().find(|v| v.name == desc.name) {
            Some(v) => {
                desc.slot_start = v.vs_slot;
                desc.flat = v.flat;
                true
            }
            None => false,
        });
    fs.reflection
        .varyings
        .retain_mut(|desc| match kept.iter().find(|v| v.name == desc.name) {
            Some(v) => {
                desc.slot_start = v.fs_slot;
                desc.flat = v.flat;
                true
            }
            None => false,
        });

    *varyings = kept;
    *total_varying_slots = next;
    *flat_varying_mask = flat;
}

/// Compacts scalar varying slots after fragment optimization so slots eliminated by constant
/// folding or unused vector components are neither written by the vertex shader nor interpolated.
/// Callers must skip this when transform feedback captures varyings or specialization keeps raw IR.
#[inline(never)]
#[optimize(size)]
pub(crate) fn compact_live_varying_slots(
    vs: &mut RawShader,
    fs: &mut CompiledShader,
    total_varying_slots: &mut u16,
    flat_varying_mask: &mut u64,
) {
    let total = usize::from(*total_varying_slots);
    if total == 0 || total > MAX_VARYING_SLOTS || fs.fast_ops.is_some() {
        return;
    }
    let mut used_mask = 0u64;
    for op in fs.setup_ops.iter().chain(fs.ops.iter()) {
        match *op {
            Op::LoadInput { slot, .. } => {
                used_mask |= slot_range_mask(slot, 1);
            }
            Op::VecLoadInput { slot, count, .. } => {
                used_mask |= slot_range_mask(slot, u16::from(count));
            }
            _ => {}
        }
    }
    let all_mask = slot_range_mask(0, *total_varying_slots);
    if (used_mask & all_mask) == all_mask {
        return;
    }

    let mut slot_map = [None; MAX_VARYING_SLOTS];
    let mut next: u16 = 0;
    let mut new_flat: u64 = 0;
    for (old, entry) in slot_map.iter_mut().enumerate().take(total) {
        if used_mask & (1u64 << old) == 0 {
            continue;
        }
        *entry = Some(next);
        if *flat_varying_mask & (1u64 << old) != 0 {
            new_flat |= 1u64 << next;
        }
        next += 1;
    }

    // Reject if a pre-packed `VecStoreOutput` straddles dropped and kept slots, since splitting it
    // would shift op indices. Normal raw vertex IR only emits scalar `StoreOutput`.
    for op in &vs.ops {
        if let Op::VecStoreOutput { slot, count, .. } = *op {
            if slot < vert_out::VARYING_BASE {
                continue;
            }
            let base = usize::from(slot - vert_out::VARYING_BASE);
            let len = usize::from(count);
            let mut kept_count = 0usize;
            for k in 0..len {
                if slot_map.get(base + k).copied().flatten().is_some() {
                    kept_count += 1;
                }
            }
            if kept_count != 0 && kept_count != len {
                return;
            }
        }
    }

    for op in &mut vs.ops {
        *op = match *op {
            Op::StoreOutput { slot, src } if slot >= vert_out::VARYING_BASE => {
                let old = usize::from(slot - vert_out::VARYING_BASE);
                match slot_map.get(old).copied().flatten() {
                    Some(mapped) => Op::StoreOutput {
                        slot: vert_out::VARYING_BASE + mapped,
                        src,
                    },
                    None => Op::Mov { dst: src, src },
                }
            }
            Op::VecStoreOutput { src, slot, count } if slot >= vert_out::VARYING_BASE => {
                let old = usize::from(slot - vert_out::VARYING_BASE);
                match slot_map.get(old).copied().flatten() {
                    Some(mapped) => Op::VecStoreOutput {
                        src,
                        slot: vert_out::VARYING_BASE + mapped,
                        count,
                    },
                    None => Op::Mov { dst: src, src },
                }
            }
            other => other,
        };
    }

    // Order-preserving compaction over `used_mask` keeps every `VecLoadInput` range contiguous.
    for op in fs.setup_ops.iter_mut().chain(fs.ops.iter_mut()) {
        match op {
            Op::LoadInput { slot, .. } | Op::VecLoadInput { slot, .. } => {
                if let Some(mapped) = slot_map.get(usize::from(*slot)).copied().flatten() {
                    *slot = mapped;
                }
            }
            _ => {}
        }
    }

    if let Some((u, v)) = fs.reflection.vrs_uv_slots {
        fs.reflection.vrs_uv_slots = slot_map
            .get(usize::from(u))
            .copied()
            .flatten()
            .zip(slot_map.get(usize::from(v)).copied().flatten());
    }
    if let Some(trivial) = fs.reflection.trivial.as_mut() {
        match trivial {
            TrivialFragment::VaryingColor { varying_slot } => {
                if let Some(mapped) = slot_map.get(usize::from(*varying_slot)).copied().flatten() {
                    *varying_slot = mapped;
                }
            }
            TrivialFragment::Sampled2D {
                uv_varying_slot, ..
            } => {
                if let Some(mapped) = slot_map
                    .get(usize::from(*uv_varying_slot))
                    .copied()
                    .flatten()
                {
                    *uv_varying_slot = mapped;
                }
            }
            TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. } => {}
        }
    }

    *total_varying_slots = next;
    *flat_varying_mask = new_flat;
}

/// True when a transform feedback varying name captures `varying`, array element or whole array.
fn varying_captured(captured: &[String], varying: &str) -> bool {
    let base = varying.split('[').next().unwrap_or(varying);
    captured
        .iter()
        .any(|name| name.split('[').next().unwrap_or(name) == base)
}

/// Which fragment input pairs with a vertex output: matching locations when both have one,
/// otherwise matching names. The types are checked separately so a mismatch is an error.
fn same_varying_key(v: &VaryingDesc, f: &VaryingDesc) -> bool {
    match (v.location, f.location) {
        (Some(a), Some(b)) => a == b,
        _ => v.name == f.name,
    }
}

#[inline(never)]
#[optimize(size)]
fn merge_uniforms(
    vs: &RawShader,
    fs: &RawShader,
    out: &mut Vec<LinkedUniform>,
    err: &mut String,
) -> bool {
    out.clear();
    out.reserve(vs.reflection.uniforms.len() + fs.reflection.uniforms.len());
    let vs_structs = vs
        .reflection
        .link_sigs
        .as_deref()
        .map_or(&[][..], |s| s.uniform_structs.as_slice());
    let fs_structs = fs
        .reflection
        .link_sigs
        .as_deref()
        .map_or(&[][..], |s| s.uniform_structs.as_slice());
    let vs_blocks = vs
        .reflection
        .link_sigs
        .as_deref()
        .map_or(&[][..], |s| s.uniform_blocks.as_slice());
    let fs_blocks = fs
        .reflection
        .link_sigs
        .as_deref()
        .map_or(&[][..], |s| s.uniform_blocks.as_slice());
    for (root, sig) in vs_structs {
        match fs_structs.iter().find(|(n, _)| n == root) {
            Some((_, other)) if other != sig => {
                return set_error_named(
                    err,
                    "uniform struct '",
                    root,
                    "' has different types or precision in the two stages",
                );
            }
            None if fs
                .reflection
                .uniforms
                .iter()
                .any(|u| u.name == *root || u.name.starts_with(&format!("{root}."))) =>
            {
                return set_error_named(
                    err,
                    "uniform struct '",
                    root,
                    "' has different types or precision in the two stages",
                );
            }
            _ => {}
        }
    }
    for (root, sig) in fs_structs {
        if let Some((_, other)) = vs_structs.iter().find(|(n, _)| n == root) {
            if other != sig {
                return set_error_named(
                    err,
                    "uniform struct '",
                    root,
                    "' has different types or precision in the two stages",
                );
            }
        } else if vs
            .reflection
            .uniforms
            .iter()
            .any(|u| u.name == *root || u.name.starts_with(&format!("{root}.")))
        {
            return set_error_named(
                err,
                "uniform struct '",
                root,
                "' has different types in the two stages",
            );
        }
    }
    for (name, sig) in vs_blocks {
        if let Some((_, other)) = fs_blocks.iter().find(|(n, _)| n == name) {
            if other != sig {
                return set_error_named(
                    err,
                    "uniform block '",
                    name,
                    "' has different members or layout in the two stages",
                );
            }
        }
    }
    let mut by_key: HashMap<(Option<String>, String), usize> =
        HashMap::with_capacity(vs.reflection.uniforms.len() + fs.reflection.uniforms.len());
    for u in &vs.reflection.uniforms {
        let key = (u.block_name.clone(), uniform_key(&u.name).to_string());
        by_key.entry(key).or_insert(out.len());
        out.push(LinkedUniform {
            name: u.name.clone(),
            ty: u.ty,
            array_len: u.array_len,
            is_array: u.is_array,
            vs_offset: Some(u.offset),
            fs_offset: None,
            vs_sampler: u.sampler_slot,
            fs_sampler: None,
            block_name: u.block_name.clone(),
            array_stride: u.array_stride,
            matrix_stride: u.matrix_stride,
            is_row_major: u.is_row_major,
            block_data_size: u.block_data_size,
            is_std140: u.is_std140,
            precision: u.precision,
        });
    }
    for u in &fs.reflection.uniforms {
        let key = (u.block_name.clone(), uniform_key(&u.name).to_string());
        if let Some(&index) = by_key.get(&key) {
            let existing = &mut out[index];
            if existing.ty != u.ty || existing.array_len != u.array_len {
                return set_error_named(
                    err,
                    "uniform '",
                    &u.name,
                    "' has different types or precision in the two stages",
                );
            }
            if existing.precision != u.precision {
                return set_error_named(
                    err,
                    "uniform '",
                    &u.name,
                    "' has different precision in the two stages",
                );
            }
            existing.fs_offset = Some(u.offset);
            existing.fs_sampler = u.sampler_slot;
            if existing.block_name.is_none() {
                existing.block_name = u.block_name.clone();
            }
            if existing.array_stride == 0 {
                existing.array_stride = u.array_stride;
            }
            if existing.matrix_stride == 0 {
                existing.matrix_stride = u.matrix_stride;
            }
            existing.is_row_major |= u.is_row_major;
            if existing.block_data_size == 0 {
                existing.block_data_size = u.block_data_size;
            }
            existing.is_array |= u.is_array;
            existing.is_std140 |= u.is_std140;
        } else {
            by_key.insert(key, out.len());
            out.push(LinkedUniform {
                name: u.name.clone(),
                ty: u.ty,
                array_len: u.array_len,
                is_array: u.is_array,
                vs_offset: None,
                fs_offset: Some(u.offset),
                vs_sampler: None,
                fs_sampler: u.sampler_slot,
                block_name: u.block_name.clone(),
                array_stride: u.array_stride,
                matrix_stride: u.matrix_stride,
                is_row_major: u.is_row_major,
                block_data_size: u.block_data_size,
                is_std140: u.is_std140,
                precision: u.precision,
            });
        }
    }
    true
}

/// Uniform arrays reflect as `name`; accept a `name[0]` spelling as the same uniform.
fn uniform_key(name: &str) -> &str {
    name.strip_suffix("[0]").unwrap_or(name)
}

/// Updates an `AttribDesc` list in place after linking (used by callers that keep reflection).
pub fn refresh_attrib_locations(attribs: &mut [AttribDesc], linked: &[LinkedAttrib]) {
    for desc in attribs.iter_mut() {
        if let Some(a) = linked.iter().find(|a| !a.builtin && a.name == desc.name) {
            desc.slot_start = a.vs_slot;
            desc.location = Some(a.location);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Lane16;
    use crate::shader::glsl::compile_stage;
    use crate::shader::ir::{GlApi, NullSampler, MAX_MRT_OUTPUTS, MAX_VARYING_SLOTS};
    use crate::shader::vm::{FragmentBuiltins, ShaderVm, VertexBuiltins};

    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 a_pos;
in vec3 a_normal;
uniform mat4 u_mvp;
uniform mat4 u_model;
flat out int v_id;
out vec3 v_nrm;
void main(){v_id=gl_VertexID;v_nrm=a_normal;gl_Position=u_mvp*u_model*vec4(a_pos,1.0);}
"#;

    const FS: &str = r#"#version 300 es
precision highp float;
flat in int v_id;
in vec3 v_nrm;
uniform mat4 u_mvp;
out vec4 fragColor;
void main(){fragColor=vec4(v_nrm*float(v_id),1.0);}
"#;

    fn link(vs_src: &str, fs_src: &str, bound: &[(String, u32)]) -> LinkedProgram {
        let vs = compile_stage(vs_src, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let fs = compile_stage(fs_src, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        link_raw(vs, fs, bound).expect("link")
    }

    #[test]
    fn links_attributes_varyings_and_uniforms() {
        let program = link(VS, FS, &[("a_normal".to_string(), 3)]);

        assert_eq!(program.attributes.len(), 3);
        assert_eq!(program.attributes[0].name, "a_pos");
        assert_eq!(program.attributes[0].location, 0);
        assert_eq!(program.attributes[0].vs_slot, 0);
        assert_eq!(program.attributes[1].name, "a_normal");
        assert_eq!(program.attributes[1].location, 3);
        assert_eq!(program.attributes[1].vs_slot, 12);
        assert_eq!(program.attributes[2].name, "gl_VertexID");
        assert!(program.attributes[2].builtin);

        let loads: Vec<u16> = program
            .vs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::LoadInput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(loads.contains(&0) && loads.contains(&2));
        assert!(loads.contains(&12) && loads.contains(&14));
        assert!(
            !loads.contains(&4),
            "a_normal must not stay at its provisional slot: {loads:?}"
        );

        assert_eq!(program.varyings.len(), 2);
        assert_eq!(program.varyings[0].name, "v_id");
        assert_eq!(program.varyings[0].scalar_count, 1);
        assert!(program.varyings[0].flat);
        assert_eq!(program.varyings[1].name, "v_nrm");
        assert_eq!(program.varyings[1].vs_slot, 1);
        assert_eq!(program.varyings[1].fs_slot, 1);
        assert_eq!(program.total_varying_slots, 4);
        assert_eq!(program.flat_varying_mask & 1, 1);
        assert_eq!(program.flat_varying_mask & !1, 0);

        let stores: Vec<u16> = program
            .vs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::StoreOutput { slot, .. } if *slot >= vert_out::VARYING_BASE => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(stores.contains(&vert_out::VARYING_BASE));
        assert!(stores.contains(&(vert_out::VARYING_BASE + 1)));
        let fs_loads: Vec<u16> = program
            .fs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::LoadInput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(fs_loads.contains(&0) && fs_loads.contains(&1) && fs_loads.contains(&3));

        let mvp = program
            .uniforms
            .iter()
            .find(|u| u.name == "u_mvp")
            .expect("u_mvp");
        assert_eq!(mvp.ty, GlType::Mat4);
        assert!(mvp.vs_offset.is_some());
        assert!(mvp.fs_offset.is_some());
        let model = program
            .uniforms
            .iter()
            .find(|u| u.name == "u_model")
            .expect("u_model");
        assert!(model.vs_offset.is_some());
        assert!(model.fs_offset.is_none());
        assert_eq!(program.vs_uniform_f32s, 32);
        assert_eq!(program.fs_uniform_f32s, 16);
    }

    #[test]
    fn auto_assigns_unused_attribute_locations() {
        let vs = r#"
precision highp float;
attribute vec2 a_uv;
attribute vec3 a_pos;
varying vec2 v_uv;
void main(){v_uv=a_uv;gl_Position=vec4(a_pos,1.0);}
"#;
        let fs = r#"
precision highp float;
varying vec2 v_uv;
void main(){gl_FragColor=vec4(v_uv,0.0,1.0);}
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl1).expect("vertex");
        let f = compile_stage(fs, ShaderStage::Fragment, GlApi::WebGl1).expect("fragment");
        let program = link_raw(v, f, &[]).expect("link");
        assert_eq!(program.attributes[0].location, 0);
        assert_eq!(program.attributes[1].location, 1);
        assert_eq!(program.attributes[1].vs_slot, 4);
        assert_eq!(program.total_varying_slots, 2);
        assert!(program.total_varying_slots <= MAX_VARYING_SLOTS as u16);
    }

    #[test]
    fn allows_statically_unused_fragment_inputs() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_uv;
void main(){v_uv=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec2 v_uv;
in vec4 vUnused;
out vec4 fragColor;
void main(){fragColor=vec4(v_uv,0.0,1.0);}
"#;
        let program = link(vs, fs, &[]);
        assert_eq!(program.varyings.len(), 1);
        assert_eq!(program.varyings[0].name, "v_uv");
        assert_eq!(program.total_varying_slots, 2);
        assert!(program
            .fs
            .reflection
            .varyings
            .iter()
            .all(|v| v.name != "vUnused"));

        let read = r#"#version 300 es
precision highp float;
in vec2 v_uv;
in vec3 vMissing;
out vec4 fragColor;
void main(){fragColor=vec4(v_uv,vMissing.z,1.0);}
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let f = compile_stage(read, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        let err = link_raw(v, f, &[]).expect_err("a read input needs a vertex output");
        assert!(
            err.contains("vMissing") && err.contains("no matching vertex output"),
            "{err}"
        );
    }

    #[test]
    fn unloaded_fragment_input_needs_no_vertex_output() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_uv;
void main(){v_uv=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;
void main(){fragColor=vec4(v_uv,0.0,1.0);}
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let mut f = compile_stage(fs, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        // A reflection-only input with no loads stands in for a statically unused one.
        f.reflection.varyings.push(VaryingDesc {
            name: "vUnused".into(),
            location: None,
            ty: GlType::Vec4,
            array_len: 1,
            flat: false,
            is_invariant: false,
            slot_start: 8,
            struct_sig: None,
            scalar_count: 4,
            active: true,
        });
        let program = link_raw(v, f, &[]).expect("link");
        assert!(program.varyings.iter().all(|v| v.name != "vUnused"));
    }

    #[test]
    fn fragment_reflection_tracks_reordered_varyings() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_a;
out vec3 v_b;
void main(){v_a=a_pos;v_b=vec3(a_pos,0.0);gl_Position=vec4(a_pos,0.0,1.0);}
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec3 v_b;
in vec2 v_a;
out vec4 fragColor;
void main(){fragColor=vec4(v_a,v_b.z,1.0);}
"#;
        let program = link(vs, fs, &[]);
        for linked in &program.varyings {
            let desc = program
                .fs
                .reflection
                .varyings
                .iter()
                .find(|d| d.name == linked.name)
                .expect("fragment reflection");
            assert_eq!(desc.slot_start, linked.fs_slot, "{}", linked.name);
        }
    }

    #[test]
    fn rejects_unmatched_varying_and_conflicting_uniform() {
        let vs = r#"
precision highp float;
varying vec2 v_a;
void main(){v_a=vec2(0.0);gl_Position=vec4(0.0);}
"#;
        let fs = r#"
precision highp float;
varying vec3 v_b;
void main(){gl_FragColor=vec4(v_b,1.0);}
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl1).expect("vertex");
        let f = compile_stage(fs, ShaderStage::Fragment, GlApi::WebGl1).expect("fragment");
        let err = link_raw(v, f, &[]).expect_err("unmatched varyings");
        assert!(err.contains("v_a") || err.contains("v_b"), "{err}");

        let vs = r#"
precision highp float;
uniform float u_x;
void main(){gl_Position=vec4(u_x);}
"#;
        let fs = r#"
precision highp float;
uniform vec2 u_x;
void main(){gl_FragColor=vec4(u_x,0.0,1.0);}
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl1).expect("vertex");
        let f = compile_stage(fs, ShaderStage::Fragment, GlApi::WebGl1).expect("fragment");
        let err = link_raw(v, f, &[]).expect_err("conflicting uniform types");
        assert!(err.contains("u_x"), "{err}");
    }

    #[test]
    fn rejects_varying_type_mismatch() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec3 uv;
void main(){ uv = vec3(a_pos, 0.0); gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec2 uv;
out vec4 fragColor;
void main(){ fragColor = vec4(uv, 0.0, 1.0); }
"#;
        let v = compile_stage(vs, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let f = compile_stage(fs, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        let err = link_raw(v, f, &[]).expect_err("a varying type mismatch must fail");
        assert!(err.contains("varying") && err.contains("uv"), "{err}");
    }

    #[test]
    fn std140_member_stride_reaches_linked_uniforms() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
layout(std140) uniform U { float w[4]; mat2 m; } u;
out vec4 fragColor;
void main(){ fragColor = vec4(u.w[1] + u.m[1][0], 0.0, 0.0, 1.0); }
"#;
        let program = link(vs, fs, &[]);
        let w = program
            .uniforms
            .iter()
            .find(|u| u.name == "U.w")
            .expect("U.w");
        assert_eq!(w.array_len, 4);
        assert_eq!(
            w.array_stride, 4,
            "float elements sit on a 16-byte std140 stride"
        );
        assert!(w.is_std140);
        assert!(w.fs_offset.is_some() && w.vs_offset.is_none());

        let m = program
            .uniforms
            .iter()
            .find(|u| u.name == "U.m")
            .expect("U.m");
        assert_eq!(m.ty, GlType::Mat2);
        assert_eq!(m.array_stride, 0);
        assert!(m.is_std140);
    }

    #[test]
    fn linked_program_reports_uniform_blocks_and_instance_arrays() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
layout(std140, row_major) uniform Block {
  mat4x3 m;
  vec4 b[2];
} blocks[2];
out vec4 fragColor;
void main(){
  fragColor = vec4(blocks[0].m[0][0], blocks[1].b[1].x, 0.0, 1.0);
}
"#;
        let program = link(vs, fs, &[]);
        let blocks = program.uniform_blocks();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].name, "Block[0]");
        assert_eq!(blocks[1].name, "Block[1]");
        assert_eq!(blocks[0].data_size, 80, "20 vec4 slots in bytes");
        assert_eq!(blocks[1].data_size, 80);
        assert_eq!(blocks[0].active_uniform_indices.len(), 2);
        assert_eq!(blocks[1].active_uniform_indices.len(), 2);
        assert_eq!(blocks[0].vs_base, None);
        assert_eq!(blocks[0].fs_base, Some(0));
        assert_eq!(blocks[1].fs_base, Some(20));
        for block in &blocks {
            for &index in &block.active_uniform_indices {
                let uniform = &program.uniforms[index as usize];
                assert_eq!(uniform.block_name.as_deref(), Some(block.name.as_str()));
                assert_eq!(uniform.block_data_size, 80);
                assert!(uniform.is_std140);
            }
        }
        let m = program
            .uniforms
            .iter()
            .find(|u| u.name == "Block.m" && u.block_name.as_deref() == Some("Block[0]"))
            .expect("Block[0].m");
        assert_eq!(m.matrix_stride, 16);
        assert!(m.is_row_major);
        let b = program
            .uniforms
            .iter()
            .find(|u| u.name == "Block.b" && u.block_name.as_deref() == Some("Block[1]"))
            .expect("Block[1].b");
        assert_eq!(b.array_len, 2);
        assert_eq!(b.array_stride, 4);
        assert_eq!(b.matrix_stride, 0);
        assert!(!b.is_row_major);
    }

    #[test]
    fn shared_instance_array_blocks_merge_per_instance_across_stages() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
layout(std140) uniform Block { float a; } inst[2];
void main(){ gl_Position = vec4(a_pos + vec2(inst[1].a), 0.0, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
layout(std140) uniform Block { float a; } inst[2];
out vec4 fragColor;
void main(){ fragColor = vec4(inst[0].a, inst[1].a, 0.0, 1.0); }
"#;
        let program = link(vs, fs, &[]);
        let instances: Vec<_> = program
            .uniforms
            .iter()
            .filter(|u| u.name == "Block.a")
            .collect();
        assert_eq!(instances.len(), 2, "one linked uniform per block instance");
        assert_eq!(instances[0].block_name.as_deref(), Some("Block[0]"));
        assert_eq!(instances[1].block_name.as_deref(), Some("Block[1]"));
        assert!(instances[0].vs_offset.is_some() && instances[0].fs_offset.is_some());
        assert!(instances[1].vs_offset.is_some() && instances[1].fs_offset.is_some());
        let blocks = program.uniform_blocks();
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].vs_base.is_some() && blocks[0].fs_base.is_some());
        assert!(blocks[1].vs_base.is_some() && blocks[1].fs_base.is_some());
    }

    #[test]
    fn matrix_attributes_reserve_consecutive_locations() {
        let vs = r#"#version 300 es
precision highp float;
in mat4 instanceMatrix;
in vec3 a_pos;
void main(){ gl_Position = instanceMatrix * vec4(a_pos, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(1.0); }
"#;
        let program = link(vs, fs, &[]);
        assert_eq!(program.attributes[0].name, "instanceMatrix");
        assert_eq!(program.attributes[0].location, 0);
        assert_eq!(program.attributes[1].name, "a_pos");
        assert_eq!(program.attributes[1].location, 4);
        assert_eq!(program.attributes[1].vs_slot, 16);

        // A matrix located before an earlier-declared attribute must not remap its slots.
        let reordered = r#"#version 300 es
precision highp float;
in vec3 a_pos;
layout(location = 0) in mat4 instanceMatrix;
void main(){ gl_Position = instanceMatrix * vec4(a_pos, 1.0); }
"#;
        let program = link(reordered, fs, &[]);
        assert_eq!(program.attributes[0].location, 4);
        assert_eq!(program.attributes[1].location, 0);
        let loads: Vec<u16> = program
            .vs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::LoadInput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(
            loads.contains(&16) && loads.contains(&17) && loads.contains(&18),
            "{loads:?}"
        );
    }

    #[test]
    fn linking_keeps_sampler_slots_and_the_depth_flag() {
        // Sampler units are stage-local and assigned by the frontend, so linking must leave
        // every lookup's `sampler` field alone, including the Wave 34 ops.
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_uv;
void main(){ v_uv = a_pos; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec2 v_uv;
uniform sampler2D u_albedo;
uniform highp sampler3D u_lut;
uniform highp sampler2DShadow u_shadow;
uniform highp sampler2DArray u_cascades;
out vec4 fragColor;
void main(){
  gl_FragDepth = 0.5;
  vec4 a = texture(u_albedo, v_uv);
  vec4 b = texture(u_lut, vec3(v_uv, 0.5));
  float c = texture(u_shadow, vec3(v_uv, 0.5));
  vec4 d = texture(u_cascades, vec3(v_uv, 1.0));
  fragColor = a + b + d + vec4(c);
}
"#;
        let program = link(vs, fs, &[]);
        let samplers: Vec<Option<u8>> = program
            .fs
            .ops
            .iter()
            .map(|op| match *op {
                Op::Sample2D { sampler, .. }
                | Op::Sample3D { sampler, .. }
                | Op::Sample2DShadow { sampler, .. }
                | Op::Sample2DArray { sampler, .. } => Some(sampler),
                _ => None,
            })
            .collect();
        let samplers: Vec<u8> = samplers.into_iter().flatten().collect();
        assert_eq!(
            samplers,
            [0, 1, 2, 3],
            "each lookup keeps its frontend-assigned unit"
        );

        let units: Vec<Option<u8>> = program
            .uniforms
            .iter()
            .filter(|u| u.ty.is_sampler())
            .map(|u| u.fs_sampler)
            .collect();
        assert_eq!(units, [Some(0), Some(1), Some(2), Some(3)]);
        assert!(
            program.fs.reflection.writes_frag_depth,
            "the depth flag survives linking"
        );
        assert!(!program.vs.reflection.writes_frag_depth);
        assert!(program.fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == crate::shader::ir::frag_out::DEPTH)));
    }

    const PRUNE_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec3 v_used;
out vec3 v_unused;
out vec3 v_dropped;
void main(){
  vec3 n = normalize(vec3(sin(a_pos.x), cos(a_pos.y), sin(a_pos.x * a_pos.y)));
  v_unused = n * sin(n.x) + cos(n.y) * n.z;
  v_dropped = vec3(a_pos, 0.0);
  v_used = vec3(a_pos, 1.0);
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

    /// `unusedTint` is never called, so both inputs stay reflected but load nothing.
    const PRUNE_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_used;
in vec3 v_unused;
in vec3 v_dropped;
out vec4 fragColor;
float unusedTint(float x) { return x * v_unused.x + v_unused.y * v_dropped.z; }
void main(){ fragColor = vec4(v_used, 1.0); }
"#;

    fn optimized_vertex(program: &LinkedProgram) -> crate::shader::ir::CompiledShader {
        opt::optimize_and_verify(program.vs.clone()).expect("the linked vertex stage optimizes")
    }

    #[test]
    fn unread_varyings_are_pruned_and_their_vertex_work_dies() {
        let program = link(PRUNE_VS, PRUNE_FS, &[]);
        let names: Vec<&str> = program.varyings.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["v_used"], "only the loaded varying survives");
        assert_eq!(program.varyings[0].vs_slot, 0);
        assert_eq!(program.varyings[0].fs_slot, 0);
        assert_eq!(program.total_varying_slots, 3);
        assert!(program.vs.ops.iter().all(
            |op| !matches!(op, Op::StoreOutput { slot, .. } if *slot >= vert_out::VARYING_BASE + 3)
        ));
        assert!(program
            .fs
            .ops
            .iter()
            .all(|op| !matches!(op, Op::LoadInput { slot, .. } if *slot >= 3)));

        // Capturing both dropped outputs links the same shaders without pruning: the baseline.
        let v = compile_stage(PRUNE_VS, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let f = compile_stage(PRUNE_FS, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        let captured = ["v_unused".to_string(), "v_dropped".to_string()];
        let kept = link_raw_capturing(v, f, &[], &captured).expect("link");
        assert_eq!(kept.total_varying_slots, 9, "every output keeps its slots");

        let stripped = optimized_vertex(&program);
        let unstripped = optimized_vertex(&kept);
        let (before, after) = (unstripped.op_count(), stripped.op_count());
        assert!(after * 2 < before, "vertex ops {after} vs {before}");
        assert!(
            !stripped
                .ops
                .iter()
                .any(|op| matches!(op, Op::Sin { .. } | Op::Cos { .. } | Op::Norm3 { .. })),
            "the normal-matrix work behind the dropped varying is gone: {:?}",
            stripped.ops
        );

        // Both stages still agree on the compacted layout: run one vertex into one fragment.
        let fragment = opt::optimize_and_verify(program.fs.clone()).expect("fragment");
        let mut vm = ShaderVm::new();
        vm.init_draw(&stripped, &[], &NullSampler);
        let mut inputs = vec![Lane16::zero(); 8];
        inputs[0] = Lane16::splat_f32(0.25);
        inputs[1] = Lane16::splat_f32(0.75);
        let mut out = vec![Lane16::zero(); vert_out::VARYING_BASE as usize + 3];
        let builtins = VertexBuiltins {
            vertex_id: Lane16::zero(),
            instance_id: Lane16::zero(),
        };
        vm.exec_vertex(&stripped, &[], &NullSampler, &builtins, &inputs, &mut out);
        vm.init_draw(&fragment, &[], &NullSampler);
        let mut color = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &fragment,
            &[],
            &NullSampler,
            &FragmentBuiltins {
                frag_coord_x: Lane16::splat_f32(0.5),
                frag_coord_y: Lane16::splat_f32(0.5),
                frag_coord_z: Lane16::splat_f32(0.5),
                frag_coord_w: Lane16::splat_f32(1.0),
                front_facing: Lane16::all_ones(),
                point_coord_x: Lane16::zero(),
                point_coord_y: Lane16::zero(),
            },
            &out[vert_out::VARYING_BASE as usize..],
            Lane16::all_ones(),
            &mut color,
        );
        assert!(alive.all_true());
        let rgba = color[0].map(|lane| lane.to_array()[0]);
        assert_eq!(
            rgba,
            [0.25, 0.75, 1.0, 1.0],
            "the surviving varying still reaches the color"
        );
    }

    #[test]
    fn transform_feedback_captures_are_never_pruned() {
        let v = compile_stage(PRUNE_VS, ShaderStage::Vertex, GlApi::WebGl2).expect("vertex");
        let f = compile_stage(PRUNE_FS, ShaderStage::Fragment, GlApi::WebGl2).expect("fragment");
        let program = link_raw_capturing(v, f, &[], &["v_unused".to_string()]).expect("link");
        let names: Vec<&str> = program.varyings.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(
            names,
            ["v_used", "v_unused"],
            "the capture survives, the rest is pruned"
        );
        assert_eq!(program.total_varying_slots, 6);
        assert!(program.vs.ops.iter().any(
            |op| matches!(op, Op::StoreOutput { slot, .. } if *slot == vert_out::VARYING_BASE + 3)
        ));
        assert!(program.vs.ops.iter().all(
            |op| !matches!(op, Op::StoreOutput { slot, .. } if *slot >= vert_out::VARYING_BASE + 6)
        ));
    }

    #[test]
    fn a_depth_only_fragment_shader_drops_every_varying() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec3 vNormal;
out vec2 vUv;
out vec3 vWorldPos;
void main(){
  vec3 n = normalize(vec3(a_pos, 1.0));
  vNormal = n * sin(a_pos.x) + cos(a_pos.y) * n;
  vUv = a_pos * 0.5 + vec2(sin(a_pos.x), cos(a_pos.y));
  vWorldPos = vec3(a_pos, 0.0) * 2.0;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        let fs = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(1.0); }
"#;
        let program = link(vs, fs, &[]);
        assert_eq!(program.total_varying_slots, 0);
        assert!(program.varyings.is_empty());
        assert_eq!(program.flat_varying_mask, 0);
        assert!(program
            .vs
            .ops
            .iter()
            .any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == vert_out::POSITION)));
        assert!(program.vs.ops.iter().all(
            |op| !matches!(op, Op::StoreOutput { slot, .. } if *slot >= vert_out::VARYING_BASE)
        ));
        assert!(program
            .fs
            .ops
            .iter()
            .all(|op| !matches!(op, Op::LoadInput { .. })));
        let ops = optimized_vertex(&program).op_count();
        assert!(ops <= 8, "a depth-only vertex shader keeps {ops} ops");
    }

    #[test]
    fn compact_live_varying_slots_drops_folded_varyings_and_unused_components() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec4 v_pos;
out vec2 v_uv;
flat out vec3 v_flat;
out vec3 v_folded_out;
void main() {
  v_pos = vec4(a_pos, 0.25, 0.5);
  v_uv = a_pos * 0.5 + 0.5;
  v_flat = vec3(0.1, 0.2, 0.3);
  v_folded_out = normalize(vec3(sin(a_pos.x), cos(a_pos.y), 1.0));
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec4 v_pos;
in vec2 v_uv;
flat in vec3 v_flat;
in vec3 v_folded_out;
uniform sampler2D u_tex;
out vec4 fragColor;
void main() {
  vec4 t = texture(u_tex, v_uv);
  float dead = 0.0;
  float fog = v_pos.z / v_pos.w;
  fragColor = vec4(t.rgb + v_flat.y + fog + dot(v_folded_out, vec3(dead)), 1.0);
}
"#;
        let mut linked = link(vs, fs, &[]);
        // Before FS optimization, all 4 varyings (12 slots) appear live.
        assert_eq!(linked.total_varying_slots, 12);
        let mut opt_fs = opt::optimize_and_verify(linked.fs.clone()).expect("fragment");
        assert_eq!(opt_fs.reflection.vrs_uv_slots, Some((4, 5)));

        compact_live_varying_slots(
            &mut linked.vs,
            &mut opt_fs,
            &mut linked.total_varying_slots,
            &mut linked.flat_varying_mask,
        );

        // Only v_pos.zw (2) + v_uv (2) + v_flat.y (1) survive; unused slots die.
        assert_eq!(linked.total_varying_slots, 5);
        assert_eq!(opt_fs.reflection.vrs_uv_slots, Some((2, 3)));
        assert_eq!(linked.flat_varying_mask, 1u64 << 4);

        let opt_vs = opt::optimize_and_verify(linked.vs).expect("vertex");
        assert!(
            !opt_vs
                .ops
                .iter()
                .any(|op| matches!(op, Op::Sin { .. } | Op::Cos { .. } | Op::Norm3 { .. })),
            "vertex math feeding folded-away varying must die: {:?}",
            opt_vs.ops
        );

        // Run compacted VS into compacted FS and confirm the surviving slots line up.
        let mut vm = ShaderVm::new();
        vm.init_draw(&opt_vs, &[], &NullSampler);
        let mut inputs = vec![Lane16::zero(); 8];
        inputs[0] = Lane16::splat_f32(0.0);
        inputs[1] = Lane16::splat_f32(0.0);
        let mut out = vec![Lane16::zero(); vert_out::VARYING_BASE as usize + 5];
        let builtins = VertexBuiltins {
            vertex_id: Lane16::zero(),
            instance_id: Lane16::zero(),
        };
        vm.exec_vertex(&opt_vs, &[], &NullSampler, &builtins, &inputs, &mut out);
        vm.init_draw(&opt_fs, &[], &NullSampler);
        let mut color = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &opt_fs,
            &[],
            &NullSampler,
            &FragmentBuiltins {
                frag_coord_x: Lane16::splat_f32(0.5),
                frag_coord_y: Lane16::splat_f32(0.5),
                frag_coord_z: Lane16::splat_f32(0.5),
                frag_coord_w: Lane16::splat_f32(1.0),
                front_facing: Lane16::all_ones(),
                point_coord_x: Lane16::zero(),
                point_coord_y: Lane16::zero(),
            },
            &out[vert_out::VARYING_BASE as usize..],
            Lane16::all_ones(),
            &mut color,
        );
        assert!(alive.all_true());
        // NullSampler returns (0,0,0,1), v_flat.y = 0.2, fog = 0.25 / 0.5 = 0.5 -> rgb = 0.7.
        let r = color[0][0].to_array()[0];
        assert!((r - 0.7).abs() < 1e-5, "expected 0.7, got {r}");
    }

    #[test]
    fn compact_live_varying_slots_remaps_trivial_fragment_slots() {
        let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec4 v_folded;
out vec4 v_color;
void main() {
  v_folded = vec4(a_pos, 0.0, 1.0);
  v_color = vec4(0.2, 0.4, 0.6, 0.8);
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        let fs = r#"#version 300 es
precision highp float;
in vec4 v_folded;
in vec4 v_color;
out vec4 fragColor;
void main() {
  fragColor = v_color + v_folded * 0.0;
}
"#;
        let mut linked = link(vs, fs, &[]);
        assert_eq!(linked.total_varying_slots, 8);
        let mut opt_fs = opt::optimize_and_verify(linked.fs.clone()).expect("fragment");
        assert_eq!(
            opt_fs.reflection.trivial,
            Some(TrivialFragment::VaryingColor { varying_slot: 4 })
        );
        compact_live_varying_slots(
            &mut linked.vs,
            &mut opt_fs,
            &mut linked.total_varying_slots,
            &mut linked.flat_varying_mask,
        );
        assert_eq!(linked.total_varying_slots, 4);
        assert_eq!(
            opt_fs.reflection.trivial,
            Some(TrivialFragment::VaryingColor { varying_slot: 0 })
        );
    }
}
