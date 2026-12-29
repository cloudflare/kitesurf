use crate::parser::ast::{ArrayElem, AstArena, ExprId, ExprKind, StrId, UnaryOp};
pub(crate) fn pack_const_array(
    arena: &AstArena,
    items: &[ArrayElem],
    mut string_value: impl FnMut(StrId) -> Value,
) -> Option<ConstArray> {
        let value = const_array_value(arena, id, &mut |_| Value::UNDEFINED)?;
            out.push(const_array_value(arena, id, &mut string_value)?.as_i32_unchecked());
            out.push(const_array_value(arena, id, &mut string_value)?.as_number_unchecked());
        out.push(const_array_value(arena, id, &mut string_value)?);
fn const_array_value(
    arena: &AstArena,
    expr: ExprId,
    string_value: &mut impl FnMut(StrId) -> Value,
) -> Option<Value> {
        ExprKind::String(text) => Some(string_value(text)),
