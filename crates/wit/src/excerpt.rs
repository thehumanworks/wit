//! Long-line presentation shared by the CLI and snapshot search tools.
//! Match offsets are byte positions in the original line, before any cuts.
pub(crate) const WIDTH: usize = 240;
const GAP: &str = "[…]";

/// A single line can contain several independent queries. Coalesce their
/// windows in source order so one query cannot hide another or duplicate
/// overlapping text. With no anchor (context or -v), show the beginning.
pub(crate) fn render(line: &[u8], hits: &[(usize, usize)], width: usize) -> String {
    if line.len() <= width {
        return String::from_utf8_lossy(line).into_owned();
    }
    let mut windows = Vec::new();
    let anchors = if hits.is_empty() { &[(0, 0)][..] } else { hits };
    for &(start, end) in anchors {
        let (lo, left, right, hi) = wit_contracts::rg::excerpt(line.len(), start, end, width)
            .expect("match offsets within the source line");
        windows.push((lo, left));
        if right < hi {
            windows.push((right, hi));
        }
    }
    windows.sort_unstable();
    let mut out = String::new();
    let mut through = 0;
    let utf8 = std::str::from_utf8(line).ok();
    for (lo, hi) in windows {
        // Round outwards to keep even a match bisecting a code point
        // (rg byte regexes). Invalid UTF-8 retains rg's lossy display.
        let (lo, hi) = utf8.map_or((lo, hi), |s| {
            (s.floor_char_boundary(lo), s.ceil_char_boundary(hi))
        });
        if hi <= through {
            continue;
        }
        if lo > through {
            out.push_str(GAP);
        }
        out.push_str(&String::from_utf8_lossy(&line[through.max(lo)..hi]));
        through = hi;
    }
    if through < line.len() {
        out.push_str(GAP);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_line_excerpts_share_overlapping_text_and_mark_each_gap() {
        let line = b"1234567890abcdef";
        assert_eq!(render(line, &[(9, 10)], 16), "1234567890abcdef");
        assert_eq!(render(line, &[(0, 1)], 5), "12345[…]");
        assert_eq!(render(line, &[(16, 16)], 5), "[…]bcdef");
        assert_eq!(render(line, &[(5, 7)], 6), "[…]456789[…]");
        assert_eq!(render(line, &[(8, 10), (6, 8)], 4), "[…]67890a[…]");
        assert_eq!(render(line, &[(13, 15), (1, 3)], 4), "1234[…]cdef");
        assert_eq!(render(line, &[(2, 14)], 5), "[…]34[…]bcd[…]");
        assert_eq!(render(line, &[], 4), "1234[…]");
    }

    #[test]
    fn long_line_excerpts_keep_code_points_at_both_boundaries() {
        let line = "123🪴λ🪴456";
        assert_eq!(render(line.as_bytes(), &[(7, 9)], 4), "[…]🪴λ🪴[…]");
        assert_eq!(render(line.as_bytes(), &[(4, 5)], 2), "[…]🪴[…]");
    }
}
