//! Selection decisions shared by command adapters. Classifiers provide
//! observations about files and syntax, never assertions about runtime behavior.
use vstd::prelude::*;

verus! {

/// A command in a session must read the same repository at the full pinned
/// commit. A moving name is never an acceptable substitute, even if unchanged.
pub fn session_read(repo: &str, bound: &str, requested: &[u8], pinned: &[u8]) -> (ok: bool)
    ensures ok <==> repo@ == bound@ && crate::refs::same(requested@, pinned@),
{
    repo == bound && crate::refs::same_commit(requested, pinned)
}

/// GitHub can truncate even a small response. A local cap is inclusive.
pub fn complete_tree(truncated: bool, count: usize, cap: usize) -> (ok: bool)
    ensures ok <==> !truncated && count <= cap,
{
    !truncated && count <= cap
}

/// A directory just emitted is expanded only when a child could still
/// contribute to the requested prefix (including pagination lookahead).
pub fn descend(directory: bool, level: usize, depth: usize, seen: usize, limit: usize) -> (expand: bool)
    ensures expand <==> directory && level < depth && seen < limit,
{
    directory && level < depth && seen < limit
}

pub open spec fn wanted(version: &str, request: &str) -> bool {
    request@.len() == 0 || version@ == request@
}

pub open spec fn sole(versions: Seq<&str>, request: &str, i: int) -> bool {
    &&& 0 <= i < versions.len()
    &&& wanted(versions[i], request)
    &&& forall|j: int| 0 <= j < versions.len() && wanted(#[trigger] versions[j], request) ==> j == i
}

/// Rows already match the consumer's package name and dependency edges.
/// A version narrows that set. Two sources at the same version remain
/// ambiguous. Never choose the first, newest or first supported source.
pub fn locked_row(versions: &[&str], request: &str) -> (result: Option<usize>)
    ensures match result {
        Some(i) => sole(versions@, request, i as int),
        None => forall|i: int| !sole(versions@, request, i),
    },
{
    let mut found = versions.len();
    let mut i = 0usize;
    while i < versions.len()
        invariant
            i <= versions.len(),
            found == versions.len() || (found < i && wanted(versions@[found as int], request)),
            forall|j: int| 0 <= j < i && wanted(#[trigger] versions@[j], request) ==> j == found,
        decreases versions.len() - i,
    {
        if request.is_empty() || versions[i] == request {
            if found != versions.len() {
                proof {
                    assert forall|k: int| !sole(versions@, request, k) by {
                        if sole(versions@, request, k) {
                            assert(wanted(versions@[found as int], request));
                            assert(wanted(versions@[i as int], request));
                            assert(found == k && i == k);
                        }
                    }
                }
                return None;
            }
            found = i;
        }
        i += 1;
    }
    if found == versions.len() {
        proof {
            assert forall|k: int| !sole(versions@, request, k) by {
                if sole(versions@, request, k) { assert(k == found); }
            }
        }
        None
    } else { Some(found) }
}

/// Release metadata must name the exact locked artifact. A missing
/// integrity value is never a match, even when both sides omit it.
pub fn release_matches(name: &str, version: &str, digest: &str, actual_name: &str,
                       actual_version: &str, actual_digest: &str) -> (ok: bool)
    ensures ok <==> name@.len() > 0 && version@.len() > 0 && digest@.len() > 0
        && name@ == actual_name@ && version@ == actual_version@ && digest@ == actual_digest@,
{
    !name.is_empty() && !version.is_empty() && !digest.is_empty()
        && name == actual_name && version == actual_version && digest == actual_digest
}

/// A clean source record and exact upstream revision are both necessary
/// for attributing a dependency. A branch or short ID is insufficient.
pub fn dependency_pin(clean: bool, locked: &[u8], actual: &[u8]) -> (ok: bool)
    ensures ok <==> clean && crate::refs::same(locked@, actual@),
{
    clean && crate::refs::same_commit(locked, actual)
}

/// Show exactly the first example for this canonical command path.
pub fn example(path: &str, entries: &[(&str, &str)]) -> (result: Option<usize>)
    ensures match result {
        Some(i) => {
            &&& i < entries.len() && entries@[i as int].0@ == path@
            &&& forall|j: int| 0 <= j < i ==> (#[trigger] entries@[j]).0@ != path@
        },
        None => forall|j: int| 0 <= j < entries.len() ==> (#[trigger] entries@[j]).0@ != path@,
    },
{
    let mut i = 0usize;
    while i < entries.len()
        invariant
            i <= entries.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] entries@[j]).0@ != path@,
        decreases entries.len() - i,
    {
        if entries[i].0 == path { return Some(i); }
        i += 1;
    }
    None
}

/// Do not return a location for a non-unique match, a missing line, or
/// source that contradicts the traceback. Output is zero-based, half-open.
pub fn frame(matches: usize, agrees: bool, line: usize, total: usize, radius: usize)
    -> (result: Option<(usize, usize)>)
    ensures
        result.is_some() <==> matches == 1 && agrees && 1 <= line <= total,
        match result {
            Some((lo, hi)) => {
                &&& lo < line <= hi <= total
                &&& lo == if line - 1 <= radius { 0int } else { line - 1 - radius }
                &&& hi == crate::lines::smaller(total as int, line + radius)
            },
            None => true,
        },
{
    if matches != 1 || !agrees || line == 0 || line > total { return None; }
    Some(crate::lines::around(total, line - 1, radius, radius))
}

/// A test override must never be offered as a production setting. Prefer
/// evidence with a check, and prefer a guard to an incidental reference.
pub enum Role { Setting, Use, Test }

pub fn evidence(test: bool, setting: bool, guard: bool, check: bool) -> (rank: (Role, u8))
    ensures
        (rank.0 is Test) <==> test,
        (rank.0 is Setting) <==> !test && setting,
        (rank.0 is Use) <==> !test && !setting,
        rank.1 <= 1,
        (rank.1 == 1) <==> ((test && check) || (!test && !setting && guard)),
{
    if test { (Role::Test, if check { 1 } else { 0 }) }
    else if setting { (Role::Setting, 0) }
    else { (Role::Use, if guard { 1 } else { 0 }) }
}

/// Three-valued build conditions. A decisive operand beats an unknown tag.
/// None means the requested target does not supply enough information.
pub fn combine(a: Option<bool>, b: Option<bool>, and: bool) -> (result: Option<bool>)
    ensures
        (result == Some(true)) <==> (if and { a == Some(true) && b == Some(true) }
                                      else { a == Some(true) || b == Some(true) }),
        (result == Some(false)) <==> (if and { a == Some(false) || b == Some(false) }
                                       else { a == Some(false) && b == Some(false) }),
{
    match (a, b) {
        (Some(x), Some(y)) => Some(if and { x && y } else { x || y }),
        (Some(x), None) | (None, Some(x)) => if x != and { Some(x) } else { None },
        _ => None,
    }
}

} // verus!
