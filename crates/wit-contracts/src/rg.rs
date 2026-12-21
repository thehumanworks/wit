//! The regex engine supplies matching source line indices in increasing order.
//! Context belongs to the selected hits, even after the last permitted hit.
use vstd::prelude::*;

verus! {

pub open spec fn valid(hits: Seq<usize>, total: int, n: int) -> bool {
    &&& 0 <= n <= hits.len()
    &&& forall|k: int| 0 <= k < n ==> hits[k] < total
    &&& forall|k: int| 1 <= k < n ==> hits[k-1] < #[trigger] hits[k]
}

pub open spec fn nearby(hits: Seq<usize>, n: int, b: int, a: int, i: int) -> bool {
    exists|k: int| 0 <= k < n && #[trigger] hits[k] - b <= i <= hits[k] + a
}

pub open spec fn emitted(w: Seq<(usize,usize)>, i: int) -> bool {
    exists|j: int| 0 <= j < w.len() && #[trigger] w[j].0 <= i < w[j].1
}

pub open spec fn separated(w: Seq<(usize,usize)>, total: int) -> bool {
    &&& forall|j: int| 0 <= j < w.len() ==> #[trigger] w[j].0 < w[j].1 <= total
    &&& forall|j: int, k: int| 0 <= j < k < w.len() ==> #[trigger] w[j].1 < #[trigger] w[k].0
}

proof fn append_interval(w: Seq<(usize,usize)>, v: Seq<(usize,usize)>,
                         lo: usize, hi: usize, total: int)
    requires
        separated(w, total), lo < hi <= total,
        w.len() > 0 ==> w.last().0 <= lo && w.last().1 <= hi,
        v == if w.len() > 0 && lo <= w.last().1 {
            w.update(w.len() - 1, (w.last().0, hi))
        } else { w.push((lo, hi)) },
    ensures
        separated(v, total),
        v.len() > 0, v.last().0 <= lo, v.last().1 == hi,
        forall|i: int| #[trigger] emitted(v, i) <==> (emitted(w, i) || lo <= i < hi),
{
    let merge = w.len() > 0 && lo <= w.last().1;
    let last = v.len() - 1;
    assert forall|j: int, k: int| 0 <= j < k < v.len() implies #[trigger] v[j].1 < #[trigger] v[k].0 by {
        if !merge && k == last && j < last - 1 {
            assert(w[j].1 < w[last - 1].0);
        }
    }
    assert forall|i: int| #[trigger] emitted(v, i) <==> (emitted(w, i) || lo <= i < hi) by {
        if emitted(v, i) {
            let j = choose|j: int| 0 <= j < v.len() && #[trigger] v[j].0 <= i < v[j].1;
            if i < lo || i >= hi {
                assert(0 <= j < w.len() && w[j].0 <= i < w[j].1);
                assert(emitted(w, i));
            }
        }
        if emitted(w, i) {
            let j = choose|j: int| 0 <= j < w.len() && #[trigger] w[j].0 <= i < w[j].1;
            assert(0 <= j < v.len() && v[j].0 <= i < v[j].1);
            assert(emitted(v, i));
        }
        if lo <= i < hi {
            assert(v[last].0 <= i < v[last].1);
            assert(emitted(v, i));
        }
    }
}

/// The unique maximal, ordered, disjoint runs of source lines within the
/// requested distance of any of the first limit hits. Malformed hits fail.
pub fn windows(hits: &[usize], total: usize, limit: usize, before: usize, after: usize)
    -> (out: Option<Vec<(usize,usize)>>)
    ensures
        out.is_some() <==> valid(hits@, total as int,
            crate::lines::smaller(hits@.len() as int, limit as int)),
        match out {
            None => true,
            Some(w) => {
                &&& separated(w@, total as int)
                &&& forall|i: int| #[trigger] emitted(w@, i) <==>
                    (0 <= i < total && nearby(hits@,
                        crate::lines::smaller(hits@.len() as int, limit as int),
                        before as int, after as int, i))
            },
        },
{
    let n = crate::lines::head(hits.len(), limit);
    let mut w = Vec::<(usize,usize)>::new();
    let mut k = 0usize;
    while k < n
        invariant
            k <= n <= hits.len(),
            n == crate::lines::smaller(hits@.len() as int, limit as int),
            valid(hits@, total as int, k as int),
            separated(w@, total as int),
            k == 0 <==> w@.len() == 0,
            k > 0 ==> w@.last().0 <= if hits@[k - 1] <= before { 0int }
                else { hits@[k - 1] - before },
            k > 0 ==> w@.last().1 == crate::lines::smaller(total as int, hits@[k - 1] + after + 1),
            forall|i: int| #[trigger] emitted(w@, i) <==>
                (0 <= i < total && nearby(hits@, k as int, before as int, after as int, i)),
        decreases n - k,
    {
        let hit = hits[k];
        if hit >= total || (k > 0 && hit <= hits[k-1]) {
            assert(!valid(hits@, total as int, n as int));
            return None;
        }
        let (lo,hi) = crate::lines::around(total, hit, before, after);
        let ghost prev = w@;
        let len = w.len();
        if len > 0 && lo <= w[len - 1].1 {
            let start = w[len - 1].0;
            w.set(len - 1, (start, hi));
        } else {
            w.push((lo,hi));
        }
        proof {
            append_interval(prev, w@, lo, hi, total as int);
            assert forall|i: int| #[trigger] emitted(w@, i) <==>
                (0 <= i < total && nearby(hits@, k + 1, before as int, after as int, i)) by {
                if nearby(hits@, k + 1, before as int, after as int, i) {
                    let j = choose|j: int| 0 <= j < k + 1 && #[trigger] hits@[j] - before <= i <= hits@[j] + after;
                    if j != k { assert(nearby(hits@, k as int, before as int, after as int, i)); }
                    else { assert(0 <= i < total ==> crate::lines::contains(lo as int, hi as int, i)); }
                }
                if emitted(prev, i) {
                    let j = choose|j: int| 0 <= j < k && #[trigger] hits@[j] - before <= i <= hits@[j] + after;
                    assert(nearby(hits@, k + 1, before as int, after as int, i));
                }
                if lo <= i < hi {
                    assert(crate::lines::contains(lo as int, hi as int, i));
                    assert(nearby(hits@, k + 1, before as int, after as int, i));
                }
            }
        }
        k += 1;
    }
    Some(w)
}

/// Byte intervals [lo, left) and [right, hi) for one regex match. Leave
/// the hit intact and centre it, shifting inwards near either edge. For a
/// hit wider than the entire budget, show its two ends and mark the gap.
/// The caller rounds cuts to UTF-8 boundaries before rendering.
pub fn excerpt(total: usize, start: usize, end: usize, width: usize)
    -> (out: Option<(usize, usize, usize, usize)>)
    ensures
        out.is_some() <==> start <= end <= total,
        match out {
            None => true,
            Some((lo, left, right, hi)) => {
                &&& lo <= left <= right <= hi <= total
                &&& lo <= start <= end <= hi
                &&& left - lo + hi - right == crate::lines::smaller(width as int, total as int)
                &&& end - start <= width ==> left == right == hi
                &&& end - start <= width ==> lo == 0 || hi == total ||
                    start - lo == (width - (end - start)) / 2
                &&& end - start > width ==> lo == start && hi == end && left < right
                    && left - lo == width / 2
            },
        },
{
    if start > end || end > total { return None; }
    if total <= width { return Some((0, total, total, total)); }
    let len = end - start;
    if len > width {
        let half = width / 2;
        return Some((start, start + half, end - (width - half), end));
    }
    let padding = (width - len) / 2;
    let lo = crate::lines::head(start.saturating_sub(padding), total - width);
    let hi = lo + width;
    Some((lo, hi, hi, hi))
}

/// A negative answer requires both full scan coverage and a final page.
pub fn complete(has_more: bool, stopped: bool, skipped: usize) -> (yes: bool)
    ensures yes <==> !has_more && !stopped && skipped == 0,
{
    !has_more && !stopped && skipped == 0
}

} // verus!
