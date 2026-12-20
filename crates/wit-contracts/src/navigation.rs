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
