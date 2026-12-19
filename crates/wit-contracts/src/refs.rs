//! Ref precedence, immutable commit identity and branch-cache publication.
//! IDs are opaque byte strings. Git and GitHub supply graph facts.
use vstd::prelude::*;

verus! {

pub open spec fn hex(c: u8) -> bool {
    48 <= c <= 57 || 65 <= c <= 70 || 97 <= c <= 102
}

pub open spec fn full(id: Seq<u8>) -> bool {
    id.len() == 40 && forall|i: int| #![auto] 0 <= i < 40 ==> hex(id[i])
}

#[allow(clippy::manual_is_ascii_check, reason = "Verus has no specification for u8::is_ascii_hexdigit")]
pub fn full_sha(id: &[u8]) -> (yes: bool)
    ensures yes <==> full(id@),
{
    if id.len() != 40 { return false; }
    let mut i = 0usize;
    while i < 40
        invariant
            id.len() == 40, i <= 40,
            forall|j: int| #![auto] 0 <= j < i ==> hex(id@[j]),
        decreases 40 - i,
    {
        let c = id[i];
        if !matches!(c, b'0'..=b'9' | b'A'..=b'F' | b'a'..=b'f') {
            assert(!full(id@));
            return false;
        }
        i += 1;
    }
    true
}

pub open spec fn equal_digit(a: u8, b: u8) -> bool {
    a == b || (65 <= a <= 70 && a + 32 == b) || (65 <= b <= 70 && b + 32 == a)
}

pub open spec fn same(a: Seq<u8>, b: Seq<u8>) -> bool {
    full(a) && full(b) && forall|i: int| #![auto] 0 <= i < 40 ==> equal_digit(a[i], b[i])
}

/// Never treat two equal but short, empty or non-hex IDs as a valid pin.
pub fn same_commit(a: &[u8], b: &[u8]) -> (yes: bool)
    ensures yes <==> same(a@, b@),
{
    if !full_sha(a) || !full_sha(b) { return false; }
    let mut i = 0usize;
    while i < 40
        invariant
            full(a@), full(b@), i <= 40,
            forall|j: int| #![auto] 0 <= j < i ==> equal_digit(a@[j], b@[j]),
        decreases 40 - i,
    {
        let left = if a[i] >= 97 { a[i] - 32 } else { a[i] };
        let right = if b[i] >= 97 { b[i] - 32 } else { b[i] };
        assert(hex(a@[i as int]) && hex(b@[i as int]));
        if left != right {
            assert(!same(a@, b@));
            return false;
        }
        i += 1;
    }
    true
}

/// An immutable session key must retain both the repository and the exact
/// resolved commit, including when the requested name was an alias.
pub fn snapshot_id(repo: &str, commit: &str) -> (id: String)
    ensures id@ == repo@.push('@') + commit@,
{
    let mut value = String::new();
    value.push_str(repo);
    value.push('@');
    value.push_str(commit);
    value
}

pub enum Lookup { Primary, Retry, Public }

/// A public retry is local to one read. Never retry a success, a transport
/// failure or a request with no configured header. Keep the primary failure
/// if the retry fails. A completed retry can never ask for another one.
pub fn lookup(attached: bool, success: bool, rejected: bool, retry: Option<bool>)
    -> (decision: Lookup)
    ensures
        (decision is Retry) <==> attached && !success && rejected && retry.is_none(),
        (decision is Public) <==> attached && !success && rejected && retry == Some(true),
        (decision is Primary) <==> !attached || success || !rejected || retry == Some(false),
{
    if success || !attached || !rejected { return Lookup::Primary; }
    match retry {
        None => Lookup::Retry,
        Some(true) => Lookup::Public,
        Some(false) => Lookup::Primary,
    }
}

pub enum Choice { Branch, Tag, Missing }

/// An explicitly qualified name cannot fall through to the other namespace.
/// If both exist, a bare name always denotes a branch.
pub fn choose(explicit_branch: bool, explicit_tag: bool, branch: bool, tag: bool) -> (r: Choice)
    ensures
        (r is Branch) <==> branch && !explicit_tag,
        (r is Tag) <==> tag && !explicit_branch && (explicit_tag || !branch),
        (r is Missing) <==> (!branch || explicit_tag) && (!tag || explicit_branch),
{
    if !explicit_tag && branch { Choice::Branch }
    else if !explicit_branch && tag { Choice::Tag }
    else { Choice::Missing }
}

/// A stale branch may be served only if its publication marker describes
/// this exact repository, branch, remote and local commit. A forced refresh
/// always bypasses it. The remote tip need not still equal a valid stale pin.
pub fn reuse(force: bool, identity: bool, published: &[u8], head: &[u8]) -> (yes: bool)
    ensures yes <==> !force && identity && same(published@, head@),
{
    !force && identity && same_commit(published, head)
}

pub struct Comparison {
    pub ahead: usize,
    pub behind: usize,
    pub merged: bool,
    pub use_first_unique: bool,
}

/// Counts are cardinalities of the two reachability differences. A branch
/// is merged exactly when it has no unique commits. Distinct tips require
/// at least one nonempty difference. Missing comparisons are never zeros.
pub fn compare(default: bool, identical: bool, counts: Option<(usize,usize)>)
    -> (r: Option<Comparison>)
    ensures
        r.is_some() <==> ((!default || identical) && match counts {
            None => identical,
            Some((a,b)) => identical == (a == 0 && b == 0),
        }),
        match r {
            None => true,
            Some(c) => {
                &&& identical ==> c.ahead == 0 && c.behind == 0
                &&& counts.is_some() ==> (c.ahead, c.behind) == counts.unwrap()
                &&& c.merged <==> c.ahead == 0
                &&& c.use_first_unique <==> c.ahead > 0
                &&& default ==> c.merged && !c.use_first_unique && c.behind == 0
            },
        },
{
    if default && !identical { return None; }
    let (ahead,behind) = match counts {
        Some(pair) => pair,
        None => if identical { (0,0) } else { return None; },
    };
    if identical != (ahead == 0 && behind == 0) { return None; }
    Some(Comparison { ahead, behind, merged: ahead == 0, use_first_unique: ahead > 0 })
}

} // verus!
