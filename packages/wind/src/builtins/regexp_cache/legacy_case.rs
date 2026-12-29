fn modifier_changes_i(pattern: &[u32], start: usize) -> Option<bool> {
    let mut at = start;
    let mut valid = false;
    let mut changes_i = false;
    while let Some(&unit) = pattern.get(at) {
        match u8::try_from(unit).ok() {
            Some(b'i') => {
                changes_i = true;
                valid = true;
            }
            Some(b'm' | b's' | b'-') => valid = true,
            Some(b':') if valid => return Some(changes_i),
            _ => return None,
        }
        at += 1;
    }
    None
}

    let mut index = 0usize;
    while index + 2 < pattern.len() {
        if is(pattern.get(index), b'\\') {
            index += 2;
            continue;
        }
        if is(pattern.get(index), b'(')
            && is(pattern.get(index + 1), b'?')
            && modifier_changes_i(pattern, index + 2) == Some(true)
        {
            return true;
        }
        index += 1;
    }
    false
