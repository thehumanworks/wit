//! Cache decisions shared by fresh and cached memory reads.
use vstd::prelude::*;

verus! {

pub enum Admission {
    Store(usize),
    Evict(usize),
    TooLarge,
}

/// Never evict an existing entry for a blob that cannot fit by itself.
/// Otherwise return either the exact new usage or the minimum number of
/// bytes to reclaim. No addition is performed until it is known to fit.
pub fn admit_blob(used: usize, size: usize, budget: usize) -> (r: Admission)
    ensures
        (r is TooLarge) <==> size > budget,
        (r is Store) <==> used + size <= budget,
        (r is Evict) <==> size <= budget && used + size > budget,
        match r {
            Admission::Store(n) => n == used + size && n <= budget,
            Admission::Evict(n) => 0 < n <= used && used + size - n == budget,
            Admission::TooLarge => true,
        },
{
    if size > budget { return Admission::TooLarge; }
    let room = budget - size;
    if used <= room { Admission::Store(used + size) }
    else { Admission::Evict(used - room) }
}

/// A hit in the cache does not waive the byte limit of the current caller.
/// Unknown size metadata never overrides the actual decoded size.
pub fn readable(bytes: usize, limit: u64) -> (ok: bool)
    ensures ok <==> bytes <= limit,
{
    bytes as u128 <= limit as u128
}

} // verus!
