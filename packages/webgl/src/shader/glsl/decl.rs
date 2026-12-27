// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl Compiler {
    // -- Top-level collection ---------------------------------------------------------------

    /// Records functions, structs, globals, uniforms and stage inputs/outputs.
    pub(super) fn collect(&mut self) -> Result<(), String> {
        while !self.toks.at_end() {
            if self.toks.eat(&Tok::Semi) {
                continue;
            }
            if self.toks.eat_ident("precision") {
                self.precision_declaration()?;
                continue;
            }
            if self.toks.is_ident("struct") {
                self.struct_declaration(true)?;
                continue;
            }
            let start = self.toks.pos;
            let quals = self.qualifiers()?;
            if quals.invariant
                && (quals.uniform
                    || quals.attribute
                    || (quals.input && self.stage == ShaderStage::Vertex))
            {
                return Err("'invariant' can only qualify shader outputs and varyings".into());
            }
            if quals.invariant
                && !quals.uniform
                && !quals.varying
                && !quals.input
                && !quals.output
                && !quals.attribute
                && matches!(self.toks.peek(), Tok::Ident(_))
                && *self.toks.peek_at(1) == Tok::Semi
            {
                let name = self.toks.expect_ident()?;
                self.toks.expect(&Tok::Semi)?;
                self.mark_invariant(&name)?;
                continue;
            }
            if self.toks.is_ident("struct") {
                let (type_name, ty) = self.struct_definition()?;
                self.qualified_struct_declaration(&type_name, &ty, &quals)?;
                continue;
            }
            // GLSL ES 3.00 §4.3.8.3 global default uniform block layout: `layout(...) uniform;`.
            if quals.uniform
                && self.version == Version::Essl300
                && !quals.constant
                && !quals.input
                && !quals.output
                && !quals.attribute
                && !quals.varying
                && !quals.flat
                && !quals.invariant
                && quals.precision.is_none()
                && quals.location.is_none()
                && self.toks.eat(&Tok::Semi)
            {
                if let Some(row_major) = quals.row_major {
                    self.default_uniform_row_major = row_major;
                }
                continue;
            }
            if quals.uniform
                && matches!(self.toks.peek(), Tok::Ident(s) if s != "struct")
                && *self.toks.peek_at(1) == Tok::LBrace
            {
                self.uniform_block(&quals)?;
                continue;
            }
            let mut type_buf = [0u8; MAX_STACK_IDENT];
            let type_owned;
            let type_name: &str = match self.toks.peek() {
                Tok::Ident(s) if s.len() <= MAX_STACK_IDENT => {
                    let len = s.len();
                    type_buf[..len].copy_from_slice(s.as_bytes());
                    self.advance();
                    match std::str::from_utf8(&type_buf[..len]) {
                        Ok(word) => word,
                        Err(_) => unreachable!(),
                    }
                }
                Tok::Ident(_) => {
                    type_owned = self.toks.expect_ident()?;
                    &type_owned
                }
                _ => return self.toks.expect_ident().map(|_| ()),
            };
            let type_suffix = self.type_array_suffix()?;
            if let Some(kind) = sampler_kind(type_name, self.version) {
                if !quals.uniform {
                    return Err(format!("'{type_name}' can only be a uniform"));
                }
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(type_name)?;
                }
                self.sampler_uniform_declaration(type_name, kind, type_suffix, &quals)?;
                continue;
            }
            let base_ty = if type_name == "void" {
                None
            } else {
                Some(self.type_named(type_name)?)
            };
            if matches!(self.toks.peek(), Tok::Ident(_)) && *self.toks.peek_at(1) == Tok::LParen {
                let ty = match base_ty {
                    None => {
                        if type_suffix != ArraySuffix::None {
                            return Err("a return type cannot be an array of void".into());
                        }
                        if quals.precision.is_some() {
                            return Err("a precision qualifier cannot be used on 'void'".into());
                        }
                        None
                    }
                    Some(ret) => {
                        let _ = self.resolve_precision(type_name, &ret, quals.precision)?;
                        let (ret, _, _) = self.declarator_type(
                            &ret,
                            type_suffix,
                            ArraySuffix::None,
                            None,
                            "function",
                        )?;
                        Some(ret)
                    }
                };
                if quals.uniform
                    || quals.input
                    || quals.output
                    || quals.attribute
                    || quals.varying
                    || quals.invariant
                {
                    return Err(
                        "a function return type cannot have a storage or invariant qualifier"
                            .into(),
                    );
                }
                self.function(ty, Self::is_unsigned_name(type_name))?;
                continue;
            }
            let ty = base_ty.ok_or("variables cannot be void")?;
            if quals.uniform {
                self.uniform_declaration(type_name, type_suffix, &ty, &quals)?;
            } else if quals.attribute || (quals.input && self.stage == ShaderStage::Vertex) {
                self.require_es1_only_attribute()?;
                self.attribute_declaration(type_name, type_suffix, &ty, &quals)?;
            } else if (quals.varying && self.stage == ShaderStage::Vertex)
                || (quals.output && self.stage == ShaderStage::Vertex)
            {
                self.varying_out_declaration(type_name, type_suffix, &ty, &quals)?;
            } else if (quals.varying && self.stage == ShaderStage::Fragment)
                || (quals.input && self.stage == ShaderStage::Fragment)
            {
                self.varying_in_declaration(type_name, type_suffix, &ty, &quals)?;
            } else if quals.output && self.stage == ShaderStage::Fragment {
                self.color_output_declaration(type_name, type_suffix, &ty, &quals)?;
            } else {
                self.toks.pos = start;
                self.declaration(true)?;
            }
        }
        Ok(())
    }

    /// Dispatches inline variables after a qualified `struct S { ... } v;` definition.
    fn qualified_struct_declaration(
        &mut self,
        type_name: &str,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        if quals.uniform {
            self.uniform_declaration(type_name, ArraySuffix::None, ty, quals)
        } else if quals.attribute || (quals.input && self.stage == ShaderStage::Vertex) {
            self.require_es1_only_attribute()?;
            self.attribute_declaration(type_name, ArraySuffix::None, ty, quals)
        } else if (quals.varying && self.stage == ShaderStage::Vertex)
            || (quals.output && self.stage == ShaderStage::Vertex)
        {
            self.varying_out_declaration(type_name, ArraySuffix::None, ty, quals)
        } else if (quals.varying && self.stage == ShaderStage::Fragment)
            || (quals.input && self.stage == ShaderStage::Fragment)
        {
            self.varying_in_declaration(type_name, ArraySuffix::None, ty, quals)
        } else if quals.output && self.stage == ShaderStage::Fragment {
            self.color_output_declaration(type_name, ArraySuffix::None, ty, quals)
        } else {
            self.declare_struct_variables(ty, quals.constant, true)
        }
    }

    fn require_es1_only_attribute(&self) -> Result<(), String> {
        if self.version == Version::Essl300
            && self.stage == ShaderStage::Vertex
            && self.toks.is_ident("attribute")
        {
            return Err("'attribute' needs GLSL ES 1.00; use 'in'".into());
        }
        Ok(())
    }

    fn function(&mut self, ret: Option<Ty>, ret_unsigned: bool) -> Result<(), String> {
        let decl_pos = self.toks.pos;
        let name = self.toks.expect_ident()?;
        validate_user_ident(&name, self.version, self.ident_limit)?;
        if let Some(ret) = &ret {
            if self.version == Version::Essl100 && self.type_contains_array(ret) {
                return Err(format!(
                    "a GLSL ES 1.00 function cannot return '{name}' type {ret}: it contains an array"
                ));
            }
        }
        if self.version == Version::Essl300 && crate::shader::builtins::is_builtin_function(&name) {
            return Err(format!(
                "'{name}' is a builtin function and cannot be redeclared"
            ));
        }
        if !self.function_name_taken(&name) {
            self.function_names.push(name.clone());
        }
        self.toks.expect(&Tok::LParen)?;
        let mut params = Vec::new();
        if self.toks.is_ident("void") && *self.toks.peek_at(1) == Tok::RParen {
            self.advance();
        }
        while *self.toks.peek() != Tok::RParen && !self.toks.at_end() {
            let mut qual = ParamQual::In;
            let mut precision = None;
            let mut seen_const = false;
            let mut seen_storage = false;
            let mut seen_precision = false;
            loop {
                match self.toks.peek() {
                    Tok::Ident(q) if q == "const" => {
                        if seen_const || seen_storage || seen_precision {
                            return Err("parameter qualifiers are out of order".into());
                        }
                        seen_const = true;
                    }
                    Tok::Ident(q) if q == "in" || q == "out" || q == "inout" => {
                        if seen_storage || seen_precision {
                            return Err("parameter qualifiers are out of order".into());
                        }
                        seen_storage = true;
                        qual = match q.as_bytes() {
                            b"out" => ParamQual::Out,
                            b"inout" => ParamQual::InOut,
                            _ => ParamQual::In,
                        };
                    }
                    Tok::Ident(q) if q == "highp" || q == "mediump" || q == "lowp" => {
                        if seen_precision {
                            return Err("parameter qualifiers are out of order".into());
                        }
                        seen_precision = true;
                        precision = Some(match q.as_bytes() {
                            b"highp" => Precision::Highp,
                            b"mediump" => Precision::Mediump,
                            _ => Precision::Lowp,
                        });
                    }
                    _ => break,
                }
                self.advance();
            }
            let mut type_buf = [0u8; MAX_STACK_IDENT];
            let type_owned;
            let type_name: &str = match self.toks.peek() {
                Tok::Ident(s) if s.len() <= MAX_STACK_IDENT => {
                    let len = s.len();
                    type_buf[..len].copy_from_slice(s.as_bytes());
                    self.advance();
                    match std::str::from_utf8(&type_buf[..len]) {
                        Ok(word) => word,
                        Err(_) => unreachable!(),
                    }
                }
                Tok::Ident(_) => {
                    type_owned = self.toks.expect_ident()?;
                    &type_owned
                }
                _ => return self.toks.expect_ident().map(|_| ()),
            };
            let type_suffix = self.type_array_suffix()?;
            let sampler = sampler_kind(type_name, self.version);
            if let Some(kind) = sampler {
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(type_name)?;
                }
                let _ = self.resolve_sampler_precision(type_name, kind, precision)?;
            }
            if sampler.is_some() && qual != ParamQual::In {
                return Err(format!(
                    "a '{type_name}' parameter cannot be 'out' or 'inout'"
                ));
            }
            if sampler.is_some() && type_suffix != ArraySuffix::None {
                return Err(format!("a '{type_name}' parameter cannot be an array"));
            }
            let base_ty = if sampler.is_some() {
                Ty::INT
            } else {
                let ty = self.type_named(type_name)?;
                let _ = self.resolve_precision(type_name, &ty, precision)?;
                ty
            };
            let name = match self.toks.peek() {
                Tok::Ident(_) => {
                    let name = self.toks.expect_ident()?;
                    validate_user_ident(&name, self.version, self.ident_limit)?;
                    name
                }
                _ => String::new(),
            };
            let name_suffix = if sampler.is_some() {
                if *self.toks.peek() == Tok::LBracket {
                    return Err(format!("a '{type_name}' parameter cannot be an array"));
                }
                ArraySuffix::None
            } else {
                self.array_suffix()?
            };
            if sampler.is_some() && type_suffix != ArraySuffix::None {
                return Err(format!("a '{type_name}' parameter cannot be an array"));
            }
            let (ty, _, _) = if sampler.is_some() {
                (base_ty, 1, false)
            } else {
                self.declarator_type(&base_ty, type_suffix, name_suffix, None, &name)?
            };
            let unsigned = Self::is_unsigned_name(type_name);
            if seen_const && qual != ParamQual::In {
                return Err(format!(
                    "a 'const' parameter of '{name}' cannot be 'out' or 'inout'"
                ));
            }
            params.push(Param {
                name,
                ty,
                qual,
                constant: seen_const,
                sampler,
                unsigned,
            });
            if !self.toks.eat(&Tok::Comma) {
                break;
            }
        }
        self.toks.expect(&Tok::RParen)?;
        if self.version == Version::Essl100
            && crate::shader::builtins::is_builtin_function(&name)
            && !params.is_empty()
            && params.iter().all(|param| match param.ty {
                Ty::Vec(Kind::Float, _) => true,
                Ty::Mat { .. } => name == "matrixCompMult",
                _ => false,
            })
        {
            return Err(format!(
                "'{name}' redeclares the builtin function with the same parameters"
            ));
        }
        if name == "main" && (ret.is_some() || !params.is_empty()) {
            return Err("'main' must be declared 'void main()'".into());
        }
        let has_body = !self.toks.eat(&Tok::Semi);
        let decl = FunctionDecl {
            name: name.clone(),
            ret: ret.clone(),
            ret_unsigned,
            params: params.clone(),
            decl_pos,
            has_body,
        };
        self.check_function_decl(&decl)?;
        let first_decl_pos = self
            .function_decls
            .iter()
            .filter(|old| {
                old.name == decl.name
                    && old.params.len() == decl.params.len()
                    && old.params.iter().zip(&decl.params).all(|(a, b)| {
                        a.ty == b.ty && a.sampler == b.sampler && a.unsigned == b.unsigned
                    })
            })
            .map(|old| old.decl_pos)
            .min()
            .unwrap_or(decl_pos);
        self.function_decls.push(decl);
        if !has_body {
            return Ok(());
        }
        let body = self.toks.pos;
        let end = self.skip_balanced_toks(&Tok::LBrace, &Tok::RBrace)?;
        let key = name.clone();
        let f = Function {
            name,
            ret,
            ret_unsigned,
            params,
            first_decl_pos,
            body,
            end,
        };
        if let Some((_, overloads)) = self.functions.iter_mut().find(|(n, _)| *n == key) {
            overloads.push(f);
        } else {
            if self.b.lookup_ref(&key).is_some() || self.b.struct_named(&key).is_some() {
                return Err(format!("'{key}' is already declared"));
            }
            self.functions.push((key, vec![f]));
        }
        Ok(())
    }

    /// Rejects duplicate, redeclared, or mismatched function prototypes and definitions.
    fn check_function_decl(&self, decl: &FunctionDecl) -> Result<(), String> {
        for old in &self.function_decls {
            if old.name != decl.name {
                continue;
            }
            let same_signature = old.params.len() == decl.params.len()
                && old.params.iter().zip(&decl.params).all(|(a, b)| {
                    a.ty == b.ty && a.sampler == b.sampler && a.unsigned == b.unsigned
                });
            if !same_signature {
                continue;
            }
            let matches = old.ret == decl.ret
                && old.ret_unsigned == decl.ret_unsigned
                && old
                    .params
                    .iter()
                    .zip(&decl.params)
                    .all(|(a, b)| a.qual == b.qual && a.constant == b.constant);
            if !decl.has_body {
                if self.version == Version::Essl300 {
                    if !matches {
                        return Err(format!(
                            "function '{}' does not match its prototype",
                            decl.name
                        ));
                    }
                    continue;
                }
                return Err(format!("redeclaration of function '{}'", decl.name));
            }
            if old.has_body {
                return Err(format!("redefinition of function '{}'", decl.name));
            }
            if !matches {
                return Err(format!(
                    "function '{}' does not match its prototype",
                    decl.name
                ));
            }
        }
        Ok(())
    }

    fn uniform_block(&mut self, quals: &Qualifiers) -> Result<(), String> {
        self.require_es3("a uniform block")?;
        let block = self.toks.expect_ident()?;
        validate_user_ident(&block, self.version, self.ident_limit)?;
        if self.uniform_block_names.iter().any(|name| name == &block) {
            return Err(format!("uniform block '{block}' is already declared"));
        }
        self.toks.expect(&Tok::LBrace)?;
        let block_row_major = quals.row_major.unwrap_or(self.default_uniform_row_major);
        let mut fields = Vec::new();
        let mut field_row_major = Vec::new();
        let mut field_names = std::collections::HashSet::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let field_quals = self.qualifiers()?;
            if field_quals.invariant {
                return Err("'invariant' cannot qualify a uniform block member".into());
            }
            if field_quals.constant
                || field_quals.input
                || field_quals.output
                || field_quals.attribute
                || field_quals.varying
            {
                return Err("a uniform block member cannot have a storage qualifier".into());
            }
            let type_name = self.toks.expect_ident()?;
            let ty = self.type_named(&type_name)?;
            let precision = self.resolve_precision(&type_name, &ty, field_quals.precision)?;
            let unsigned = Self::is_unsigned_name(&type_name);
            let row_major = field_quals.row_major.unwrap_or(block_row_major);
            let type_suffix = self.type_array_suffix()?;
            loop {
                let field = self.toks.expect_ident()?;
                validate_user_ident(&field, self.version, self.ident_limit)?;
                if !field_names.insert(field.clone()) {
                    return Err(format!("duplicate uniform block member '{field}'"));
                }
                let name_suffix = self.array_suffix()?;
                let (ty, _, _) =
                    self.declarator_type(&ty, type_suffix, name_suffix, None, &field)?;
                fields.push(StructFieldInit {
                    name: field,
                    ty,
                    precision,
                    unsigned,
                    sampler: None,
                });
                field_row_major.push(row_major);
                if !self.toks.eat(&Tok::Comma) {
                    break;
                }
            }
            self.toks.expect(&Tok::Semi)?;
        }
        self.toks.expect(&Tok::RBrace)?;
        let (instance, array_len, is_array) = match self.toks.peek() {
            Tok::Ident(_) => {
                let name = self.toks.expect_ident()?;
                validate_user_ident(&name, self.version, self.ident_limit)?;
                self.check_redeclare(&name)?;
                let (len, is_array) = match self.array_suffix()? {
                    ArraySuffix::None => (1u32, false),
                    ArraySuffix::Sized(n) => (n, true),
                    ArraySuffix::Unsized => {
                        return Err(format!(
                            "uniform block instance array '{name}' needs a size"
                        ));
                    }
                };
                (Some(name), len, is_array)
            }
            _ => (None, 1, false),
        };
        self.toks.expect(&Tok::Semi)?;
        if instance.is_none() {
            for field in &fields {
                self.check_redeclare(&field.name)?;
            }
        }
        self.uniform_block_names.push(block.clone());
        let block_ty = self.b.define_interface_block(&block, fields)?;
        let signature = self.uniform_block_signature(
            &block_ty,
            block_row_major,
            is_array,
            array_len,
            &field_row_major,
        );
        self.uniform_blocks.push((block.clone(), signature));
        let layout = self.std140_block_layout(&block_ty, &field_row_major, block_row_major)?;
        let data_size = layout
            .size
            .checked_mul(4)
            .ok_or("uniform block is too large")?;
        if !is_array {
            // The block starts on a vec4 boundary and every member follows std140 alignment.
            let base = std140_round_up(u32::from(self.uniform_f32), STD140_STRIDE);
            let end = base
                .checked_add(layout.size)
                .ok_or("uniform block is too large")?;
            self.uniform_f32 =
                u16::try_from(end).map_err(|_| "uniform block is too large".to_string())?;
            match instance {
                Some(name) => {
                    let value = self.std140_value(
                        &block,
                        &block_ty,
                        base,
                        Some(&block),
                        block_row_major,
                        None,
                        Some(&field_row_major),
                        data_size,
                        false,
                    )?;
                    self.b.declare_at(name, value, false, self.toks.pos);
                }
                None => {
                    // Block members are visible unqualified; bind each one to its own range.
                    let fields = self
                        .b
                        .struct_def(&block_ty)
                        .map(|def| def.fields.clone())
                        .ok_or("unknown uniform block")?;
                    let mut offset = base;
                    for (index, field) in fields.into_iter().enumerate() {
                        let row_major = field_row_major
                            .get(index)
                            .copied()
                            .unwrap_or(block_row_major);
                        let field_layout = self.std140_layout(&field.ty, row_major)?;
                        offset = std140_round_up(offset, field_layout.align);
                        if self.b.lookup_ref(&field.name).is_some() {
                            return Err(format!(
                                "uniform block member '{}' is already declared",
                                field.name
                            ));
                        }
                        let name = field.name.clone();
                        let value = self.std140_value(
                            &name,
                            &field.ty,
                            offset,
                            Some(&block),
                            row_major,
                            field.precision,
                            None,
                            data_size,
                            field.unsigned,
                        )?;
                        self.b
                            .declare_at(field.name.clone(), value, false, self.toks.pos);
                        offset = offset
                            .checked_add(field_layout.size)
                            .ok_or("uniform block is too large")?;
                    }
                }
            }
        } else {
            let instance = instance.ok_or("a uniform block array needs an instance name")?;
            let stride = std140_round_up(layout.size, STD140_STRIDE);
            let first_base = std140_round_up(u32::from(self.uniform_f32), STD140_STRIDE);
            let total = stride
                .checked_mul(array_len)
                .ok_or("uniform block is too large")?;
            let end = first_base
                .checked_add(total)
                .ok_or("uniform block is too large")?;
            self.uniform_f32 =
                u16::try_from(end).map_err(|_| "uniform block is too large".to_string())?;
            let mut parts = Vec::with_capacity(array_len as usize);
            for i in 0..array_len {
                let base = first_base
                    .checked_add(i.checked_mul(stride).ok_or("uniform block is too large")?)
                    .ok_or("uniform block is too large")?;
                let block_name = format!("{block}[{i}]");
                parts.push(self.std140_value(
                    &block,
                    &block_ty,
                    base,
                    Some(&block_name),
                    block_row_major,
                    None,
                    Some(&field_row_major),
                    data_size,
                    false,
                )?);
            }
            let value = self
                .b
                .join(&Ty::array(block_ty.clone(), array_len), &parts)?;
            self.b.declare_at(instance, value, false, self.toks.pos);
        }
        Ok(())
    }

    /// Canonical block member and layout signature compared between shader stages.
    fn uniform_block_signature(
        &self,
        block_ty: &Ty,
        block_row_major: bool,
        is_array: bool,
        array_len: u32,
        field_row_major: &[bool],
    ) -> String {
        // WebGL 2 forbids `shared` and `packed`, so an omitted block layout means std140.
        let mut sig = String::from("std140");
        sig.push(if block_row_major { 'R' } else { 'C' });
        if is_array {
            sig.push_str(&format!("[{array_len}]"));
        }
        sig.push('{');
        if let Some(def) = self.b.struct_def(block_ty) {
            for (index, field) in def.fields.iter().enumerate() {
                sig.push_str(&field.name);
                sig.push(':');
                if field.unsigned && field.ty.kind() == Kind::Int {
                    sig.push('u');
                }
                sig.push_str(&self.type_signature(&field.ty, true));
                sig.push(':');
                sig.push_str(precision_tag(field.precision));
                sig.push(':');
                let row_major = field_row_major
                    .get(index)
                    .copied()
                    .unwrap_or(block_row_major);
                sig.push(if row_major { 'R' } else { 'C' });
                sig.push(';');
            }
        }
        sig.push('}');
        sig
    }

    /// std140 alignment and size of `ty`, in `f32` slots.
    fn std140_layout(&self, ty: &Ty, row_major: bool) -> Result<Std140, String> {
        Ok(match ty {
            Ty::Vec(_, n) => Std140 {
                align: match n {
                    1 => 1,
                    2 => 2,
                    _ => STD140_STRIDE,
                },
                size: u32::from(*n),
            },
            Ty::Mat { cols, rows } => {
                let vectors = if row_major { *rows } else { *cols };
                Std140 {
                    align: STD140_STRIDE,
                    size: STD140_STRIDE * u32::from(vectors),
                }
            }
            Ty::Array { elem, len } => {
                let inner = self.std140_layout(elem, row_major)?;
                let stride = std140_round_up(inner.size, STD140_STRIDE);
                let size = stride
                    .checked_mul(*len)
                    .ok_or("uniform block is too large")?;
                Std140 {
                    align: STD140_STRIDE,
                    size,
                }
            }
            Ty::Struct { .. } => {
                let def = self.b.struct_def(ty).ok_or("unknown struct")?;
                let mut offset = 0u32;
                let mut align = 1u32;
                for field in &def.fields {
                    let field_layout = self.std140_layout(&field.ty, row_major)?;
                    offset = std140_round_up(offset, field_layout.align);
                    offset = offset
                        .checked_add(field_layout.size)
                        .ok_or("uniform block is too large")?;
                    align = align.max(field_layout.align);
                }
                Std140 {
                    align: align.max(STD140_STRIDE),
                    size: std140_round_up(offset, STD140_STRIDE),
                }
            }
        })
    }

    /// std140 layout of a uniform block's top-level fields, honoring per-field matrix layout.
    fn std140_block_layout(
        &self,
        block_ty: &Ty,
        field_row_major: &[bool],
        default_row_major: bool,
    ) -> Result<Std140, String> {
        let def = self.b.struct_def(block_ty).ok_or("unknown uniform block")?;
        let mut offset = 0u32;
        let mut align = 1u32;
        for (index, field) in def.fields.iter().enumerate() {
            let row_major = field_row_major
                .get(index)
                .copied()
                .unwrap_or(default_row_major);
            let field_layout = self.std140_layout(&field.ty, row_major)?;
            offset = std140_round_up(offset, field_layout.align);
            offset = offset
                .checked_add(field_layout.size)
                .ok_or("uniform block is too large")?;
            align = align.max(field_layout.align);
        }
        Ok(Std140 {
            align: align.max(STD140_STRIDE),
            size: std140_round_up(offset, STD140_STRIDE),
        })
    }

    /// Loads a std140 block value and records one uniform entry per flattened leaf.
    #[allow(clippy::too_many_arguments)]
    fn std140_value(
        &mut self,
        name: &str,
        ty: &Ty,
        base: u32,
        block: Option<&str>,
        row_major: bool,
        precision: Option<Precision>,
        field_row_major: Option<&[bool]>,
        data_size: u32,
        unsigned: bool,
    ) -> Result<Val, String> {
        if let Some(fields) = self.b.struct_def(ty).map(|def| def.fields.clone()) {
            let mut parts = Vec::with_capacity(fields.len());
            let mut offset = base;
            for (index, field) in fields.into_iter().enumerate() {
                let field_row_major = field_row_major
                    .and_then(|flags| flags.get(index).copied())
                    .unwrap_or(row_major);
                let field_layout = self.std140_layout(&field.ty, field_row_major)?;
                offset = std140_round_up(offset, field_layout.align);
                let field_name = format!("{name}.{}", field.name);
                parts.push(self.std140_value(
                    &field_name,
                    &field.ty,
                    offset,
                    block,
                    field_row_major,
                    field.precision,
                    None,
                    data_size,
                    field.unsigned,
                )?);
                offset = offset
                    .checked_add(field_layout.size)
                    .ok_or("uniform block is too large")?;
            }
            return self.b.join(ty, &parts);
        }
        match ty {
            Ty::Array { elem, len } => {
                let element_layout = self.std140_layout(elem, row_major)?;
                let stride = std140_round_up(element_layout.size, STD140_STRIDE);
                let mut parts = Vec::with_capacity(*len as usize);
                let mut offset = base;
                if self.b.struct_def(elem).is_none() {
                    let stride = u16::try_from(stride)
                        .map_err(|_| "uniform block is too large".to_string())?;
                    self.record_uniform(
                        name, ty, base, block, stride, precision, row_major, data_size, unsigned,
                    )?;
                }
                for i in 0..*len {
                    let element = format!("{name}[{i}]");
                    let value = if self.b.struct_def(elem).is_some() {
                        self.std140_value(
                            &element, elem, offset, block, row_major, precision, None, data_size,
                            false,
                        )?
                    } else {
                        let value = self.std140_scalar(&element, elem, offset, row_major)?;
                        if unsigned {
                            self.mark_unsigned(&value);
                        }
                        value
                    };
                    parts.push(value);
                    offset = offset
                        .checked_add(stride)
                        .ok_or("uniform block is too large")?;
                }
                self.b.join(ty, &parts)
            }
            Ty::Mat { .. } => {
                self.record_uniform(
                    name, ty, base, block, 0, precision, row_major, data_size, false,
                )?;
                self.std140_scalar(name, ty, base, row_major)
            }
            _ => {
                self.record_uniform(
                    name, ty, base, block, 0, precision, false, data_size, unsigned,
                )?;
                let value = self.std140_scalar(name, ty, base, false)?;
                if unsigned {
                    self.mark_unsigned(&value);
                }
                Ok(value)
            }
        }
    }

    /// Loads one scalar, vector or matrix at std140 offset `base`; matrix vectors are strided.
    fn std140_scalar(
        &mut self,
        _name: &str,
        ty: &Ty,
        base: u32,
        row_major: bool,
    ) -> Result<Val, String> {
        let Ty::Mat { cols, rows } = ty else {
            let offset =
                u16::try_from(base).map_err(|_| "uniform block is too large".to_string())?;
            return Ok(self.b.uniform_value(ty, offset));
        };
        let columns = u32::from(*cols);
        let row_count = u32::from(*rows);
        let mut parts = Vec::with_capacity(columns as usize);
        if row_major {
            for column in 0..columns {
                let mut lanes = Vec::with_capacity(row_count as usize);
                for row in 0..row_count {
                    let offset = base
                        .checked_add(row * STD140_STRIDE)
                        .and_then(|offset| offset.checked_add(column))
                        .ok_or("uniform block is too large")?;
                    let offset = u16::try_from(offset)
                        .map_err(|_| "uniform block is too large".to_string())?;
                    lanes.push(self.b.uniform_value(&Ty::FLOAT, offset));
                }
                parts.push(self.b.join(&Ty::vec(*rows), &lanes)?);
            }
        } else {
            for column in 0..columns {
                let offset = base
                    .checked_add(column * STD140_STRIDE)
                    .ok_or("uniform block is too large")?;
                let offset =
                    u16::try_from(offset).map_err(|_| "uniform block is too large".to_string())?;
                parts.push(self.b.uniform_value(&Ty::vec(*rows), offset));
            }
        }
        self.b.join(ty, &parts)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_uniform(
        &mut self,
        name: &str,
        ty: &Ty,
        base: u32,
        block: Option<&str>,
        array_stride: u16,
        precision: Option<Precision>,
        row_major: bool,
        data_size: u32,
        unsigned: bool,
    ) -> Result<(), String> {
        let offset = u16::try_from(base).map_err(|_| "uniform block is too large".to_string())?;
        let (elem, array_len, is_array) = match ty {
            Ty::Array { elem, len } => (elem.as_ref(), *len, true),
            _ => (ty, 1, false),
        };
        let is_matrix = matches!(elem, Ty::Mat { .. });
        let in_block = block.is_some();
        self.uniforms.push(UniformDesc {
            name: name.to_string(),
            ty: gl_type_of_unsigned(elem, unsigned),
            array_len,
            is_array,
            offset,
            sampler_slot: None,
            block_name: block.map(str::to_string),
            array_stride,
            matrix_stride: if in_block && is_matrix { 16 } else { 0 },
            is_row_major: in_block && is_matrix && row_major,
            block_data_size: if in_block { data_size } else { 0 },
            is_std140: in_block,
            precision,
        });
        Ok(())
    }

    /// Reserves `ty`'s scalars in the flat uniform buffer, records reflection, and loads it.
    fn flatten_uniform_value(
        &mut self,
        name: String,
        ty: &Ty,
        block: Option<&str>,
        precision: Option<Precision>,
        unsigned: bool,
    ) -> Result<Val, String> {
        if let Some(fields) = self.b.struct_def(ty).map(|def| def.fields.clone()) {
            let mut parts = Vec::with_capacity(fields.len());
            for field in fields {
                let field_name = format!("{name}.{}", field.name);
                if let Some(kind) = field.sampler {
                    let (len, is_array) = match &field.ty {
                        Ty::Array { len, .. } => (*len, true),
                        _ => (1, false),
                    };
                    let precision = field.precision.unwrap_or(Precision::Lowp);
                    self.sampler_uniform(field_name, kind, len, is_array, precision)?;
                    parts.push(self.b.zero(&field.ty));
                    continue;
                }
                parts.push(self.flatten_uniform_value(
                    field_name,
                    &field.ty,
                    block,
                    field.precision,
                    field.unsigned,
                )?);
            }
            return self.b.join(ty, &parts);
        }
        if let Ty::Array { elem, len } = ty {
            if self.b.struct_def(elem).is_some() {
                let mut parts = Vec::with_capacity(*len as usize);
                for i in 0..*len {
                    let element = format!("{name}[{i}]");
                    parts.push(self.flatten_uniform_value(element, elem, block, precision, false)?);
                }
                return self.b.join(ty, &parts);
            }
        }
        let (elem, len): (&Ty, u32) = match ty {
            Ty::Array { elem, len } => (elem.as_ref(), *len),
            _ => (ty, 1),
        };
        let is_array = matches!(ty, Ty::Array { .. });
        let total = elem.lanes() * len as usize;
        let offset = self.uniform_f32;
        self.uniform_f32 = self
            .uniform_f32
            .checked_add(u16::try_from(total).map_err(|_| "uniform is too large".to_string())?)
            .ok_or("too many uniform scalars")?;
        self.uniforms.push(UniformDesc {
            name,
            ty: gl_type_of_unsigned(elem, unsigned),
            array_len: len,
            is_array,
            offset,
            sampler_slot: None,
            block_name: block.map(str::to_string),
            array_stride: 0,
            matrix_stride: 0,
            is_row_major: false,
            block_data_size: 0,
            is_std140: false,
            precision,
        });
        let value = self.b.uniform_value(ty, offset);
        if unsigned {
            self.mark_unsigned(&value);
        }
        Ok(value)
    }

    fn uniform_declaration(
        &mut self,
        type_name: &str,
        type_suffix: ArraySuffix,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        let precision = self.resolve_precision(type_name, ty, quals.precision)?;
        loop {
            let decl_pos = self.toks.pos;
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            self.check_redeclare(&name)?;
            let name_suffix = self.array_suffix()?;
            if let Some(kind) = sampler_kind(type_name, self.version) {
                if type_suffix != ArraySuffix::None && name_suffix != ArraySuffix::None {
                    return Err(format!("'{name}': arrays of arrays are not supported"));
                }
                let suffix = if type_suffix != ArraySuffix::None {
                    type_suffix
                } else {
                    name_suffix
                };
                let (len, is_array) = match suffix {
                    ArraySuffix::None => (1, false),
                    ArraySuffix::Sized(n) => (n, true),
                    ArraySuffix::Unsized => {
                        return Err(format!("sampler array '{name}' needs a size"))
                    }
                };
                self.sampler_uniform(
                    name,
                    kind,
                    len,
                    is_array,
                    self.resolve_sampler_precision(type_name, kind, quals.precision)?,
                )?;
            } else {
                let (ty, _len, _is_array) =
                    self.declarator_type(ty, type_suffix, name_suffix, None, &name)?;
                self.check_lanes(&ty, || format!("uniform '{name}'"))?;
                if let Some(sig) = self.struct_type_signature(&ty, true) {
                    self.uniform_structs.push((name.clone(), sig));
                }
                let unsigned = Self::is_unsigned_name(type_name);
                let value =
                    self.flatten_uniform_value(name.clone(), &ty, None, precision, unsigned)?;
                let binding = self.b.declare_at(name, value, false, decl_pos);
                if unsigned {
                    self.mark_unsigned(&binding.val);
                }
            }
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn sampler_uniform_declaration(
        &mut self,
        type_name: &str,
        kind: SamplerKind,
        type_suffix: ArraySuffix,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        let precision = self.resolve_sampler_precision(type_name, kind, quals.precision)?;
        loop {
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            self.check_redeclare(&name)?;
            let name_suffix = self.array_suffix()?;
            if type_suffix != ArraySuffix::None && name_suffix != ArraySuffix::None {
                return Err(format!("'{name}': arrays of arrays are not supported"));
            }
            let suffix = if type_suffix != ArraySuffix::None {
                type_suffix
            } else {
                name_suffix
            };
            let (len, is_array) = match suffix {
                ArraySuffix::None => (1, false),
                ArraySuffix::Sized(n) => (n, true),
                ArraySuffix::Unsized => return Err(format!("sampler array '{name}' needs a size")),
            };
            self.sampler_uniform(name, kind, len, is_array, precision)?;
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn sampler_uniform(
        &mut self,
        name: String,
        kind: SamplerKind,
        len: u32,
        is_array: bool,
        precision: Precision,
    ) -> Result<(), String> {
        let slot = self.sampler_count;
        let count =
            u8::try_from(len).map_err(|_| format!("sampler array '{name}' is too large"))?;
        self.sampler_count = self
            .sampler_count
            .checked_add(count)
            .ok_or("too many samplers")?;
        let gl = sampler_gl_type(kind);
        let desc_name = name.clone();
        self.set_sampler(name, (slot, kind, gl, len));
        self.uniforms.push(UniformDesc {
            name: desc_name,
            ty: gl,
            array_len: len,
            is_array,
            offset: slot as u16,
            sampler_slot: Some(slot),
            block_name: None,
            array_stride: 0,
            matrix_stride: 0,
            is_row_major: false,
            block_data_size: 0,
            is_std140: false,
            precision: Some(precision),
        });
        Ok(())
    }

    fn attribute_declaration(
        &mut self,
        type_name: &str,
        type_suffix: ArraySuffix,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        if self.stage != ShaderStage::Vertex {
            return Err("attributes are only allowed in vertex shaders".into());
        }
        if self.b.struct_def(ty).is_some() {
            return Err(format!("attribute type '{type_name}' cannot be a struct"));
        }
        if self.version == Version::Essl100
            && !matches!(ty, Ty::Vec(Kind::Float, 1..=4) | Ty::Mat { .. })
        {
            return Err(format!(
                "attribute type '{type_name}' must be a float scalar, vector or matrix"
            ));
        }
        if type_suffix != ArraySuffix::None {
            return Err("attribute arrays are not supported".into());
        }
        let _ = self.resolve_precision(type_name, ty, quals.precision)?;
        let unsigned = Self::is_unsigned_name(type_name);
        loop {
            let decl_pos = self.toks.pos;
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            self.check_redeclare(&name)?;
            if *self.toks.peek() == Tok::LBracket {
                return Err("attribute arrays are not supported".into());
            }
            // A matrix attribute consumes one location per column, so later attributes do not
            // reuse its slots. Active attribute count is a link-time limit: shaders declaring
            // more than MAX_VERTEX_ATTRIBS inputs compile, then fail to link.
            let locations = attribute_locations(ty);
            let slot = self
                .attrib_index
                .checked_mul(4)
                .and_then(|slot| u16::try_from(slot).ok())
                .filter(|&slot| u32::from(slot) + ty.lanes() as u32 <= u32::from(u16::MAX))
                .ok_or("too many vertex attributes")?;
            self.attrib_index = self
                .attrib_index
                .checked_add(locations)
                .ok_or("too many vertex attributes")?;
            self.attribs.push(AttribDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of_unsigned(ty, unsigned),
                slot_start: slot,
                active: true,
            });
            let value = self.b.load_input(ty, slot);
            if unsigned {
                self.mark_unsigned(&value);
            }
            self.b.declare_at(name, value, false, decl_pos);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn validate_varying_type(
        &self,
        ty: &Ty,
        quals: &Qualifiers,
        direction: &str,
    ) -> Result<(), String> {
        let elem = elem_of(ty);
        match self.version {
            Version::Essl100 => {
                if matches!(elem, Ty::Vec(Kind::Int | Kind::Bool, _) | Ty::Struct { .. }) {
                    return Err(format!(
                        "a GLSL ES 1.00 varying {direction} must be floating-point, found {ty}"
                    ));
                }
            }
            Version::Essl300 => match elem {
                Ty::Vec(Kind::Bool, _) => {
                    return Err(format!("a varying {direction} cannot be boolean"));
                }
                Ty::Vec(Kind::Int, _) if !quals.flat => {
                    return Err(format!(
                        "an integer varying {direction} must be qualified 'flat'"
                    ));
                }
                Ty::Struct { .. }
                    if matches!(ty, Ty::Array { .. }) || self.type_contains_array(elem) =>
                {
                    return Err(format!(
                        "a struct varying {direction} cannot be an array or contain one"
                    ));
                }
                Ty::Struct { .. } if self.struct_has_nested_struct(elem) => {
                    return Err(format!(
                        "a struct varying {direction} cannot contain a nested struct"
                    ));
                }
                _ => {}
            },
        }
        Ok(())
    }

    fn varying_out_declaration(
        &mut self,
        type_name: &str,
        type_suffix: ArraySuffix,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        if self.version == Version::Essl100 && quals.output {
            return Err("'out' needs GLSL ES 3.00; use 'varying'".into());
        }
        let _ = self.resolve_precision(type_name, ty, quals.precision)?;
        let unsigned = Self::is_unsigned_name(type_name);
        loop {
            let decl_pos = self.toks.pos;
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            self.check_redeclare(&name)?;
            let array = self.array_suffix()?;
            let (ty, len, _) = self.declarator_type(ty, type_suffix, array, None, &name)?;
            self.check_lanes(&ty, || format!("varying '{name}'"))?;
            self.validate_varying_type(&ty, quals, "output")?;
            let struct_sig = self.struct_type_signature(&ty, false);
            let slot = self.varying_slots;
            let count =
                u16::try_from(ty.lanes()).map_err(|_| "varying is too large".to_string())?;
            self.varying_slots = self
                .varying_slots
                .checked_add(count)
                .ok_or("too many varying slots")?;
            let index = self.varyings.len();
            self.varyings.push(VaryingDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of_unsigned(elem_of(&ty), unsigned),
                array_len: len,
                flat: quals.flat,
                is_invariant: quals.invariant
                    || (self.global_invariant && self.stage == ShaderStage::Vertex),
                slot_start: slot,
                struct_sig,
                scalar_count: count,
                active: true,
            });
            let value = self.b.alloc(&ty);
            if unsigned {
                self.mark_unsigned(&value);
            }
            self.b.declare_at(name, value, true, decl_pos);
            self.varying_out.push((index, slot, ty));
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn varying_in_declaration(
        &mut self,
        type_name: &str,
        type_suffix: ArraySuffix,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        if self.version == Version::Essl100 && quals.input && self.stage == ShaderStage::Fragment {
            return Err("'in' needs GLSL ES 3.00; use 'varying'".into());
        }
        if self.version == Version::Essl300
            && quals.invariant
            && self.stage == ShaderStage::Fragment
        {
            return Err("'invariant' cannot qualify a fragment shader input".into());
        }
        let _ = self.resolve_precision(type_name, ty, quals.precision)?;
        let unsigned = Self::is_unsigned_name(type_name);
        loop {
            let decl_pos = self.toks.pos;
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            self.check_redeclare(&name)?;
            let array = self.array_suffix()?;
            let (ty, len, _) = self.declarator_type(ty, type_suffix, array, None, &name)?;
            self.check_lanes(&ty, || format!("varying '{name}'"))?;
            self.validate_varying_type(&ty, quals, "input")?;
            let struct_sig = self.struct_type_signature(&ty, false);
            let slot = self.varying_slots;
            let count =
                u16::try_from(ty.lanes()).map_err(|_| "varying is too large".to_string())?;
            self.varying_slots = self
                .varying_slots
                .checked_add(count)
                .ok_or("too many varying slots")?;
            self.varyings.push(VaryingDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of_unsigned(elem_of(&ty), unsigned),
                array_len: len,
                flat: quals.flat,
                is_invariant: quals.invariant,
                slot_start: slot,
                struct_sig,
                scalar_count: count,
                active: true,
            });
            let value = self.b.load_input(&ty, slot);
            if unsigned {
                self.mark_unsigned(&value);
            }
            self.b.declare_at(name, value, false, decl_pos);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn color_output_declaration(
        &mut self,
        type_name: &str,
        type_suffix: ArraySuffix,
        ty: &Ty,
        quals: &Qualifiers,
    ) -> Result<(), String> {
        if self.version == Version::Essl100 {
            return Err("'out' needs GLSL ES 3.00; write gl_FragColor".into());
        }
        let _ = self.resolve_precision(type_name, ty, quals.precision)?;
        let name = self.toks.expect_ident()?;
        validate_user_ident(&name, self.version, self.ident_limit)?;
        let name_suffix = self.array_suffix()?;
        if type_suffix != ArraySuffix::None && name_suffix != ArraySuffix::None {
            return Err(format!("'{name}': arrays of arrays are not supported"));
        }
        let suffix = if type_suffix != ArraySuffix::None {
            type_suffix
        } else {
            name_suffix
        };
        let (array_len, is_array) = match suffix {
            ArraySuffix::None => (1u32, false),
            ArraySuffix::Sized(n) => (n, true),
            ArraySuffix::Unsized => {
                return Err(format!("fragment output array '{name}' needs a size"));
            }
        };
        if !matches!(ty, Ty::Vec(Kind::Float | Kind::Int, 1..=4)) {
            return Err(format!(
                "the fragment output must be a float or integer scalar or vector, found {ty}"
            ));
        }
        self.toks.expect(&Tok::Semi)?;
        // MapLibre declares `out vec4 fragColor;` in its prelude and `out highp vec4
        // fragColor;` again in the body: one variable, so reuse its binding and slot.
        if let Some(existing) = self.color_out.iter().find(|other| other.name == name) {
            if let Some(location) = quals.location {
                if existing.location != location {
                    return Err(format!(
                        "fragment output '{name}' redeclared at location {location}"
                    ));
                }
            }
            return Ok(());
        }
        let width = if is_array { array_len } else { 1 };
        let location = match quals.location {
            Some(location) => {
                if self
                    .color_out
                    .first()
                    .is_some_and(|out| !out.explicit_location)
                    && self.color_out.len() == 1
                {
                    let first = &self.color_out[0];
                    return Err(format!(
                        "fragment output '{}' needs an explicit layout(location = ...)",
                        first.name
                    ));
                }
                if location
                    .checked_add(width)
                    .is_none_or(|end| end > MAX_MRT_OUTPUTS as u32)
                {
                    return Err(format!(
                        "fragment output '{name}' at location {location} needs {width} location(s), exceeding {MAX_MRT_OUTPUTS}"
                    ));
                }
                location
            }
            None => {
                // GLES 3.0 §4.3.8.2: a lone output defaults to location 0, but multiple
                // fragment outputs each need an explicit location.
                if !self.color_out.is_empty() {
                    return Err(format!(
                        "fragment output '{name}' needs an explicit layout(location = ...)"
                    ));
                }
                if width > MAX_MRT_OUTPUTS as u32 {
                    return Err(format!(
                        "fragment output '{name}' needs more than {MAX_MRT_OUTPUTS} locations"
                    ));
                }
                0
            }
        };
        let end = location + width;
        for other in &self.color_out {
            let other_end = other.location + other.width();
            if location < other_end && other.location < end {
                let shared = location.max(other.location);
                return Err(format!("two fragment outputs share location {shared}"));
            }
        }
        let full_ty = if is_array {
            Ty::array(ty.clone(), array_len)
        } else {
            ty.clone()
        };
        self.check_lanes(&full_ty, || format!("fragment output '{name}'"))?;
        let unsigned = Self::is_unsigned_name(type_name);
        let value = self.b.alloc(&full_ty);
        if unsigned {
            self.mark_unsigned(&value);
        }
        self.b.declare_at(name.clone(), value, true, self.toks.pos);
        self.color_out.push(ColorOutput {
            name,
            location,
            ty: ty.clone(),
            unsigned,
            array_len,
            is_array,
            explicit_location: quals.location.is_some(),
        });
        Ok(())
    }

    // -- Builtins ---------------------------------------------------------------------------

    pub(super) fn predeclare(&mut self, mut uses: BuiltinUses) -> Result<(), String> {
        match self.stage {
            ShaderStage::Vertex => {
                let pos = self.b.alloc(&Ty::vec(4));
                let z = self.b.const_f32(0.0).lane(0);
                let w = self.b.const_f32(1.0).lane(0);
                for l in 0..4 {
                    let src = if l == 3 { w } else { z };
                    let dst = pos.lane(l);
                    self.b.emit(Op::Mov { dst, src });
                }
                self.b.bind(
                    "gl_Position".into(),
                    Binding {
                        val: pos,
                        mutable: true,
                        depth: 0,
                        decl_pos: 0,
                    },
                );
                if uses.point_size {
                    self.point_size = true;
                    let size = self.b.alloc(&Ty::FLOAT);
                    self.b.bind(
                        "gl_PointSize".into(),
                        Binding {
                            val: size,
                            mutable: true,
                            depth: 0,
                            decl_pos: 0,
                        },
                    );
                }
                if uses.vertex_id {
                    let v = self.b.load_builtin(builtin_id::VERTEX_ID);
                    self.b
                        .declare("gl_VertexID".into(), v.retyped(Ty::INT), false);
                }
                if uses.instance_id {
                    let v = self.b.load_builtin(builtin_id::INSTANCE_ID);
                    self.b
                        .declare("gl_InstanceID".into(), v.retyped(Ty::INT), false);
                }
            }
            ShaderStage::Fragment => {
                if uses.frag_coord {
                    self.frag_coord = true;
                    let lanes = [
                        self.b.load_builtin(builtin_id::FRAG_COORD_X),
                        self.b.load_builtin(builtin_id::FRAG_COORD_Y),
                        self.b.load_builtin(builtin_id::FRAG_COORD_Z),
                        self.b.load_builtin(builtin_id::FRAG_COORD_W),
                    ];
                    let coord = self.b.join(&Ty::vec(4), &lanes)?;
                    self.b.declare("gl_FragCoord".into(), coord, false);
                }
                if uses.front_facing {
                    let v = self.b.load_builtin(builtin_id::FRONT_FACING);
                    let v = self.b.convert(&v, Kind::Bool);
                    self.b.declare("gl_FrontFacing".into(), v, false);
                }
                if uses.point_coord {
                    let x = self.b.load_builtin(builtin_id::POINT_COORD_X);
                    let y = self.b.load_builtin(builtin_id::POINT_COORD_Y);
                    let coord = self.b.join(&Ty::vec(2), &[x, y])?;
                    self.b.declare("gl_PointCoord".into(), coord, false);
                }
                // `gl_FragDepth` (ES 3.00) and `gl_FragDepthEXT` (`EXT_frag_depth`) are the same
                // write-only float output, stored to `frag_out::DEPTH` when `main` exits.
                let depth_names = [
                    ("gl_FragDepth", uses.frag_depth),
                    ("gl_FragDepthEXT", uses.frag_depth_ext),
                ];
                for (name, present) in depth_names {
                    if !present || !self.may_write(0, uses.token_end, name) {
                        continue;
                    }
                    let reg = match self.frag_depth {
                        Some(reg) => reg,
                        None => {
                            let value = self.b.alloc(&Ty::FLOAT);
                            self.frag_depth = Some(value.lane(0));
                            value.lane(0)
                        }
                    };
                    self.writes_frag_depth = true;
                    let value = self.b.scalar_at(reg);
                    self.b.bind(
                        name.to_string(),
                        Binding {
                            val: value,
                            mutable: true,
                            depth: 0,
                            decl_pos: 0,
                        },
                    );
                }
                let mut frag_data = std::mem::take(&mut uses.frag_data);
                frag_data.sort_unstable();
                frag_data.dedup();
                if frag_data.is_empty()
                    && self.color_out.is_empty()
                    && self.version == Version::Essl100
                {
                    let out = self.b.alloc(&Ty::vec(4));
                    self.b.bind(
                        "gl_FragColor".into(),
                        Binding {
                            val: out,
                            mutable: true,
                            depth: 0,
                            decl_pos: 0,
                        },
                    );
                    self.color_out.push(ColorOutput {
                        name: "gl_FragColor".into(),
                        location: 0,
                        ty: Ty::vec(4),
                        unsigned: false,
                        array_len: 1,
                        is_array: false,
                        explicit_location: true,
                    });
                } else {
                    for index in frag_data {
                        let regs = self.b.alloc(&Ty::vec(4));
                        self.frag_data.push((index, regs));
                    }
                }
            }
        }
        Ok(())
    }

    /// Declares the ES 3.00 implementation limits and `gl_DepthRange` when the source uses them.
    pub(super) fn predeclare_builtin_constants(
        &mut self,
        uses: &BuiltinUses,
    ) -> Result<(), String> {
        // Matches `MAX_COMBINED_TEXTURE_IMAGE_UNITS` reported by `gl.getParameter`.
        const MAX_COMBINED_TEXTURE_IMAGE_UNITS: f32 = 32.0;
        let max_combined_texture_image_units =
            MAX_COMBINED_TEXTURE_IMAGE_UNITS.max(MAX_SAMPLERS as f32);
        let limits = [
            (
                "gl_MaxVertexAttribs",
                (MAX_ATTRIB_SLOTS / 4) as f32,
                uses.max_vertex_attribs,
            ),
            (
                "gl_MaxTextureImageUnits",
                MAX_SAMPLERS as f32,
                uses.max_texture_image_units,
            ),
            (
                "gl_MaxVertexTextureImageUnits",
                MAX_SAMPLERS as f32,
                uses.max_vertex_texture_image_units,
            ),
            (
                "gl_MaxCombinedTextureImageUnits",
                max_combined_texture_image_units,
                uses.max_combined_texture_image_units,
            ),
            (
                "gl_MaxDrawBuffers",
                if self.api == GlApi::WebGl1 && !self.supported.ext_draw_buffers {
                    1.0
                } else {
                    MAX_MRT_OUTPUTS as f32
                },
                uses.max_draw_buffers,
            ),
            (
                "gl_MaxVertexUniformVectors",
                256.0,
                uses.max_vertex_uniform_vectors,
            ),
            (
                "gl_MaxFragmentUniformVectors",
                224.0,
                uses.max_fragment_uniform_vectors,
            ),
            (
                "gl_MaxVaryingVectors",
                (MAX_VARYING_SLOTS / 4) as f32,
                uses.max_varying_vectors,
            ),
            (
                "gl_MaxVertexOutputVectors",
                16.0,
                uses.max_vertex_output_vectors,
            ),
            (
                "gl_MaxFragmentInputVectors",
                16.0,
                uses.max_fragment_input_vectors,
            ),
            (
                "gl_MinProgramTexelOffset",
                -8.0,
                uses.min_program_texel_offset,
            ),
            (
                "gl_MaxProgramTexelOffset",
                7.0,
                uses.max_program_texel_offset,
            ),
        ];
        for (name, value, used) in limits {
            if used {
                let v = self.b.constant(Kind::Int, value);
                self.b.declare(name.to_string(), v, false);
            }
        }
        if uses.depth_range {
            let ty = match self.b.struct_named("gl_DepthRangeParameters") {
                Some(ty) => ty,
                None => self.b.define_struct(
                    "gl_DepthRangeParameters",
                    vec![
                        StructFieldInit {
                            name: "near".to_string(),
                            ty: Ty::FLOAT,
                            precision: Some(Precision::Highp),
                            unsigned: false,
                            sampler: None,
                        },
                        StructFieldInit {
                            name: "far".to_string(),
                            ty: Ty::FLOAT,
                            precision: Some(Precision::Highp),
                            unsigned: false,
                            sampler: None,
                        },
                        StructFieldInit {
                            name: "diff".to_string(),
                            ty: Ty::FLOAT,
                            precision: Some(Precision::Highp),
                            unsigned: false,
                            sampler: None,
                        },
                    ],
                )?,
            };
            let base = self.uniform_f32;
            self.uniform_f32 = base.checked_add(3).ok_or("too many uniform scalars")?;
            let near = self.b.uniform_value(&Ty::FLOAT, base);
            let far = self.b.uniform_value(&Ty::FLOAT, base + 1);
            let diff = self.b.uniform_value(&Ty::FLOAT, base + 2);
            for (index, field) in ["near", "far", "diff"].into_iter().enumerate() {
                self.uniforms.push(UniformDesc {
                    name: format!("gl_DepthRange.{field}"),
                    ty: GlType::Float,
                    array_len: 1,
                    is_array: false,
                    offset: base + index as u16,
                    sampler_slot: None,
                    block_name: None,
                    array_stride: 0,
                    matrix_stride: 0,
                    is_row_major: false,
                    block_data_size: 0,
                    is_std140: false,
                    precision: Some(Precision::Highp),
                });
            }
            let value = self.b.join(&ty, &[near, far, diff])?;
            self.b.declare("gl_DepthRange".to_string(), value, false);
        }
        Ok(())
    }

    /// Collects builtin identifiers, `gl_FragData` indices and the token end in one pass.
    pub(super) fn scan_builtin_uses(&self) -> Result<BuiltinUses, String> {
        let mut uses = BuiltinUses::default();
        let mut i = 0;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => {
                    uses.token_end = i;
                    return Ok(uses);
                }
                Tok::Ident(s) => match s.as_bytes() {
                    b"gl_PointSize" => uses.point_size = true,
                    b"gl_VertexID" => uses.vertex_id = true,
                    b"gl_InstanceID" => uses.instance_id = true,
                    b"gl_FragCoord" => uses.frag_coord = true,
                    b"gl_FrontFacing" => uses.front_facing = true,
                    b"gl_PointCoord" => uses.point_coord = true,
                    b"gl_FragDepth" => {
                        if self.version == Version::Essl100 {
                            return Err("gl_FragDepth needs GLSL ES 3.00 (#version 300 es)".into());
                        }
                        uses.frag_depth = true;
                    }
                    b"gl_FragDepthEXT" => {
                        if self.version == Version::Essl300 {
                            return Err(
                                "gl_FragDepthEXT is not available in GLSL ES 3.00; use gl_FragDepth"
                                    .into(),
                            );
                        }
                        if !self.active_extensions(self.toks.line_at(i)).ext_frag_depth {
                            return Err(
                                "gl_FragDepthEXT needs #extension GL_EXT_frag_depth : enable"
                                    .into(),
                            );
                        }
                        uses.frag_depth_ext = true;
                    }
                    b"gl_MaxVertexAttribs" => uses.max_vertex_attribs = true,
                    b"gl_MaxTextureImageUnits" => uses.max_texture_image_units = true,
                    b"gl_MaxVertexTextureImageUnits" => {
                        uses.max_vertex_texture_image_units = true;
                    }
                    b"gl_MaxCombinedTextureImageUnits" => {
                        uses.max_combined_texture_image_units = true;
                    }
                    b"gl_MaxDrawBuffers" => uses.max_draw_buffers = true,
                    b"gl_MaxVertexUniformVectors" => uses.max_vertex_uniform_vectors = true,
                    b"gl_MaxFragmentUniformVectors" => uses.max_fragment_uniform_vectors = true,
                    b"gl_MaxVaryingVectors" => uses.max_varying_vectors = true,
                    b"gl_MaxVertexOutputVectors" => uses.max_vertex_output_vectors = true,
                    b"gl_MaxFragmentInputVectors" => uses.max_fragment_input_vectors = true,
                    b"gl_MinProgramTexelOffset" => uses.min_program_texel_offset = true,
                    b"gl_MaxProgramTexelOffset" => uses.max_program_texel_offset = true,
                    b"gl_DepthRange" => uses.depth_range = true,
                    b"gl_FragData"
                        if self.version == Version::Essl100
                            && *self.toks.tok(i + 1) == Tok::LBracket =>
                    {
                        match (self.toks.tok(i + 2), self.toks.tok(i + 3)) {
                            (Tok::Int(n), Tok::RBracket)
                                if (0..MAX_MRT_OUTPUTS as i64).contains(n) =>
                            {
                                uses.frag_data.push(*n as usize);
                            }
                            (Tok::Int(_), Tok::RBracket) => {}
                            _ => {
                                for index in 0..MAX_MRT_OUTPUTS {
                                    uses.frag_data.push(index);
                                }
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            i += 1;
        }
    }

    pub(super) fn store_stage_outputs(&mut self) -> Result<(), String> {
        match self.stage {
            ShaderStage::Vertex => {
                let pos = self
                    .b
                    .lookup_ref("gl_Position")
                    .ok_or("missing gl_Position")?
                    .value();
                self.b.store_output(vert_out::POSITION, &pos);
                if self.point_size {
                    let size = self
                        .b
                        .lookup_ref("gl_PointSize")
                        .ok_or("missing gl_PointSize")?
                        .value();
                    self.b.store_output(vert_out::POINT_SIZE, &size);
                }
                for (index, slot, _) in &self.varying_out {
                    let name = self
                        .varyings
                        .get(*index)
                        .map(|v| v.name.as_str())
                        .ok_or("missing varying")?;
                    let value = self
                        .b
                        .lookup_ref(name)
                        .ok_or_else(|| format!("missing varying '{name}'"))?
                        .value();
                    self.b.store_output(vert_out::VARYING_BASE + *slot, &value);
                }
            }
            ShaderStage::Fragment => {
                // A GLSL ES 3.00 fragment shader may declare no outputs; it then stores nothing.
                if self.color_out.is_empty() && self.frag_data.is_empty() {
                    return Ok(());
                }
                // Depth comes first: `ReturnVec4` retires the lanes it writes.
                if let Some(reg) = self.frag_depth {
                    let depth = self.b.scalar_at(reg);
                    self.b.store_output(frag_out::DEPTH, &depth);
                }
                // `ReturnVec4` writes output slot 0; any other layout stores each slot.
                let single_zero = match self.color_out.as_slice() {
                    [out] if !out.is_array && out.location == 0 => Some(out.name.as_str()),
                    _ => None,
                };
                let broadcast = single_zero == Some("gl_FragColor")
                    && self.frag_data.is_empty()
                    && self.version == Version::Essl100
                    && self.extensions.final_state().ext_draw_buffers;
                self.broadcast_frag_color = broadcast;
                if let Some(name) = single_zero.filter(|_| self.frag_data.is_empty()) {
                    let value = self
                        .b
                        .lookup_ref(name)
                        .ok_or_else(|| format!("missing output '{name}'"))?
                        .value();
                    let value = self.color_output_vec4(&value)?;
                    if broadcast {
                        for slot in 1..MAX_MRT_OUTPUTS {
                            self.b.store_output((slot * 4) as u16, &value);
                        }
                    }
                    self.b.return_vec4(&value)?;
                } else {
                    for i in 0..self.color_out.len() {
                        let out = self.color_out[i].clone();
                        let value = self
                            .b
                            .lookup_ref(&out.name)
                            .ok_or_else(|| format!("missing output '{}'", out.name))?
                            .value();
                        if out.is_array {
                            let elem_lanes = out.ty.lanes();
                            for k in 0..out.array_len {
                                let elem = value
                                    .try_part(out.ty.clone(), k as usize * elem_lanes)
                                    .ok_or_else(|| {
                                        format!("output '{}' element {k} is out of range", out.name)
                                    })?;
                                let value = self.color_output_vec4(&elem)?;
                                self.b.store_output(((out.location + k) * 4) as u16, &value);
                            }
                        } else {
                            let value = self.color_output_vec4(&value)?;
                            self.b.store_output((out.location * 4) as u16, &value);
                        }
                    }
                }
                for (index, regs) in &self.frag_data {
                    self.b.store_output((*index * 4) as u16, regs);
                }
            }
        }
        Ok(())
    }

    /// Pads a fragment color output of 1..=4 lanes with zeros to the four lanes that
    /// `ReturnVec4` and `StoreOutput` write.
    fn color_output_vec4(&mut self, value: &Val) -> Result<Val, String> {
        if matches!(value.ty, Ty::Vec(_, 4)) {
            return Ok(value.clone().retyped(Ty::vec(4)));
        }
        let zero = self.b.const_f32(0.0);
        let mut parts = Vec::with_capacity(4);
        parts.push(value.clone());
        for _ in value.ty.lanes()..4 {
            parts.push(zero.clone());
        }
        self.b.join(&Ty::vec(4), &parts)
    }

    // -- Declarations and qualifiers --------------------------------------------------------

    pub(crate) fn struct_declaration(&mut self, global: bool) -> Result<(), String> {
        let (_, ty) = self.struct_definition()?;
        // `struct S { ... } v;` declares a variable inline; a lone `;` ends the definition.
        let leading_comma = self.toks.eat(&Tok::Comma);
        if !leading_comma && self.toks.eat(&Tok::Semi) {
            return Ok(());
        }
        self.declare_struct_variables(&ty, false, global)
    }

    /// Parses `struct Name { fields }` and defines its type, leaving the cursor after `}`.
    pub(super) fn struct_definition(&mut self) -> Result<(String, Ty), String> {
        self.advance();
        let name = if *self.toks.peek() == Tok::LBrace {
            self.anon_structs += 1;
            format!("__anon_struct{}", self.anon_structs)
        } else {
            let name = self.toks.expect_ident()?;
            validate_user_ident(&name, self.version, self.ident_limit)?;
            name
        };
        self.toks.expect(&Tok::LBrace)?;
        let mut fields = Vec::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let field_quals = self.qualifiers()?;
            if field_quals.has_non_precision {
                return Err("struct members may only have a precision qualifier".into());
            }
            let type_name = self.toks.expect_ident()?;
            let (ty, precision, unsigned, sampler) = if let Some(kind) =
                sampler_kind(&type_name, self.version)
            {
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(&type_name)?;
                }
                let precision =
                    self.resolve_sampler_precision(&type_name, kind, field_quals.precision)?;
                (Ty::INT, Some(precision), false, Some(kind))
            } else {
                let ty = self.type_named(&type_name)?;
                let precision = self.resolve_precision(&type_name, &ty, field_quals.precision)?;
                (ty, precision, Self::is_unsigned_name(&type_name), None)
            };
            let type_suffix = self.type_array_suffix()?;
            loop {
                let field = self.toks.expect_ident()?;
                validate_user_ident(&field, self.version, self.ident_limit)?;
                let name_suffix = self.array_suffix()?;
                let (ty, _, _) =
                    self.declarator_type(&ty, type_suffix, name_suffix, None, &field)?;
                fields.push(StructFieldInit {
                    name: field,
                    ty,
                    precision,
                    unsigned,
                    sampler,
                });
                if !self.toks.eat(&Tok::Comma) {
                    break;
                }
            }
            self.toks.expect(&Tok::Semi)?;
        }
        self.toks.expect(&Tok::RBrace)?;
        if fields.is_empty() {
            return Err(format!("struct '{name}' must have at least one member"));
        }
        if (self.b.in_global_scope() && self.function_name_taken(&name))
            || self.b.declared_in_innermost_scope(&name)
        {
            return Err(format!("'{name}' is already declared"));
        }
        if self.version == Version::Essl100 {
            let depth = 1 + fields
                .iter()
                .map(|f| self.type_struct_depth(&f.ty))
                .max()
                .unwrap_or(0);
            if depth > 4 {
                return Err(format!(
                    "struct '{name}' nesting depth {depth} exceeds the maximum of 4"
                ));
            }
        }
        let ty = self.b.define_struct_at(&name, fields, self.toks.pos)?;
        Ok((name, ty))
    }

    /// Declares the inline variables after an unqualified `struct { ... }` definition.
    pub(super) fn declare_struct_variables(
        &mut self,
        ty: &Ty,
        constant: bool,
        global: bool,
    ) -> Result<(), String> {
        loop {
            let decl_pos = self.toks.pos;
            let var = self.toks.expect_ident()?;
            validate_user_ident(&var, self.version, self.ident_limit)?;
            self.check_redeclare(&var)?;
            let suffix = self.array_suffix()?;
            let saved_sequence = self.sequence_non_const;
            self.sequence_non_const = false;
            let mut init_start = self.toks.pos;
            let init = if self.toks.eat(&Tok::Eq) {
                init_start = self.toks.pos;
                if global {
                    self.validate_global_initializer()?;
                }
                Some(self.assign()?)
            } else {
                None
            };
            let init_end = self.toks.pos;
            let saw_sequence = std::mem::replace(&mut self.sequence_non_const, saved_sequence);
            if constant {
                if saw_sequence {
                    return Err(format!("const '{var}' needs a constant expression"));
                }
                if init.is_some() {
                    self.validate_const_initializer(init_start, init_end, &var)?;
                }
            }
            let (var_ty, _) = self.apply_array(ty, suffix, init.as_ref())?;
            self.check_lanes(&var_ty, || format!("'{var}'"))?;
            let val = match init {
                Some(v) => self
                    .b
                    .coerce(&v, &var_ty)
                    .map_err(|e| format!("initializing '{var}': {e}"))?,
                None => self.b.zero(&var_ty),
            };
            let pos = if global { decl_pos } else { 0 };
            self.b.declare_at(var, val, !constant, pos);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    /// Rejects a `const` initializer that reads mutable variables, uniforms, stage inputs,
    /// function parameters or calls a non-constant function.
    pub(super) fn validate_const_initializer(
        &self,
        start: usize,
        end: usize,
        name: &str,
    ) -> Result<(), String> {
        let needs_const = || format!("const '{name}' needs a constant expression");
        let mut i = start;
        while i < end {
            let tok = self.toks.tok(i);
            if super::expr::is_assignment_op(tok) {
                return Err(needs_const());
            }
            if let Tok::Ident(word) = tok {
                let ident = word.as_str();
                if i > start && *self.toks.tok(i - 1) == Tok::Dot {
                    i += 1;
                    continue;
                }
                if *self.toks.tok(i + 1) == Tok::LParen {
                    if self.function_overloads(ident).is_some()
                        || super::expr::is_texture_function(ident)
                        || is_non_const_builtin(ident)
                    {
                        return Err(needs_const());
                    }
                } else if *self.toks.tok(i + 1) == Tok::LBracket
                    && self.try_type_named(ident)?.is_some()
                {
                    // Array constructor `T[...](...)`.
                } else if ident == "true" || ident == "false" {
                } else if self.try_type_named(ident)?.is_some() {
                    // Type keyword in a constructor or array type.
                } else if let Some(binding) = self.b.lookup_ref(ident) {
                    let field_parent = self
                        .uniforms
                        .iter()
                        .any(|u| u.name == ident || u.name.starts_with(&format!("{ident}.")));
                    let is_stage_input = self.attribs.iter().any(|a| a.name == ident)
                        || self.varyings.iter().any(|v| v.name == ident)
                        || self.samplers.iter().any(|(s, _)| s == ident)
                        || self
                            .samplers
                            .iter()
                            .any(|(s, _)| s.starts_with(&format!("{ident}.")));
                    let is_param = self.frames.last().is_some_and(|frame| {
                        self.functions.iter().any(|(_, overloads)| {
                            overloads.iter().any(|f| {
                                f.body == frame.body && f.params.iter().any(|p| p.name == ident)
                            })
                        })
                    });
                    if binding.mutable || field_parent || is_stage_input || is_param {
                        return Err(needs_const());
                    }
                } else if is_non_const_builtin(ident)
                    || super::expr::is_texture_function(ident)
                    || ident == "gl_DepthRange"
                {
                    return Err(needs_const());
                }
            }
            i += 1;
        }
        Ok(())
    }

    /// Rejects global initializers that perform calls, writes, or read non-constant inputs.
    pub(super) fn validate_global_initializer(&self) -> Result<(), String> {
        let start = self.toks.pos;
        let mut depth = 0i32;
        let mut end = start;
        loop {
            match self.toks.tok(end) {
                Tok::Eof => break,
                Tok::Semi | Tok::Comma if depth == 0 => break,
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => depth = (depth - 1).max(0),
                _ => {}
            }
            end += 1;
        }
        let mut i = start;
        while i < end {
            if super::expr::is_assignment_op(self.toks.tok(i)) {
                return Err("a global initializer cannot assign or mutate a value".into());
            }
            if let Tok::Ident(name) = self.toks.tok(i) {
                let name = name.as_str();
                if *self.toks.tok(i + 1) == Tok::LParen {
                    if super::expr::is_texture_function(name)
                        || self.function_overloads(name).is_some()
                    {
                        return Err(format!(
                            "a call to '{name}' is not allowed in a global initializer"
                        ));
                    }
                } else if is_non_const_builtin(name)
                    || self.attribs.iter().any(|a| a.name == name)
                    || self.varyings.iter().any(|v| v.name == name)
                {
                    return Err(format!("'{name}' is not allowed in a global initializer"));
                }
            }
            i += 1;
        }
        Ok(())
    }

    /// Applies a separate `invariant name;` declaration to a varying or builtin output/input.
    fn mark_invariant(&mut self, name: &str) -> Result<(), String> {
        if let Some(varying) = self.varyings.iter_mut().find(|v| v.name == name) {
            if self.version == Version::Essl300 && self.stage == ShaderStage::Fragment {
                return Err("'invariant' cannot qualify a fragment shader input".into());
            }
            varying.is_invariant = true;
            return Ok(());
        }
        let allowed = match name {
            "gl_Position" => self.stage == ShaderStage::Vertex,
            "gl_PointSize" => self.stage == ShaderStage::Vertex,
            "gl_FragCoord" => self.stage == ShaderStage::Fragment,
            "gl_PointCoord" => self.stage == ShaderStage::Fragment,
            "gl_FragColor" | "gl_FragData" => {
                self.stage == ShaderStage::Fragment && self.version == Version::Essl100
            }
            _ => false,
        };
        if !allowed {
            return Err(format!(
                "'invariant {name};' is not valid in this shader stage or before its declaration"
            ));
        }
        match name {
            "gl_Position" => self.invariant_builtins |= invariant_builtin::POSITION,
            "gl_PointSize" => self.invariant_builtins |= invariant_builtin::POINT_SIZE,
            "gl_FragCoord" => self.invariant_builtins |= invariant_builtin::FRAG_COORD,
            "gl_PointCoord" => self.invariant_builtins |= invariant_builtin::POINT_COORD,
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn qualifiers(&mut self) -> Result<Qualifiers, String> {
        let mut q = Qualifiers::default();
        let mut last_rank = 0u8;
        loop {
            let action = match self.toks.peek() {
                Tok::Ident(word) => match word.as_bytes() {
                    b"const" => 1,
                    b"uniform" => 2,
                    b"out" => 3,
                    b"in" => 4,
                    b"varying" => 5,
                    b"attribute" => 6,
                    b"flat" if self.version == Version::Essl300 => 7,
                    b"invariant" => 8,
                    b"highp" | b"mediump" | b"lowp" => 11,
                    b"smooth" | b"noperspective" | b"centroid" | b"precise"
                        if self.version == Version::Essl300 =>
                    {
                        9
                    }
                    b"layout" if self.version == Version::Essl300 => 10,
                    _ => return Ok(q),
                },
                _ => return Ok(q),
            };
            let rank = match action {
                8 => 1,
                7 | 9 => 2,
                1..=6 => 3,
                11 => 4,
                _ => 0,
            };
            if rank != 0 {
                if rank < last_rank {
                    return Err("type qualifiers are out of order".into());
                }
                last_rank = rank;
            }
            if (1..=10).contains(&action) {
                q.has_non_precision = true;
            }
            if (1..=6).contains(&action)
                && (q.constant || q.uniform || q.output || q.input || q.varying || q.attribute)
            {
                return Err("a declaration has more than one storage qualifier".into());
            }
            match action {
                1 => q.constant = true,
                2 => q.uniform = true,
                3 => {
                    if self.version == Version::Essl100 {
                        return Err("'out' needs GLSL ES 3.00".into());
                    }
                    q.output = true;
                }
                4 => {
                    if self.version == Version::Essl100 {
                        return Err("'in' needs GLSL ES 3.00".into());
                    }
                    q.input = true;
                }
                5 => {
                    if self.version == Version::Essl300 {
                        return Err(err_varying_es3());
                    }
                    q.varying = true;
                }
                6 => {
                    if self.version == Version::Essl300 {
                        return Err(err_attribute_es3());
                    }
                    q.attribute = true;
                }
                7 => q.flat = true,
                8 => q.invariant = true,
                9 => {
                    if let Tok::Ident(word) = self.toks.peek() {
                        if word.as_bytes() == b"noperspective" {
                            return Err(
                                "noperspective needs #extension GL_NV_shader_noperspective_interpolation : enable"
                                    .into(),
                            );
                        }
                    }
                }
                10 => {
                    self.advance();
                    self.layout_qualifier(&mut q)?;
                    continue;
                }
                11 => {
                    if let Some(precision) = self.peek_precision() {
                        q.precision = Some(precision);
                    }
                }
                _ => {}
            }
            self.advance();
        }
    }

    fn layout_qualifier(&mut self, q: &mut Qualifiers) -> Result<(), String> {
        self.toks.expect(&Tok::LParen)?;
        loop {
            if self.toks.eat_ident("std140") {
                // Every WebGL 2 uniform block is std140, matching the default layout.
            } else if self.toks.eat_ident("row_major") {
                q.row_major = Some(true);
            } else if self.toks.eat_ident("column_major") {
                q.row_major = Some(false);
            } else if self.toks.is_ident("packed") || self.toks.is_ident("shared") {
                let word = self.toks.expect_ident()?;
                return Err(format!(
                    "uniform block layout '{word}' is not allowed in WebGL"
                ));
            } else if self.toks.eat_ident("location") {
                self.toks.expect(&Tok::Eq)?;
                let v = self.expr()?;
                let location = self
                    .b
                    .const_int(&v)
                    .ok_or("layout location must be a constant")?;
                q.location = Some(u32::try_from(location).map_err(|_| "negative layout location")?);
            } else if let Tok::Ident(word) = self.toks.peek() {
                let word = word.as_str().to_string();
                return Err(format!("unknown layout qualifier '{word}'"));
            } else {
                return self.toks.expect_ident().map(|_| ());
            }
            if !self.toks.eat(&Tok::Comma) {
                break;
            }
        }
        self.toks.expect(&Tok::RParen)
    }

    /// Reads a precision qualifier at the cursor without consuming it.
    fn peek_precision(&self) -> Option<Precision> {
        let Tok::Ident(word) = self.toks.peek() else {
            return None;
        };
        match word.as_bytes() {
            b"lowp" => Some(Precision::Lowp),
            b"mediump" => Some(Precision::Mediump),
            b"highp" => Some(Precision::Highp),
            _ => None,
        }
    }

    /// Parses `precision <qualifier> <type>;` after the `precision` keyword.
    pub(super) fn precision_declaration(&mut self) -> Result<(), String> {
        let Some(precision) = self.peek_precision() else {
            return Err("expected lowp, mediump or highp after 'precision'".into());
        };
        self.advance();
        let type_name = self.toks.expect_ident()?;
        match type_name.as_str() {
            "float" => self.current_precision_mut().float = Some(precision),
            "int" => self.current_precision_mut().int = Some(precision),
            _ => {
                let Some(kind) = sampler_kind(&type_name, self.version) else {
                    return Err(format!(
                        "invalid type '{type_name}' in a precision declaration"
                    ));
                };
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(&type_name)?;
                }
                self.current_precision_mut().samplers[kind as usize] = Some(precision);
            }
        }
        self.toks.expect(&Tok::Semi)
    }

    /// Resolves the precision of a non-sampler declaration, enforcing bool/struct and
    /// default-precision rules.
    pub(super) fn resolve_precision(
        &self,
        type_name: &str,
        ty: &Ty,
        explicit: Option<Precision>,
    ) -> Result<Option<Precision>, String> {
        let mut elem = ty;
        while let Ty::Array { elem: inner, .. } = elem {
            elem = inner;
        }
        if matches!(elem, Ty::Struct { .. }) {
            if explicit.is_some() {
                return Err(format!(
                    "a precision qualifier cannot be used on struct type '{type_name}'"
                ));
            }
            return Ok(None);
        }
        if matches!(elem, Ty::Vec(Kind::Bool, _)) {
            if explicit.is_some() {
                return Err(format!(
                    "a precision qualifier cannot be used on bool type '{type_name}'"
                ));
            }
            return Ok(None);
        }
        let defaults = self.current_precision();
        match elem {
            Ty::Vec(Kind::Float, _) | Ty::Mat { .. } => explicit
                .or(defaults.float)
                .map(Some)
                .ok_or_else(|| format!("no default precision for '{type_name}' in this scope")),
            Ty::Vec(Kind::Int, _) => explicit
                .or(defaults.int)
                .map(Some)
                .ok_or_else(|| format!("no default precision for '{type_name}' in this scope")),
            Ty::Array { .. } | Ty::Struct { .. } | Ty::Vec(Kind::Bool, _) => unreachable!(),
        }
    }

    /// Resolves the precision of a sampler declaration from its qualifier or default.
    fn resolve_sampler_precision(
        &self,
        type_name: &str,
        kind: SamplerKind,
        explicit: Option<Precision>,
    ) -> Result<Precision, String> {
        explicit
            .or(self.current_precision().samplers[kind as usize])
            .ok_or_else(|| format!("sampler type '{type_name}' needs a precision qualifier"))
    }

    /// Number of nested struct levels in `ty`; a non-struct type has depth 0.
    fn type_struct_depth(&self, ty: &Ty) -> u16 {
        let mut elem = ty;
        while let Ty::Array { elem: inner, .. } = elem {
            elem = inner;
        }
        let Some(def) = self.b.struct_def(elem) else {
            return 0;
        };
        let inner = def
            .fields
            .iter()
            .map(|field| self.type_struct_depth(&field.ty))
            .max()
            .unwrap_or(0);
        1 + inner
    }

    pub(crate) fn is_qualifier(word: &[u8], version: Version) -> bool {
        match word {
            b"const" | b"highp" | b"mediump" | b"lowp" | b"uniform" | b"in" | b"out"
            | b"varying" | b"attribute" | b"invariant" => true,
            b"flat" | b"smooth" | b"noperspective" | b"centroid" | b"precise" | b"layout" => {
                version == Version::Essl300
            }
            _ => false,
        }
    }

    pub(crate) fn type_named(&self, name: &str) -> Result<Ty, String> {
        self.try_type_named(name)?
            .ok_or_else(|| format!("unknown type '{name}'"))
    }

    pub(crate) fn try_type_named(&self, name: &str) -> Result<Option<Ty>, String> {
        if let Some(ty) = self.b.struct_named(name) {
            if let Some(def) = self.b.struct_def(&ty) {
                if def.decl_pos > self.toks.pos {
                    return Err(format!("struct '{name}' is used before its declaration"));
                }
            }
            return Ok(Some(ty));
        }
        // GLSL ES 1.00 does not reserve the ES 3.00 type names, so they are ordinary identifiers.
        let es3 = |ty: Ty| {
            if self.version == Version::Essl300 {
                Ok(Some(ty))
            } else {
                Ok(None)
            }
        };
        Ok(match name {
            "float" => Some(Ty::FLOAT),
            "int" => Some(Ty::INT),
            "bool" => Some(Ty::BOOL),
            "uint" => return es3(Ty::INT),
            "vec2" => Some(Ty::vec(2)),
            "vec3" => Some(Ty::vec(3)),
            "vec4" => Some(Ty::vec(4)),
            "ivec2" => Some(Ty::Vec(Kind::Int, 2)),
            "ivec3" => Some(Ty::Vec(Kind::Int, 3)),
            "ivec4" => Some(Ty::Vec(Kind::Int, 4)),
            "bvec2" => Some(Ty::Vec(Kind::Bool, 2)),
            "bvec3" => Some(Ty::Vec(Kind::Bool, 3)),
            "bvec4" => Some(Ty::Vec(Kind::Bool, 4)),
            "uvec2" => return es3(Ty::Vec(Kind::Int, 2)),
            "uvec3" => return es3(Ty::Vec(Kind::Int, 3)),
            "uvec4" => return es3(Ty::Vec(Kind::Int, 4)),
            "mat2" => Some(Ty::mat(2, 2)),
            "mat3" => Some(Ty::mat(3, 3)),
            "mat4" => Some(Ty::mat(4, 4)),
            "mat2x2" => return es3(Ty::mat(2, 2)),
            "mat3x3" => return es3(Ty::mat(3, 3)),
            "mat4x4" => return es3(Ty::mat(4, 4)),
            "mat2x3" => return es3(Ty::mat(2, 3)),
            "mat2x4" => return es3(Ty::mat(2, 4)),
            "mat3x2" => return es3(Ty::mat(3, 2)),
            "mat3x4" => return es3(Ty::mat(3, 4)),
            "mat4x2" => return es3(Ty::mat(4, 2)),
            "mat4x3" => return es3(Ty::mat(4, 3)),
            "sampler2D" | "samplerCube" => {
                return Err(format!("sampler '{name}' can only be a uniform"));
            }
            "sampler3D" | "sampler2DShadow" if self.version == Version::Essl300 => {
                return Err(format!("sampler '{name}' can only be a uniform"));
            }
            "sampler3D" | "sampler2DShadow" => return Err(err_type_needs_es3(name)),
            "sampler2DArray"
            | "samplerCubeShadow"
            | "sampler2DArrayShadow"
            | "isampler2D"
            | "usampler2D"
            | "isampler2DArray"
            | "usampler2DArray"
            | "isampler3D"
            | "usampler3D"
            | "isamplerCube"
            | "usamplerCube"
                if self.version == Version::Essl300 =>
            {
                return Err(format!("sampler '{name}' can only be a uniform"));
            }
            _ => return Ok(None),
        })
    }

    /// An ESSL 3.00 array suffix on a type specifier (`float[3] x`), absent otherwise.
    pub(super) fn type_array_suffix(&mut self) -> Result<ArraySuffix, String> {
        if *self.toks.peek() != Tok::LBracket {
            return Ok(ArraySuffix::None);
        }
        self.require_es3("type-specifier array syntax")?;
        self.array_suffix()
    }

    /// Combines a type-specifier array with a declarator suffix, rejecting arrays of arrays.
    pub(super) fn declarator_type(
        &mut self,
        base: &Ty,
        type_suffix: ArraySuffix,
        name_suffix: ArraySuffix,
        value: Option<&Val>,
        name: &str,
    ) -> Result<(Ty, u32, bool), String> {
        if type_suffix != ArraySuffix::None && name_suffix != ArraySuffix::None {
            return Err(format!("'{name}': arrays of arrays are not supported"));
        }
        let suffix = if type_suffix != ArraySuffix::None {
            type_suffix
        } else {
            name_suffix
        };
        let is_array = suffix != ArraySuffix::None;
        let (ty, len) = self.apply_array(base, suffix, value)?;
        Ok((ty, len, is_array))
    }

    pub(crate) fn check_redeclare(&self, name: &str) -> Result<(), String> {
        if self.b.declared_in_innermost_scope(name) {
            return Err(format!("redeclaration of '{name}'"));
        }
        Ok(())
    }

    pub(super) fn function_name_taken(&self, name: &str) -> bool {
        self.function_names.iter().any(|existing| existing == name)
    }

    /// Rejects an integer initializer whose signedness differs from its declared type.
    pub(super) fn check_int_signedness(
        &self,
        v: &Val,
        expect_unsigned: bool,
        what: &str,
    ) -> Result<(), String> {
        if v.ty.kind() == Kind::Int && self.is_unsigned(v) != expect_unsigned {
            let expected = if expect_unsigned {
                "unsigned"
            } else {
                "signed"
            };
            return Err(format!(
                "{what} cannot initialize an {expected} integer type"
            ));
        }
        Ok(())
    }

    pub(super) fn struct_has_nested_struct(&self, ty: &Ty) -> bool {
        let Some(def) = self.b.struct_def(elem_of(ty)) else {
            return false;
        };
        def.fields
            .iter()
            .any(|field| matches!(elem_of(&field.ty), Ty::Struct { .. }))
    }

    pub(crate) fn array_suffix(&mut self) -> Result<ArraySuffix, String> {
        if !self.toks.eat(&Tok::LBracket) {
            return Ok(ArraySuffix::None);
        }
        if self.toks.eat(&Tok::RBracket) {
            return Ok(ArraySuffix::Unsized);
        }
        let v = self.expr()?;
        self.toks.expect(&Tok::RBracket)?;
        if v.ty.kind() != Kind::Int || !v.ty.is_scalar() {
            return Err("array size must be a constant integer".into());
        }
        let n = self
            .b
            .const_int(&v)
            .ok_or("array size must be a constant integer")?;
        let n = u32::try_from(n).map_err(|_| format!("array size must be positive, found {n}"))?;
        if n == 0 || n > MAX_ARRAY_LEN {
            return Err(format!("array size must be 1..={MAX_ARRAY_LEN}, found {n}"));
        }
        Ok(ArraySuffix::Sized(n))
    }

    /// Applies an array suffix, taking an unsized length from `value` when present.
    pub(crate) fn apply_array(
        &mut self,
        base: &Ty,
        suffix: ArraySuffix,
        value: Option<&Val>,
    ) -> Result<(Ty, u32), String> {
        match suffix {
            ArraySuffix::None => Ok((base.clone(), 1)),
            ArraySuffix::Sized(n) => Ok((Ty::array(base.clone(), n), n)),
            ArraySuffix::Unsized => {
                let v = value.ok_or("an unsized array needs an initializer")?;
                match &v.ty {
                    Ty::Array { len, .. } => Ok((v.ty.clone(), *len)),
                    other => Err(format!(
                        "an unsized array needs an array initializer, found {other}"
                    )),
                }
            }
        }
    }

    pub(crate) fn skip_to_semi(&mut self) {
        let mut depth = 0i32;
        let mut i = self.toks.pos;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => {
                    self.toks.pos = i;
                    return;
                }
                Tok::LParen | Tok::LBrace | Tok::LBracket => depth += 1,
                Tok::RParen | Tok::RBrace | Tok::RBracket => depth -= 1,
                Tok::Semi if depth <= 0 => {
                    self.toks.pos = i + 1;
                    return;
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub(crate) fn require_es3(&self, what: &str) -> Result<(), String> {
        if self.version == Version::Essl300 {
            Ok(())
        } else {
            Err(err_needs_es3(what))
        }
    }

    fn require_es3_sampler(&self, type_name: &str) -> Result<(), String> {
        if self.version == Version::Essl300 {
            Ok(())
        } else {
            Err(err_sampler_needs_es3(type_name))
        }
    }
}

fn elem_of(ty: &Ty) -> &Ty {
    match ty {
        Ty::Array { elem, .. } => elem,
        _ => ty,
    }
}

/// Built-in stage variables whose values are not available to a global initializer.
pub(super) fn is_non_const_builtin(name: &str) -> bool {
    matches!(
        name,
        "gl_Position"
            | "gl_PointSize"
            | "gl_FragCoord"
            | "gl_FrontFacing"
            | "gl_PointCoord"
            | "gl_FragDepth"
            | "gl_FragDepthEXT"
            | "gl_VertexID"
            | "gl_InstanceID"
            | "gl_FragColor"
            | "gl_FragData"
    )
}

/// A std140 base alignment and size, both in `f32` slots.
struct Std140 {
    align: u32,
    size: u32,
}

/// Rounds `value` up to the next multiple of `align`.
fn std140_round_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

/// Sampler types a shader source names; ES 3.00-only names are identifiers in ES 1.00 except
/// `sampler3D` and `sampler2DShadow`, which are ES 1.00 reserved words reported as needing ES 3.00.
fn sampler_kind(type_name: &str, version: Version) -> Option<SamplerKind> {
    match type_name {
        "sampler2D" => Some(SamplerKind::Tex2D),
        "samplerCube" => Some(SamplerKind::Cube),
        "sampler3D" => Some(SamplerKind::Tex3D),
        "sampler2DShadow" => Some(SamplerKind::Shadow2D),
        _ if version == Version::Essl300 => match type_name {
            "sampler2DArray" => Some(SamplerKind::Tex2DArray),
            "samplerCubeShadow" => Some(SamplerKind::ShadowCube),
            "sampler2DArrayShadow" => Some(SamplerKind::Shadow2DArray),
            "isampler2D" => Some(SamplerKind::ITex2D),
            "usampler2D" => Some(SamplerKind::UTex2D),
            "isampler3D" => Some(SamplerKind::ITex3D),
            "usampler3D" => Some(SamplerKind::UTex3D),
            "isampler2DArray" => Some(SamplerKind::ITex2DArray),
            "usampler2DArray" => Some(SamplerKind::UTex2DArray),
            "isamplerCube" => Some(SamplerKind::ICube),
            "usamplerCube" => Some(SamplerKind::UCube),
            _ => None,
        },
        _ => None,
    }
}

/// `sampler2D` and `samplerCube` are GLSL ES 1.00; every other texture type needs ES 3.00.
fn sampler_requires_es3(kind: SamplerKind) -> bool {
    !matches!(kind, SamplerKind::Tex2D | SamplerKind::Cube)
}

pub(super) fn sampler_gl_type(kind: SamplerKind) -> GlType {
    match kind {
        SamplerKind::Tex2D => GlType::Sampler2D,
        SamplerKind::Cube => GlType::SamplerCube,
        SamplerKind::Tex3D => GlType::Sampler3D,
        SamplerKind::Tex2DArray => GlType::Sampler2DArray,
        SamplerKind::Shadow2D => GlType::Sampler2DShadow,
        SamplerKind::ShadowCube => GlType::SamplerCubeShadow,
        SamplerKind::Shadow2DArray => GlType::Sampler2DArrayShadow,
        SamplerKind::ITex2D => GlType::ISampler2D,
        SamplerKind::UTex2D => GlType::USampler2D,
        SamplerKind::ITex3D => GlType::ISampler3D,
        SamplerKind::UTex3D => GlType::USampler3D,
        SamplerKind::ITex2DArray => GlType::ISampler2DArray,
        SamplerKind::UTex2DArray => GlType::USampler2DArray,
        SamplerKind::ICube => GlType::ISamplerCube,
        SamplerKind::UCube => GlType::USamplerCube,
    }
}

pub(super) fn sampler_name(kind: SamplerKind) -> &'static str {
    match kind {
        SamplerKind::Tex2D => "sampler2D",
        SamplerKind::Cube => "samplerCube",
        SamplerKind::Tex3D => "sampler3D",
        SamplerKind::Tex2DArray => "sampler2DArray",
        SamplerKind::Shadow2D => "sampler2DShadow",
        SamplerKind::ShadowCube => "samplerCubeShadow",
        SamplerKind::Shadow2DArray => "sampler2DArrayShadow",
        SamplerKind::ITex2D => "isampler2D",
        SamplerKind::UTex2D => "usampler2D",
        SamplerKind::ITex3D => "isampler3D",
        SamplerKind::UTex3D => "usampler3D",
        SamplerKind::ITex2DArray => "isampler2DArray",
        SamplerKind::UTex2DArray => "usampler2DArray",
        SamplerKind::ICube => "isamplerCube",
        SamplerKind::UCube => "usamplerCube",
    }
}
