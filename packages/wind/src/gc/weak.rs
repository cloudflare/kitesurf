use super::mark::{Work, drain};
use crate::heap::{Edges, Heap, NO_KEY_STRING, payload_index, trim_map};
            work.wait_for_key(key, value);
    for slot in &mut key_strings {
        if *slot != NO_KEY_STRING && !heap.is_settled(Value::from_string(*slot)) {
            *slot = NO_KEY_STRING;
        }
    }
        if cell.target.is_empty() {
            return false;
        }
    data.tombstones = 0;
    data.rebuild_indexes();
    trim_map(&mut data.token_heads);
    trim_map(&mut data.ready_token_counts);
