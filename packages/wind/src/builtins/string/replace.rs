use crate::string::{SHORT_ASCII, StringArena, Text, TextBuilder};
/// The flat Latin-1 bytes of `id`, or `None` for a rope or wide text.
fn flat_latin1(strings: &StringArena, id: StringId) -> Option<&[u8]> {
    match strings.text(id)? {
        Text::Latin1(bytes) => Some(bytes),
        Text::Utf16(_) | Text::Wide(_) => None,
    }
}

    let input = flat_latin1(strings, input_id)?;
    let needle = flat_latin1(strings, search)?;
    let with = flat_latin1(strings, template)?;
    if out_len > strings.max_string_units() as usize {
    let mut out = Vec::new();
    if out.try_reserve_exact(out_len).is_err() {
        return None;
    }
    let input = flat_latin1(strings, input_id)?;
    let needle = flat_latin1(strings, search)?;
    let with = flat_latin1(strings, template)?;
    let limit = strings.max_string_units() as usize;
    let Some(mut at) = string_ops::find_bytes(input, needle) else {
    out.try_reserve(capacity.min(limit)).ok()?;
        if out.len().saturating_add(gap).saturating_add(with.len()) > limit {
        let Some(rel) = string_ops::find_bytes(rest, needle) else {
    if out.len().saturating_add(tail.len()) > limit {
fn check_length(out: &TextBuilder, more: u64, limit: usize) -> R<()> {
    if out.len() as u64 + more > limit as u64 {
/// Non-empty matches are found first, as the function must not influence the search; an empty
/// pattern yields fixed positions as it goes.
    let string_limit = vm.heap.strings.max_string_units() as usize;
    let match_limit = if all { usize::MAX } else { 1 };
    let starts = string_ops::match_starts(&mut vm.heap, input, search, match_limit);
        check_length(&out, u64::from(start - copied), string_limit)?;
                check_length(&out, u64::from(vm.heap.strings.len(id)), string_limit)?;
                check_length(
                    &out,
                    parts.clone().map(|(_, _, len)| u64::from(len)).sum(),
                    string_limit,
                )?;
    check_length(&out, u64::from(rest), string_limit)?;
