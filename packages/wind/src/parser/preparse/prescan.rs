use smallvec::SmallVec;
use super::super::expr::{ArrowCache, ParenArrow};
#[inline(never)]
    cache: &mut FxHashMap<u32, u32>,
        let end = end as usize;
        return end - open_brace >= min && !is_immediately_invoked(source, end);
    }
                #[cfg(test)]
                super::add_prescan_bytes(pos - open_brace);
                // Only an unlimited scan can reach an inner body's end, so only it is cached.
                if can_be_iife {
                    opens.push(pos as u32);
                }
                } else if can_be_iife
                    && let Some(open) = opens.pop()
                    && pos - open as usize >= min
                {
                    cache.insert(open, pos as u32);
                }
    #[cfg(test)]
    super::add_prescan_bytes(pos - open_brace);
pub(super) fn paren_is_arrow(bytes: &[u8], open: usize, cache: &mut ArrowCache) -> Option<bool> {
    if let Some(cached) = cache.lookup_scan(open as u32) {
        match cached {
            ParenArrow::No => return Some(false),
            ParenArrow::Definite => return Some(true),
            ParenArrow::Maybe => {}
        }
    }
                    pos += 1;
                    break;
                    pos += 1;
                    break;
                }
                if bytes.get(pos + 1) == Some(&b'>') {
                    saw_arrow = true;
                pos += 1;
                break;
                    pos += 1;
                    break;
                saw_arrow = true;
                let Some(next) = skip_template_bytes(bytes, pos) else {
                };
                pos = next;
                    pos += 1;
                    break;
    let _ = pos;
    #[cfg(test)]
    super::super::expr::add_arrow_scan_bytes(pos - open);
    if !range_set {
        for (inner_open, tag) in inner {
            match tag {
                ParenArrow::No => cache.record_scan(inner_open, ParenArrow::No),
                _ => cache.record_inner(bytes, inner_open, tag),
            }
        }
        if res == Some(false) {
            for &inner_open in opens.iter().skip(1) {
                cache.record_scan(inner_open, ParenArrow::No);
            }
        }
    }
    res
