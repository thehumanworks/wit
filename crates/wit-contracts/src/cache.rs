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

/// Text reads can select one blob explicitly. A directory containing just
/// one eligible file is still a scan, as is a multi-path search.
pub const NAMED_TEXT_BYTES: u64 = 16 * 1024 * 1024;

pub fn text_limit(paths: usize, file: bool, scan_limit: u64) -> (limit: u64)
    ensures
        paths == 1 && file ==> limit == NAMED_TEXT_BYTES,
        paths != 1 || !file ==> limit == scan_limit,
{
    if paths == 1 && file { NAMED_TEXT_BYTES } else { scan_limit }
}

/// Validate each raw chunk against both the pinned length and the hard
/// ceiling before appending anything, even when Content-Length is absent.
pub fn fits_chunk(received: usize, part: usize, declared: u64) -> (fits: bool)
    ensures fits <==> received + part <= declared <= NAMED_TEXT_BYTES,
{
    declared <= NAMED_TEXT_BYTES && received as u128 + part as u128 <= declared as u128
}

/// A partial read may answer the requested lines, but must never satisfy
/// a later full read or evict an existing entry in the blob cache.
pub fn cache_whole(received: usize, declared: u64, budget: usize) -> (keep: bool)
    ensures keep <==> received == declared && received <= budget,
{
    received as u128 == declared as u128 && received <= budget
}

} // verus!
