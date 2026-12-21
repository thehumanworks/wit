//! Path selection for tree, ls, rg and MCP. Adapters supply canonical
//! slash-delimited repository paths. The proofs also cover arbitrary bytes.
use vstd::prelude::*;

verus! {

pub open spec fn in_scope(path: Seq<u8>, base: Seq<u8>) -> bool {
    &&& base.len() <= path.len()
    &&& forall|i: int| 0 <= i < base.len() ==> path[i] == base[i]
    &&& base.len() == 0 || path.len() == base.len() || path[base.len() as int] == 47
}

pub const MAX_LINK_BYTES: usize = 4096;

pub open spec fn link_byte(c: u8) -> bool {
    c != 0 && c != 10 && c != 13 && c != 92
}

/// A bounded, relative Git target on one line. Check the hop budget
/// before expanding the target. Parent components are checked separately.
pub fn follow_link(target: &[u8], hops: usize) -> (ok: bool)
    ensures
        ok <==> hops < 40 && 0 < target.len() <= MAX_LINK_BYTES
            && target@[0] != 47 && (target.len() < 2 || target@[1] != 58)
            && forall|i: int| #![auto] 0 <= i < target.len() ==> link_byte(target@[i]),
{
    if hops >= 40 || target.is_empty() || target.len() > MAX_LINK_BYTES
        || target[0] == b'/' || (target.len() >= 2 && target[1] == b':') {
        return false;
    }
    let mut i = 0usize;
    while i < target.len()
        invariant
            i <= target.len(),
            forall|j: int| #![auto] 0 <= j < i ==> link_byte(target@[j]),
        decreases target.len() - i,
    {
        if matches!(target[i], b'\0' | b'\n' | b'\r' | b'\\') {
            assert(!link_byte(target@[i as int]));
            return false;
        }
        i += 1;
    }
    true
}

/// Remove one component. The empty path is the repository root and has
/// no parent. Every successful step strictly shortens the current path.
pub fn parent(path: &[u8]) -> (end: Option<usize>)
    ensures
        end.is_none() <==> path.len() == 0,
        match end {
            Some(n) => n < path.len()
                && (n == 0 || path@[n as int] == 47)
                && forall|i: int| n < i < path.len() ==> path@[i] != 47,
            None => true,
        },
{
    if path.is_empty() { return None; }
    let mut n = path.len() - 1;
    while n > 0 && path[n] != 47
        invariant
            n < path.len(),
            forall|i: int| n < i < path.len() ==> path@[i] != 47,
        decreases n,
    {
        n -= 1;
    }
    Some(n)
}

/// A directory scope matches the exact path and complete descendants.
/// The returned byte index is at EOF or immediately after the '/' boundary.
pub fn relative(path: &[u8], base: &[u8]) -> (r: Option<usize>)
    ensures
        r.is_some() <==> in_scope(path@, base@),
        match r {
            Some(i) => i <= path.len()
                && i == if base.len() == 0 || base.len() == path.len() {
                    base.len() as int
                } else { base.len() + 1 },
            None => true,
        },
{
    if base.len() > path.len() { return None; }
    let mut i = 0;
    while i < base.len()
        invariant
            i <= base.len() <= path.len(),
            forall|j: int| 0 <= j < i ==> path@[j] == base@[j],
        decreases base.len() - i,
    {
        if path[i] != base[i] {
            assert(!in_scope(path@, base@));
            return None;
        }
        i += 1;
    }
    if i == 0 || i == path.len() { Some(i) }
    else if path[i] == 47 { Some(i + 1) }
    else { None }
}

/// ls returns only the first component strictly beneath its base. The stop
/// index also distinguishes a direct file from an implied subdirectory.
pub fn child(path: &[u8], base: &[u8]) -> (r: Option<(usize, usize)>)
    ensures
        r.is_some() <==> (in_scope(path@, base@)
            && base.len() + (if base.len() == 0 { 0int } else { 1int }) < path.len()
            && path@[if base.len() == 0 { 0int } else { base.len() + 1 }] != 47),
        match r {
            None => true,
            Some((lo, hi)) => {
                &&& lo == if base.len() == 0 { 0int } else { base.len() + 1 }
                &&& lo < hi <= path.len()
                &&& forall|j: int| lo <= j < hi ==> path@[j] != 47
                &&& hi == path.len() || path@[hi as int] == 47
            },
        },
{
    let start = relative(path, base)?;
    if start == path.len() || path[start] == 47 { return None; }
    let mut end = start + 1;
    while end < path.len() && path[end] != 47
        invariant
            start < end <= path.len(),
            forall|j: int| start <= j < end ==> path@[j] != 47,
        decreases path.len() - end,
    {
        end += 1;
    }
    Some((start, end))
}

pub open spec fn slashes(path: Seq<u8>, start: int, stop: int) -> nat
    decreases stop - start,
{
    if stop <= start || stop > path.len() || start < 0 { 0 }
    else { slashes(path, start, stop - 1) + if path[stop - 1] == 47 { 1nat } else { 0nat } }
}

/// Exact base has depth zero. Otherwise count the components strictly below it.
pub fn depth(path: &[u8], base: &[u8]) -> (d: Option<usize>)
    ensures
        d.is_some() <==> in_scope(path@, base@),
        match d {
            None => true,
            Some(n) => {
                let start = if base.len() == 0 { 0int } else { base.len() + 1 };
                n == if start >= path.len() { 0int }
                    else { crate::lines::smaller(usize::MAX as int, 1int + slashes(path@, start, path.len() as int)) }
            },
        },
{
    let start = relative(path, base)?;
    if start == path.len() { return Some(0); }
    // A component may be empty on malformed input. Bound the counter
    // even for byte arrays consisting entirely of separators.
    let mut i = start;
    let mut n = 0usize;
    while i < path.len()
        invariant
            start <= i <= path.len(),
            n <= i - start,
            n == slashes(path@, start as int, i as int),
        decreases path.len() - i,
    {
        if path[i] == 47 { n += 1; }
        i += 1;
        proof { reveal_with_fuel(slashes, 2); }
    }
    if n == usize::MAX { Some(n) } else { Some(n + 1) }
}

/// Choose the deepest complete level that fits a tree output budget.
/// A too-wide root is shown clipped at depth one. Zero disables the cap.
pub fn tree_depth(counts: &[usize], limit: usize) -> (d: usize)
    ensures
        d <= counts.len(),
        (d == 0) == (counts.len() == 0),
        limit == 0 ==> d == counts.len(),
        d > 1 && limit > 0 ==> counts@[d - 1] <= limit,
        forall|i: int| d <= i < counts.len() ==> counts@[i] > limit,
{
    let mut d = counts.len();
    if limit == 0 { return d; }
    while d > 1
        invariant
            limit > 0,
            d <= counts.len(),
            (d == 0) == (counts.len() == 0),
            forall|i: int| d <= i < counts.len() ==> counts@[i] > limit,
        decreases d,
    {
        if counts[d - 1] <= limit { return d; }
        d -= 1;
    }
    d
}

} // verus!
