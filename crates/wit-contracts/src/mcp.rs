//! Shared MCP response, cursor and Code Mode semantics. The host supplies
//! identity comparisons and the serialized envelope length.
use vstd::prelude::*;

verus! {

pub enum Surface { Direct, Code }

pub open spec fn bound(entries: Seq<(&str,&str)>, tool: &str, method: &str) -> bool {
    exists|i: int| 0 <= i < entries.len() && (#[trigger] entries[i]).0@ == tool@ && entries[i].1@ == method@
}

/// A host operation and its JavaScript method must belong to the same
/// descriptor. Searching the two columns independently would allow swaps.
pub fn provides(entries: &[(&str, &str)], tool: &str, method: &str) -> (found: bool)
    ensures found <==> bound(entries@, tool, method),
{
    let mut i = 0usize;
    while i < entries.len()
        invariant i <= entries.len(),
            forall|j: int| 0 <= j < i ==> ((#[trigger] entries@[j]).0@ != tool@ || entries@[j].1@ != method@),
        decreases entries.len() - i,
    {
        if entries[i].0 == tool && entries[i].1 == method {
            assert(entries@[i as int].0@ == tool@ && entries@[i as int].1@ == method@);
            return true;
        }
        i += 1;
    }
    false
}

pub open spec fn complete(reg: Seq<(&str,&str)>) -> bool {
    &&& reg.len() == 8
    &&& bound(reg, "wit_find_repositories", "findRepositories")
    &&& bound(reg, "wit_refs", "refs")
    &&& bound(reg, "wit_open", "open")
    &&& bound(reg, "wit_list", "list")
    &&& bound(reg, "wit_search_code", "searchCode")
    &&& bound(reg, "wit_read", "read")
    &&& bound(reg, "wit_ast", "ast")
    &&& bound(reg, "wit_context", "context")
}

/// Order is irrelevant. A duplicate or a swapped binding leaves a required
/// pair missing, even when the registration count is correct.
pub fn registry(entries: &[(&str, &str)]) -> (ok: bool)
    ensures ok <==> complete(entries@),
{
    entries.len() == 8
        && provides(entries, "wit_find_repositories", "findRepositories")
        && provides(entries, "wit_refs", "refs")
        && provides(entries, "wit_open", "open")
        && provides(entries, "wit_list", "list")
        && provides(entries, "wit_search_code", "searchCode")
        && provides(entries, "wit_read", "read")
        && provides(entries, "wit_ast", "ast")
        && provides(entries, "wit_context", "context")
}

/// Direct mode requires the parent registry. Code Mode is opt-in and also
/// requires the same complete set in the worker's compiled method catalog.
pub fn surface(code: bool, host: &[(&str, &str)], worker: &[(&str, &str)]) -> (out: Option<Surface>)
    ensures
        out.is_some() <==> (complete(host@) && (!code || complete(worker@))),
        out.is_some() ==> ((out.unwrap() is Direct) <==> !code),
        out.is_some() ==> ((out.unwrap() is Code) <==> code),
{
    if !registry(host) { return None; }
    if !code { Some(Surface::Direct) }
    else if registry(worker) { Some(Surface::Code) }
    else { None }
}

/// A failed reservation cannot advance the counter. Successful attempts
/// charge exactly one page or snapshot, including attempts that fail later.
pub fn charge(used: u32, maximum: u32) -> (next: Option<u32>)
    ensures
        next.is_some() <==> used < maximum,
        next.is_some() ==> next.unwrap() == used + 1 && next.unwrap() <= maximum,
{
    if used >= maximum { None } else { Some(used + 1) }
}

pub fn allowed(value: usize, lower: usize, upper: usize) -> (ok: bool)
    ensures ok <==> lower <= value <= upper,
{
    lower <= value && value <= upper
}

/// A cursor is meaningful only in the same operation, immutable snapshot
/// and normalized request. The first page has no cursor, never offset zero.
pub fn resume(version: u8, tool: bool, snapshot: bool, request: bool, offset: usize)
    -> (ok: bool)
    ensures ok <==> version == 1 && tool && snapshot && request && 0 < offset < usize::MAX,
{
    version == 1 && tool && snapshot && request && offset > 0 && offset < usize::MAX
}

/// More data requires strict progress and at least one representable item
/// after the returned prefix. The caller rejects None when more is true.
pub fn continuation(offset: usize, returned: usize, more: bool) -> (next: Option<usize>)
    ensures
        next.is_some() <==> more && returned > 0 && offset + returned < usize::MAX,
        next.is_some() ==> offset < next.unwrap() < usize::MAX && next.unwrap() == offset + returned,
        next.is_some() ==> resume_possible(next.unwrap() as int),
{
    if more && returned > 0 && returned < usize::MAX - offset { Some(offset + returned) }
    else { None }
}

pub open spec fn resume_possible(offset: int) -> bool {
    0 < offset < usize::MAX
}

pub enum Action { Emit, Shrink, Reject }

/// Only emit a whole envelope within budget. A non-final page must make
/// progress. Shrinking removes one whole item, never part of an item.
pub fn page(len: usize, more: bool, bytes: usize, limit: usize) -> (r: Action)
    ensures
        (r is Emit) <==> bytes <= limit && (!more || len > 0),
        (r is Shrink) <==> bytes > limit && len > 1,
        (r is Reject) <==> (more && len == 0 || (bytes > limit && len <= 1)),
{
    if len == 0 && more { Action::Reject }
    else if bytes <= limit { Action::Emit }
    else if len > 1 { Action::Shrink }
    else { Action::Reject }
}

/// Keep the warning threshold at exactly four fifths, without multiplying
/// native-width byte counts or subtracting a larger size from a smaller cap.
pub fn budget(bytes: usize, limit: usize) -> (r: (usize, bool))
    ensures
        bytes <= limit ==> r.0 + bytes == limit,
        bytes > limit ==> r.0 == 0,
        r.1 <==> 5 * bytes >= 4 * limit,
{
    let remaining = limit.saturating_sub(bytes);
    (remaining, bytes >= limit - limit / 5)
}

/// Merge exactly touching or overlapping, ordered one-based windows
/// belonging to the same source. A merged span never contains a gap.
pub fn merge(same_source: bool, first: usize, last: usize, start: usize, end: usize)
    -> (stop: Option<usize>)
    ensures
        stop.is_some() <==> same_source && 0 < first <= last &&
            first <= start <= end && start <= last + 1,
        match stop {
            None => true,
            Some(hi) => {
                &&& hi == if last > end { last } else { end }
                &&& forall|n: int| #[trigger] crate::lines::contains(first as int, hi + 1, n)
                    <==> (first <= n <= last || start <= n <= end)
            }
        },
{
    if !same_source || first == 0 || first > last || first > start || start > end { return None; }
    if start - 1 > last { return None; }
    Some(if last > end { last } else { end })
}

/// Evidence and path hits determine relevance. Earlier lines earn a
/// bounded bonus. Location alone must never turn into a negative penalty.
pub fn score(exact: u32, path: u32, hits: u32, start: usize) -> (rank: i64)
    ensures
        0 <= rank,
        100 * exact + 25 * path + 10 * hits <= rank <= 100 * exact + 25 * path + 10 * hits + 20,
        rank == 100 * exact + 25 * path + 10 * hits
            + (20 - crate::lines::smaller(20, start as int / 100)),
{
    let penalty = crate::lines::head(20, start / 100);
    (exact as i64) * 100 + (path as i64) * 25 + (hits as i64) * 10 + 20 - penalty as i64
}

/// First hits precede all repeats. While searching, the final number of
/// first hits lies between known and possible. Retain only repeats whose
/// possible positions intersect this page. Set both bounds equal at EOF.
pub fn repeat_in_window(index: usize, known: usize, possible: usize, offset: usize, limit: usize)
    -> (keep: bool)
    ensures
        keep <==> known <= possible && limit > 0 &&
            index + possible >= offset && index + known < offset + limit,
{
    if known > possible || limit == 0 { return false; }
    if index >= offset {
        index - offset < limit && known < limit - (index - offset)
    } else {
        possible >= offset - index && (known < offset - index || known - (offset - index) < limit)
    }
}

} // verus!
