use super::interner::h2;
use super::{
    bytes_eq, bytes_eq_ignore_ascii_case, hash_str, match_byte, StringInterner, TextBuffer,
    TextSpan, EMPTY, GROUP_WIDTH, MAX_CHUNKS, TEXT_CHUNK_BYTES,
};

#[test]
fn bytes_eq_checks_every_length_and_tail() {
    for len in [0usize, 7, 8, 15, 16, 17, 31, 32] {
        let a: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
        let mut b = a.clone();
        assert!(bytes_eq(&a, &b), "equal len {len}");
        if len > 0 {
            b[len - 1] ^= 1;
            assert!(!bytes_eq(&a, &b), "last byte len {len}");
            assert!(!bytes_eq(&a, &a[..len - 1]));
        }
    }
    assert!(bytes_eq("\u{00e9}abc".as_bytes(), "\u{00e9}abc".as_bytes()));
    assert!(bytes_eq_ignore_ascii_case(b"AbCd", b"aBcD"));
    assert!(!bytes_eq_ignore_ascii_case(b"AbCd", b"aBcE"));
}

#[test]
fn empty_spans_do_not_allocate() {
    let mut buffer = TextBuffer::new();
    let span = buffer.push("");
    assert_eq!(span, TextSpan::EMPTY);
    assert_eq!(buffer.chunk_count(), 0);
    assert_eq!(buffer.total_bytes(), 0);
    assert_eq!(buffer.get(span), "");
    assert_eq!(buffer.append_in_place(TextSpan::EMPTY, ""), TextSpan::EMPTY);
    let appended = buffer.append_in_place(TextSpan::EMPTY, "abc");
    assert_eq!(buffer.get(appended), "abc");
    assert_eq!(buffer.chunk_count(), 1);
}

#[test]
fn allocates_and_reads_across_multiple_chunks() {
    let mut buffer = TextBuffer::new();
    let first_text = "a".repeat(TEXT_CHUNK_BYTES / 2);
    let second_text = "b".repeat(TEXT_CHUNK_BYTES);
    let first = buffer.push(&first_text);
    let second = buffer.push(&second_text);
    assert_eq!(first.chunk, 0);
    assert_eq!(first.offset, 0);
    assert_eq!(second.chunk, 1);
    assert_eq!(second.offset, 0);
    assert_eq!(buffer.chunk_count(), 2);
    assert_eq!(buffer.get(first), first_text);
    assert_eq!(buffer.get(second), second_text);
    assert_eq!(buffer.total_bytes(), first_text.len() + second_text.len());
    let third = buffer.push("tail");
    assert_eq!(third.chunk, 2);
    assert_eq!(buffer.chunk_count(), 3);
    assert_eq!(buffer.get(third), "tail");
    buffer.clear();
    assert_eq!(buffer.chunk_count(), 0);
    assert_eq!(buffer.total_bytes(), 0);
    assert_eq!(buffer.get(TextSpan::EMPTY), "");
    let reused = buffer.push("again");
    assert_eq!(reused.chunk, 0);
    assert_eq!(buffer.get(reused), "again");
}

#[test]
fn small_first_chunk_grows_progressively() {
    let mut buffer = TextBuffer::new();
    let texts: Vec<String> = (0..5).map(|i| format!("{i:020}")).collect();
    let spans: Vec<TextSpan> = texts.iter().map(|text| buffer.push(text)).collect();
    assert_eq!(buffer.chunk_count(), 1);
    assert!(buffer.chunks[0].capacity() <= 1024);
    assert_eq!(buffer.total_bytes(), 100);
    for (span, text) in spans.iter().zip(&texts) {
        assert_eq!(buffer.get(*span), text);
    }
}

#[test]
fn first_chunk_grows_to_full_before_opening_next_chunk() {
    let mut buffer = TextBuffer::new();
    let first_text = "a".repeat(1024);
    let second_text = "b".repeat(TEXT_CHUNK_BYTES - 1024);
    let first = buffer.push(&first_text);
    assert_eq!(buffer.chunks[0].capacity(), 1024);
    let second = buffer.push(&second_text);
    assert_eq!(second.chunk, 0);
    assert_eq!(second.offset, 1024);
    assert_eq!(buffer.chunks[0].capacity(), TEXT_CHUNK_BYTES);
    let third = buffer.push("c");
    assert_eq!(third.chunk, 1);
    assert_eq!(buffer.chunks[1].capacity(), TEXT_CHUNK_BYTES);
    assert_eq!(buffer.get(first), first_text);
    assert_eq!(buffer.get(second), second_text);
    assert_eq!(buffer.get(third), "c");
}

#[test]
fn oversized_text_gets_a_dedicated_exact_chunk() {
    let mut buffer = TextBuffer::new();
    let big = "😀".repeat(TEXT_CHUNK_BYTES / 4 + 8);
    assert!(big.len() > TEXT_CHUNK_BYTES);
    let span = buffer.push(&big);
    assert_eq!(span.chunk, 0);
    assert_eq!(span.offset, 0);
    assert_eq!(span.len as usize, big.len());
    assert_eq!(buffer.chunks[0].capacity(), big.len());
    assert_eq!(buffer.get(span), big);
    let small = buffer.push("x");
    assert_eq!(small.chunk, 1);
    assert_eq!(buffer.chunk_count(), 2);
    assert_eq!(buffer.get(small), "x");
}

#[test]
fn append_in_place_extends_tail_in_same_chunk() {
    let mut buffer = TextBuffer::new();
    let span = buffer.push("hello");
    let extended = buffer.append_in_place(span, " world");
    assert_eq!(extended.chunk, span.chunk);
    assert_eq!(extended.offset, span.offset);
    assert_eq!(extended.len, 11);
    assert_eq!(buffer.chunk_count(), 1);
    assert_eq!(buffer.total_bytes(), 11);
    assert_eq!(buffer.get(extended), "hello world");
    assert_eq!(buffer.get(span), "hello");
    assert_eq!(buffer.append_in_place(extended, ""), extended);
    let next = buffer.push("!");
    assert_eq!(next.chunk, 0);
    assert_eq!(next.offset, 11);
    assert_eq!(buffer.get(next), "!");
}

#[test]
fn append_in_place_copies_when_span_is_not_chunk_tail() {
    let mut buffer = TextBuffer::new();
    let first = buffer.push("a");
    let second = buffer.push("b");
    assert_eq!(second.offset, 1);
    let joined = buffer.append_in_place(first, "c");
    assert_ne!(joined.chunk, first.chunk);
    assert_eq!(joined.offset, 0);
    assert_eq!(joined.len, 2);
    assert_eq!(buffer.get(joined), "ac");
    assert_eq!(buffer.get(second), "b");
    assert_eq!(buffer.chunk_count(), 2);
}

#[test]
fn append_in_place_grows_owned_chunk_when_tail_lacks_capacity() {
    let mut buffer = TextBuffer::new();
    let full_text = "a".repeat(TEXT_CHUNK_BYTES);
    let full = buffer.push(&full_text);
    assert_eq!(buffer.chunks[full.chunk as usize].len(), TEXT_CHUNK_BYTES);
    let extended = buffer.append_in_place(full, "b");
    assert_eq!(extended.chunk, full.chunk);
    assert_eq!(extended.offset, 0);
    assert_eq!(extended.len as usize, full_text.len() + 1);
    assert_eq!(buffer.chunk_count(), 1);
    let value = buffer.get(extended);
    assert_eq!(value.len(), full_text.len() + 1);
    assert!(value.ends_with('b'));
    assert_eq!(buffer.get(full), full_text);

    let mut partial = TextBuffer::new();
    let near_full = "x".repeat(TEXT_CHUNK_BYTES - 1);
    let near = partial.push(&near_full);
    let extended = partial.append_in_place(near, "yz");
    assert_eq!(extended.chunk, near.chunk);
    assert_eq!(partial.chunk_count(), 1);
    assert_eq!(partial.get(extended), format!("{near_full}yz"));
}

#[test]
fn large_text_appends_stay_linear() {
    let piece = "z".repeat(512);
    let expected = piece.repeat(1000);

    let mut fresh = TextBuffer::new();
    let mut span = fresh.push(&piece);
    for _ in 1..1000 {
        span = fresh.append_in_place(span, &piece);
    }
    assert_eq!(fresh.get(span), expected);
    assert!(fresh.chunk_count() <= 4);
    let capacity: usize = fresh.chunks.iter().map(String::capacity).sum();
    assert!(capacity < 2 * 1024 * 1024);

    let mut shared = TextBuffer::new();
    let prefix = shared.push("prefix");
    let mut span = shared.push(&piece);
    for _ in 1..1000 {
        span = shared.append_in_place(span, &piece);
    }
    assert_eq!(shared.get(span), expected);
    assert_eq!(shared.get(prefix), "prefix");
    assert!(shared.chunk_count() <= 4);
    let capacity: usize = shared.chunks.iter().map(String::capacity).sum();
    assert!(capacity < 2 * 1024 * 1024);
}

#[test]
fn replace_appends_a_new_span() {
    let mut buffer = TextBuffer::new();
    let old = buffer.push("old");
    let new = buffer.replace(old, "new");
    assert_eq!(buffer.get(old), "old");
    assert_eq!(buffer.get(new), "new");
    assert_eq!(buffer.chunk_count(), 1);
    assert_eq!(buffer.total_bytes(), 6);
}

#[test]
fn interleaved_frozen_stylesheet_starts_a_small_chunk() {
    let mut buffer = TextBuffer::new();
    let big = "a".repeat(TEXT_CHUNK_BYTES / 2);
    let span = buffer.push(&big);
    let (source, range) = buffer.sheet_source(span, None);
    assert_eq!(&source[range], big);
    let small = buffer.push("x");
    assert_eq!(small.chunk, 1);
    assert_eq!(buffer.get(small), "x");
    assert_eq!(buffer.get(span), big);
    assert!(
        buffer.chunks[1].capacity() <= 256,
        "capacity {}",
        buffer.chunks[1].capacity()
    );
}

#[test]
fn chunk_index_exhaustion_degrades_without_panic() {
    let mut buffer = TextBuffer::new();
    buffer.chunks = vec![String::new(); MAX_CHUNKS];
    let span = buffer.push("overflow");
    assert_eq!(span, TextSpan::EMPTY);
    assert_eq!(buffer.get(span), "");
    assert_eq!(buffer.chunk_count(), MAX_CHUNKS);
    assert_eq!(MAX_CHUNKS, u16::MAX as usize);
    let old = TextSpan {
        chunk: 0,
        offset: 0,
        len: 1,
    };
    assert_eq!(buffer.append_in_place(old, "more"), old);
}

#[test]
fn utf8_multibyte_and_emoji_round_trip() {
    let mut buffer = TextBuffer::new();
    let text = "héllo 🌍 日本語";
    let span = buffer.push(text);
    assert_eq!(span.len as usize, text.len());
    assert_eq!(buffer.get(span), text);
    let extended = buffer.append_in_place(span, " — 🚀");
    assert_eq!(extended.chunk, span.chunk);
    assert_eq!(extended.len as usize, text.len() + " — 🚀".len());
    assert_eq!(buffer.get(extended), "héllo 🌍 日本語 — 🚀");
    let first = buffer.push("é");
    let second = buffer.push("漢");
    let joined = buffer.append_in_place(first, "🚀");
    assert_ne!(joined.chunk, first.chunk);
    assert_eq!(buffer.get(joined), "é🚀");
    assert_eq!(buffer.get(second), "漢");
}

fn assert_mirror(interner: &StringInterner) {
    let capacity = interner.slots.len();
    assert_eq!(
        interner.ctrl[capacity..capacity + GROUP_WIDTH],
        interner.ctrl[..GROUP_WIDTH]
    );
}

#[test]
fn interner_grows_past_two_thousand_strings() {
    let mut interner = StringInterner::new();
    let texts: Vec<String> = (0..2500).map(|i| format!("tag-{i}")).collect();
    let ids: Vec<_> = texts.iter().map(|text| interner.intern(text)).collect();
    assert_eq!(interner.len(), texts.len());
    for (text, id) in texts.iter().zip(&ids) {
        assert_eq!(interner.intern(text), *id);
        assert_eq!(interner.get(*id), text);
    }
    assert_mirror(&interner);
}

#[test]
fn interner_empty_string_clear_and_reuse() {
    let mut interner = StringInterner::new();
    assert_eq!(interner.intern(""), interner.intern(""));
    let empty = interner.intern("");
    assert_eq!(interner.get(empty), "");
    for i in 0..200 {
        interner.intern(&format!("class-{i}"));
    }
    interner.clear();
    assert!(interner.is_empty() && interner.ctrl.is_empty() && interner.slots.is_empty());
    let id = interner.intern("div");
    assert_eq!(id.index(), 0);
    assert_eq!(interner.get(id), "div");
    assert_mirror(&interner);
}

#[test]
fn interner_probes_across_mirror_boundary() {
    let mut interner = StringInterner::new();
    for i in 0..15 {
        interner.intern(&format!("seed-{i}"));
    }
    let capacity = interner.slots.len();
    assert_eq!(capacity, 32);
    let mask = capacity - 1;
    let texts: Vec<String> = (0..512)
        .map(|i| format!("wrap-{i}"))
        .filter(|text| (hash_str(text) as usize) & mask >= capacity - GROUP_WIDTH)
        .take(6)
        .collect();
    assert!(!texts.is_empty());
    for text in &texts {
        let id = interner.intern(text);
        assert_eq!(interner.intern(text), id);
        assert_eq!(interner.get(id), text);
    }
    assert_mirror(&interner);
}

#[test]
fn match_byte_reads_mirror_tail_at_group_end() {
    let capacity = GROUP_WIDTH;
    let mut ctrl = vec![EMPTY; capacity + GROUP_WIDTH];
    for slot in [2usize, 14] {
        ctrl[slot] = 0x05;
        ctrl[capacity + slot] = 0x05;
    }
    assert_eq!(match_byte(&ctrl, 12, 0x05), (1 << 2) | (1 << 6));
    assert_eq!(match_byte(&ctrl, 0, 0x05), (1 << 2) | (1 << 14));
    assert_eq!(match_byte(&ctrl, 12, EMPTY), 0xFFBB);
}

#[test]
fn h2_takes_bits_that_exist_on_wasm32() {
    let low = 0xFFFF_FFFF_u32;
    let hash = u64::from(low);
    assert_eq!(h2(hash), (low >> 25) as u8);
    assert_ne!(
        h2(u64::from(0x0200_0000_u32)),
        h2(u64::from(0x0400_0000_u32))
    );
    assert_eq!(h2(hash), h2(hash | (0xDEAD_BEEF_u64 << 32)));
}

#[test]
fn interning_keeps_ids_and_order() {
    let mut interner = StringInterner::new();
    let texts = ["div", "class", "id", "span", "href", "div", "src", "class"];
    let ids: Vec<u32> = texts
        .iter()
        .map(|text| interner.intern(text).index())
        .collect();
    assert_eq!(ids, [0, 1, 2, 3, 4, 0, 5, 1]);
    for (text, index) in texts.iter().zip(&ids) {
        let id = interner.intern(text);
        assert_eq!(id.index(), *index);
        assert_eq!(interner.get(id), *text);
    }
}

#[test]
fn overwrite_in_place_reuses_a_fitting_prefix() {
    let mut buffer = TextBuffer::new();
    let first = buffer.push("hello world");
    let second = buffer.push("tail");
    let replaced = buffer.overwrite_in_place(first, "hi").expect("fits");
    assert_eq!(replaced.chunk, first.chunk);
    assert_eq!(replaced.offset, first.offset);
    assert_eq!(buffer.get(replaced), "hi");
    assert_eq!(buffer.get(second), "tail");
    assert!(buffer.overwrite_in_place(replaced, "too long").is_none());
    let tail = buffer.push("end");
    let shortened = buffer.overwrite_in_place(tail, "x").expect("fits");
    assert_eq!(buffer.get(shortened), "x");
    assert_eq!(buffer.total_bytes(), 16);
    let extended = buffer.append_in_place(shortened, "yz");
    assert_eq!(buffer.get(extended), "xyz");
    assert_eq!(buffer.get(second), "tail");
    assert_eq!(buffer.total_bytes(), 18);
}

#[test]
fn overwrite_in_place_handles_equal_multibyte_and_shared_text() {
    let mut buffer = TextBuffer::new();
    let span = buffer.push("héllo wörld");
    let same = buffer
        .overwrite_in_place(span, "héllo wörld")
        .expect("equal");
    assert_eq!(same, span);
    assert_eq!(buffer.get(same), "héllo wörld");
    let shorter = buffer.overwrite_in_place(span, "héllo").expect("multibyte");
    assert_eq!(buffer.get(shorter), "héllo");
    let shared = buffer.push("shared text");
    buffer.mark_shared(shared);
    assert!(buffer.overwrite_in_place(shared, "short").is_none());
    assert_eq!(buffer.get(shared), "shared text");
    let grown = buffer.append_in_place(shared, "!");
    assert!(buffer.overwrite_in_place(grown, "x").is_none());
    assert_eq!(buffer.get(shared), "shared text");
    assert_eq!(buffer.get(grown), "shared text!");
}
