//! Tree-sitter supplies zero-based, half-open coordinates. Wit exposes
//! one-based inclusive source line spans for symbols and raw query captures.
use vstd::prelude::*;

verus! {

pub fn span(first: usize, end: usize, column: usize) -> (out: Option<(usize,usize)>)
    ensures
        out.is_some() <==> first <= end && first < usize::MAX &&
            (end < usize::MAX || column == 0),
        match out {
            None => true,
            Some((lo,hi)) => {
                &&& 1 <= lo <= hi
                &&& lo == first + 1
                &&& hi == if column == 0 && end > first { end as int } else { end + 1 }
                &&& forall|row: int| #[trigger] crate::lines::contains(lo as int, hi + 1, row + 1)
                    <==> (row == first || (first < row <= end && (row < end || column > 0)))
            },
        },
{
    if first > end || first == usize::MAX { return None; }
    if column == 0 && end > first { Some((first + 1, end)) }
    else if end == usize::MAX { None }
    else { Some((first + 1, end + 1)) }
}

/// Return exactly those lines of an ordered symbol that have not already
/// been printed for an enclosing or overlapping definition.
pub fn uncovered(first: usize, last: usize, covered: usize) -> (next: Option<usize>)
    ensures
        next.is_some() <==> 0 < first <= last && covered < last,
        match next {
            None => true,
            Some(start) => {
                &&& first <= start <= last && covered < start
                &&& forall|n: int| #[trigger] crate::lines::contains(start as int, last + 1, n)
                        <==> (first <= n <= last && covered < n)
            },
        },
{
    if first == 0 || first > last || last <= covered { None }
    else if first <= covered { Some(covered + 1) }
    else { Some(first) }
}

pub fn keep(any_kind: bool, kind_matched: bool, name_matched: Option<bool>) -> (yes: bool)
    ensures yes <==> (any_kind || kind_matched)
        && (name_matched.is_none() || name_matched.unwrap()),
{
    match name_matched {
        Some(false) => false,
        _ => any_kind || kind_matched,
    }
}

/// A missing declaring type (including a free or nested function) cannot
/// establish membership. Compare both identifiers exactly, including case.
pub fn member(owner: &str, method: &str, declared: Option<&str>, name: &str) -> (yes: bool)
    ensures yes <==> owner@.len() > 0 && method@.len() > 0
        && declared.is_some() && declared.unwrap()@ == owner@ && name@ == method@,
{
    match declared {
        Some(ty) => !owner.is_empty() && !method.is_empty() && ty == owner && name == method,
        None => false,
    }
}

pub open spec fn identifier_byte(c: u8, first: bool) -> bool {
    65 <= c <= 90 || 97 <= c <= 122 || c == 95 || (!first && 48 <= c <= 57)
}

/// Only a bounded, literal identifier may become a GitHub search term.
/// Regex operators, query qualifiers and separators stay out of the request.
#[allow(clippy::manual_is_ascii_check, reason = "Verus has no specification for ASCII predicates")]
pub fn hint_identifier(name: &[u8]) -> (yes: bool)
    ensures yes <==> 0 < name.len() <= 128 &&
        forall|i: int| #![auto] 0 <= i < name.len() ==> identifier_byte(name@[i], i == 0),
{
    if name.is_empty() || name.len() > 128 { return false; }
    let mut i = 0usize;
    while i < name.len()
        invariant
            0 < name.len() <= 128, i <= name.len(),
            forall|j: int| #![auto] 0 <= j < i ==> identifier_byte(name@[j], j == 0),
        decreases name.len() - i,
    {
        let c = name[i];
        if !(matches!(c, b'A'..=b'Z' | b'a'..=b'z' | b'_') ||
             (i > 0 && matches!(c, b'0'..=b'9'))) {
            assert(!identifier_byte(name@[i as int], i == 0));
            return false;
        }
        i += 1;
    }
    true
}

/// Scanning every candidate cannot establish absence in the snapshot.
pub fn exhaustive(scan_complete: bool, candidates_only: bool) -> (yes: bool)
    ensures yes <==> scan_complete && !candidates_only,
{
    scan_complete && !candidates_only
}

/// Equal spans are aliases, not parents. Adjacent half-open ranges are disjoint.
pub fn encloses(parent_lo: usize, parent_hi: usize, lo: usize, hi: usize) -> (yes: bool)
    ensures yes <==> parent_lo <= lo < hi <= parent_hi && (parent_lo < lo || hi < parent_hi),
{
    parent_lo <= lo && lo < hi && hi <= parent_hi && (parent_lo != lo || parent_hi != hi)
}

/// An admission cannot overflow. Count framing bytes (e.g. a line feed)
/// in the same decision as the source, before mutating the output buffer.
pub fn fits(used: usize, amount: usize, framing: usize, limit: usize) -> (ok: bool)
    ensures ok <==> used + amount + framing <= limit,
{
    used <= limit && amount <= limit - used && framing <= limit - used - amount
}

pub open spec fn boundary(text: Seq<u8>, i: int) -> bool {
    i == 0 || i == text.len() ||
        (0 < i < text.len() && (text[i] < 128 || text[i] >= 192))
}

/// On UTF-8, a cut must be at EOF or just before a non-continuation byte.
/// The prefix is maximal after reserving space for the ellipsis.
pub fn prefix(text: &[u8], limit: usize, marker: usize) -> (out: Option<usize>)
    ensures
        out.is_some() <==> text.len() <= limit || marker <= limit,
        match out {
            None => true,
            Some(end) => {
                &&& end <= text.len() && boundary(text@, end as int)
                &&& (end == text.len()) == (text.len() <= limit)
                &&& end < text.len() ==> end + marker <= limit
                &&& forall|i: int| end < i <= text.len() && i + marker <= limit
                    ==> !#[trigger] boundary(text@, i)
            }
        },
{
    if text.len() <= limit { return Some(text.len()); }
    if marker > limit { return None; }
    let mut pos = limit - marker;
    while pos > 0 && text[pos] >= 128 && text[pos] < 192
        invariant
            pos + marker <= limit < text.len(),
            forall|i: int| pos < i <= text.len() && i + marker <= limit
                ==> !#[trigger] boundary(text@, i),
        decreases pos,
    {
        pos -= 1;
    }
    Some(pos)
}

/// Prefer the entire callable. Center a shorter excerpt on the matching
/// line, moving it inwards at either boundary. All lines are one-based.
pub fn function_window(first: usize, last: usize, hit: usize, cap: usize)
    -> (out: Option<(usize, usize)>)
    ensures
        out.is_some() <==> 0 < first <= hit <= last && cap > 0,
        match out {
            None => true,
            Some((lo, hi)) => {
                &&& first <= lo <= hit <= hi <= last
                &&& hi - lo + 1 == crate::lines::smaller(last - first + 1, cap as int)
                &&& lo == first || hi == last || hit - lo == cap / 2
            },
        },
{
    if first == 0 || first > hit || hit > last || cap == 0 { return None; }
    if last - first < cap { return Some((first, last)); }
    let lo = if hit - first < cap / 2 { first } else { hit - cap / 2 };
    if last - lo < cap { Some((last - (cap - 1), last)) }
    else { Some((lo, lo + (cap - 1))) }
}

/// Never guess between modules or follow a cycle, exclusion or over-budget edge.
pub fn follow_export(candidates: usize, allowed: bool, cycle: bool, visited: usize, limit: usize)
    -> (yes: bool)
    ensures yes <==> candidates == 1 && allowed && !cycle && visited < limit,
{
    candidates == 1 && allowed && !cycle && visited < limit
}

} // verus!
