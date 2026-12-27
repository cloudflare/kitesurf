// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single analysis pass over a function's AST: arguments use, rest-parameter use, value facts,
//! and the shared scope walker.

pub(crate) mod arguments;
pub(crate) mod rest;
pub(crate) mod value_facts;
pub(crate) mod walk;

pub(crate) use arguments::ArgumentsUse;
pub(crate) use rest::RestUse;

use crate::atom::Atom;
use crate::compiler::emit::Compiler;
use crate::compiler::function::ParamPlan;
use crate::parser::PError as JsError;
use crate::parser::ast::FnId;

/// The result of `analyze_function`; only the requested analyses are set.
pub(crate) struct FunctionAnalysis {
    pub(crate) arguments: Option<ArgumentsUse>,
    pub(crate) rest: Option<RestUse>,
}

/// Runs the requested AST analyses for `fn_id` in one call.
pub(crate) fn analyze_function(
    compiler: &mut Compiler<'_>,
    fn_id: FnId,
    plans: Option<&[ParamPlan]>,
    rest_atom: Option<Atom>,
) -> Result<FunctionAnalysis, JsError> {
    let arguments = match plans {
        Some(plans) => Some(compiler.arguments_use(fn_id, plans)?),
        None => None,
    };
    let rest = match rest_atom {
        Some(atom) => Some(compiler.rest_param_use(fn_id, atom)),
        None => None,
    };
    Ok(FunctionAnalysis { arguments, rest })
}
