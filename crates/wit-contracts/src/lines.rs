//! Public line numbers are one-based and inclusive. Returned windows are
//! zero-based and half-open, so they can be applied directly to Rust slices.
use vstd::prelude::*;

verus! {

pub open spec fn smaller(a: int, b: int) -> int {
    if a <= b { a } else { b }
}

pub open spec fn contains(lo: int, hi: int, i: int) -> bool {
    lo <= i < hi
}

/// head -n N selects exactly the first N source lines, or all if shorter.
pub fn head(total: usize, n: usize) -> (end: usize)
    ensures
        end <= total,
        end as int == smaller(total as int, n as int),
        forall|i: int| 0 <= i < total ==>
            (#[trigger] contains(0, end as int, i) <==> i + 1 <= n),
{
    if n < total { n } else { total }
}

/// tail -n N selects exactly the lines with fewer than N successors.
/// A one-based start replaces the count. Like tail -n +0, zero means all.
pub fn tail(total: usize, n: usize, from: Option<usize>) -> (start: usize)
    ensures
        start <= total,
        start == match from {
            Some(first) => if first == 0 { 0int } else { smaller(total as int, first - 1) },
            None => total - smaller(total as int, n as int),
        },
        forall|i: int| 0 <= i < total ==>
            (#[trigger] contains(start as int, total as int, i) <==>
                match from {
                    Some(first) => first <= i + 1,
                    None => total - i <= n,
                }),
{
    match from {
        Some(first) => if first == 0 { 0 } else if first > total { total } else { first - 1 },
        None => total.saturating_sub(n),
    }
}

/// cat --lines, cat --ranges and wit_read. Invalid addresses are rejected.
/// The flag decides whether the empty interval just past EOF is permissible.
pub fn range(total: usize, first: usize, last: usize, allow_eof: bool)
    -> (r: Option<(usize, usize)>)
    ensures
        r.is_some() <==> (0 < first <= last && first <= total + if allow_eof { 1int } else { 0int }),
        match r {
            None => true,
            Some((lo, hi)) => {
                &&& lo + 1 == first
                &&& lo <= hi <= total
                &&& hi as int == smaller(total as int, last as int)
                &&& forall|i: int| 0 <= i < total ==>
                    (#[trigger] contains(lo as int, hi as int, i) <==> first <= i + 1 <= last)
            },
        },
{
    if first == 0 || first > last { return None; }
    let start = first - 1;
    if start > total || (!allow_eof && start == total) { return None; }
    Some((start, head(total, last)))
}

/// A bounded interval beginning at start. The result is its exclusive end.
/// Subtract first so even usize::MAX as a length cannot wrap the address.
pub fn advance(start: usize, count: usize, bound: usize) -> (end: usize)
    ensures
        end as int == smaller(start + count, bound as int),
        end <= bound,
        start <= bound ==> start <= end,
{
    if start >= bound || count >= bound - start { bound } else { start + count }
}

/// Read context includes the match, clipped at both ends of the file.
pub fn around(total: usize, index: usize, before: usize, after: usize)
    -> (window: (usize, usize))
    ensures
        window.0 <= window.1 <= total,
        index >= total ==> window == (total, total),
        index < total ==> window.0 <= index < window.1,
        index < total ==> window.0 == if index <= before { 0int } else { index - before },
        index < total ==> window.1 == smaller(total as int, index + after + 1),
        forall|i: int| 0 <= i < total ==>
            (#[trigger] contains(window.0 as int, window.1 as int, i)
                <==> index < total && index - before <= i <= index + after),
{
    if index >= total { return (total, total); }
    let lo = index.saturating_sub(before);
    (lo, advance(index + 1, after, total))
}

/// A source line ends after LF, or after the final non-LF byte. There is no
/// extra empty line after a trailing LF. Offset zero is the initial sentinel.
pub open spec fn boundary(bytes: Seq<u8>, p: int) -> bool {
    p == 0 || (0 < p <= bytes.len() && (p == bytes.len() || bytes[p - 1] == 10))
}

pub open spec fn indexed(bytes: Seq<u8>, offsets: Seq<usize>, through: int) -> bool {
    &&& offsets.len() > 0 && offsets[0] == 0
    &&& forall|j: int| 0 <= j < offsets.len() ==>
        (0 <= #[trigger] offsets[j] <= through && boundary(bytes, offsets[j] as int))
    &&& forall|j: int, k: int| 0 <= j < k < offsets.len() ==> offsets[j] < offsets[k]
    &&& forall|p: usize| p <= through && boundary(bytes, p as int)
        ==> #[trigger] offsets.contains(p)
}

pub fn offsets(bytes: &[u8]) -> (out: Vec<usize>)
    ensures
        indexed(bytes@, out@, bytes@.len() as int),
        out@.last() == bytes.len(),
{
    let mut out = Vec::new();
    out.push(0);
    let mut i = 0usize;
    while i < bytes.len()
        invariant
            i <= bytes.len(),
            indexed(bytes@, out@, i as int),
        decreases bytes.len() - i,
    {
        let end = i + 1;
        if bytes[i] == 10 || end == bytes.len() {
            let ghost prev = out@;
            out.push(end);
            assert forall|p: usize| p <= end && boundary(bytes@, p as int)
                implies #[trigger] out@.contains(p) by {
                if p < end {
                    assert(prev.contains(p));
                    let k = choose|k: int| 0 <= k < prev.len() && prev[k] == p;
                    assert(out@[k] == p);
                } else {
                    assert(out@[prev.len() as int] == p);
                }
            }
        }
        i = end;
    }
    proof {
        assert(out@.contains(bytes.len()));
        let k = choose|k: int| 0 <= k < out@.len() && out@[k] == bytes.len();
        let last = out@.len() - 1;
        if k < last {
            assert(out@[k] < out@[last]);
            assert(out@[last] <= bytes.len());
        }
        assert(k == last);
    }
    out
}


pub open spec fn line_feeds(bytes: Seq<u8>, n: int) -> int
    decreases n,
{
    if n <= 0 || n > bytes.len() { 0 }
    else { line_feeds(bytes, n - 1) + if bytes[n - 1] == 10 { 1int } else { 0int } }
}

/// A network chunk may end inside a code point, a CRLF, or a line.
/// Only LF spends a line. Return the exact prefix through the last
/// requested LF, or the entire chunk and the remaining line count.
pub fn chunk(bytes: &[u8], needed: usize) -> (r: (usize, usize))
    ensures
        r.0 <= bytes.len(), r.1 <= needed,
        (r.0 == 0 && needed == 0) || needed > 0,
        line_feeds(bytes@, r.0 as int) == needed - r.1,
        r.1 > 0 ==> r.0 == bytes.len(),
        r.1 == 0 && needed > 0 ==> r.0 > 0 && bytes@[r.0 - 1] == 10,
{
    let mut n = 0usize;
    let mut left = needed;
    while n < bytes.len() && left > 0
        invariant
            n <= bytes.len(), left <= needed,
            needed == 0 ==> n == 0,
            line_feeds(bytes@, n as int) == needed - left,
            left == 0 && needed > 0 ==> n > 0 && bytes@[n - 1] == 10,
        decreases bytes.len() - n,
    {
        if bytes[n] == b'\n' { left -= 1; }
        n += 1;
    }
    (n, left)
}

/// The returned pair is the zero-based part of an inclusive read visible on
/// this page. No earlier record is repeated and there is no gap before it.
pub fn read_page(total: usize, first: usize, last: usize, offset: usize, limit: usize)
    -> (r: Option<(usize, usize)>)
    ensures
        r.is_some() <==> 0 < first <= last && first <= total + 1,
        match r {
            None => true,
            Some((lo, hi)) => {
                &&& lo <= hi <= total
                &&& hi - lo <= limit
                &&& lo == smaller(first - 1 + offset, smaller(last as int, total as int))
                &&& hi == smaller(first - 1 + offset + limit, smaller(last as int, total as int))
                &&& forall|i: int| 0 <= i < total ==>
                    (#[trigger] contains(lo as int, hi as int, i) <==>
                    first + offset <= i + 1 <= last && i + 1 < first + offset + limit)
            },
        },
{
    match range(total, first, last, true) {
        None => None,
        Some((start, stop)) => {
            let lo = advance(start, offset, stop);
            Some((lo, advance(lo, limit, stop)))
        }
    }
}

/// A batch is all-or-nothing. Successful charges consume exactly the
/// requested source lines including repeats. No partial excerpt is admitted.
pub fn charge(remaining: usize, start: usize, stop: usize) -> (left: Option<usize>)
    ensures
        left.is_some() <==> start <= stop && stop - start <= remaining,
        match left {
            Some(n) => n <= remaining && n + (stop - start) == remaining,
            None => true,
        },
{
    if stop < start || stop - start > remaining { None }
    else { Some(remaining - (stop - start)) }
}

/// Squeeze only adjacent blanks. -b takes precedence over -n.
pub fn cat_action(blank: bool, previous_blank: bool, squeeze: bool, number: bool, nonblank: bool)
    -> (out: (bool, bool))
    ensures
        out.0 <==> !(squeeze && blank && previous_blank),
        out.1 <==> out.0 && ((nonblank && !blank) || (!nonblank && number)),
{
    if blank && previous_blank && squeeze { (false, false) }
    else if nonblank { (true, !blank) }
    else { (true, number) }
}

pub struct Preview {
    pub start: usize,
    pub stop: usize,
    pub skipped: usize,
}

/// The actual byte slice printed by head/tail has whole-line endpoints and
/// exactly the requested members. skipped is the offset for source numbering.
pub fn preview(bytes: &[u8], last: bool, n: usize, from: Option<usize>) -> (p: Preview)
    ensures
        p.start <= p.stop <= bytes.len(),
        boundary(bytes@, p.start as int) && boundary(bytes@, p.stop as int),
        exists|idx: Seq<usize>| {
            &&& #[trigger] indexed(bytes@, idx, bytes@.len() as int)
            &&& p.skipped < idx.len()
            &&& p.start == idx[p.skipped as int]
            &&& forall|i: int| 0 <= i < idx.len() - 1 ==>
                (#[trigger] contains(p.start as int, p.stop as int, idx[i] as int)
                    <==> if !last { i + 1 <= n } else {
                        match from {
                            None => idx.len() - 1 - i <= n,
                            Some(first) => first <= i + 1,
                        }
                    })
        },
{
    let idx = offsets(bytes);
    let total = idx.len() - 1;
    let lo = if last { tail(total, n, from) } else { 0 };
    let hi = if last { total } else { head(total, n) };
    let start = idx[lo];
    let stop = idx[hi];
    proof {
        if lo < hi { assert(idx@[lo as int] < idx@[hi as int]); }
        assert forall|i: int| 0 <= i < idx@.len() - 1 implies
            (#[trigger] contains(start as int, stop as int, idx@[i] as int)
                <==> if !last { i + 1 <= n } else {
                    match from {
                        None => idx@.len() - 1 - i <= n,
                        Some(first) => first <= i + 1,
                    }
                }) by {
            assert(contains(lo as int, hi as int, i) <==>
                contains(start as int, stop as int, idx@[i] as int));
        }
    }
    Preview { start, stop, skipped: lo }
}

/// A cat limit selects a prefix of the requested lines. Zero is uncapped.
/// The second endpoint is the end of the original request, for continuation.
pub fn excerpt(total: usize, first: usize, last: usize, limit: usize)
    -> (r: Option<(usize,usize,usize)>)
    ensures
        r.is_some() <==> 0 < first <= last && (first <= total || (first == 1 && total == 0)),
        match r {
            None => true,
            Some((lo,hi,end)) => {
                &&& lo + 1 == first
                &&& lo <= hi <= end <= total
                &&& end == smaller(total as int, last as int)
                &&& (hi < end) <==> (limit > 0 && end - lo > limit)
                &&& forall|i: int| 0 <= i < total ==>
                    (#[trigger] contains(lo as int, hi as int, i) <==>
                        (first <= i + 1 <= last && (limit == 0 || i + 1 < first + limit)))
            }
        },
{
    match range(total, first, last, total == 0) {
        None => None,
        Some((lo,end)) => {
            let hi = if limit == 0 { end } else { advance(lo, limit, end) };
            Some((lo, hi, end))
        }
    }
}

pub open spec fn valid_request(total: int, req: (usize,usize)) -> bool {
    1 <= req.0 <= req.1 && req.0 <= total
}

pub open spec fn cost(total: int, req: Seq<(usize,usize)>, len: int) -> int
    decreases len,
{
    if len <= 0 || len > req.len() { 0 }
    else { cost(total, req, len - 1) + smaller(total, req[len - 1].1 as int) - req[len - 1].0 + 1 }
}

pub open spec fn fits(total: int, req: Seq<(usize,usize)>, limit: int, len: int) -> bool {
    forall|i: int| 0 <= i < len ==> valid_request(total, #[trigger] req[i])
            && cost(total, req, i + 1) <= limit
}

pub enum BatchError { Address(usize), Limit }

/// Every operand gets its own clipped interval at the same index. Repeated
/// operands count repeatedly. Failure never returns a partial result.
pub fn batch(total: usize, requests: &[(usize,usize)], limit: usize)
    -> (result: Result<(Vec<(usize,usize)>,usize),BatchError>)
    ensures
        result.is_ok() <==> fits(total as int, requests@, limit as int, requests@.len() as int),
        match result {
            Ok((intervals,left)) => {
                &&& intervals@.len() == requests@.len()
                &&& left <= limit
                &&& limit - left == cost(total as int, requests@, requests@.len() as int)
                &&& forall|i: int| 0 <= i < requests@.len() ==> {
                    let interval = #[trigger] intervals@[i];
                    &&& interval.0 + 1 == requests@[i].0
                    &&& interval.0 < interval.1 <= total
                    &&& interval.1 == smaller(total as int, requests@[i].1 as int)
                }
            },
            Err(BatchError::Address(i)) => i < requests.len() && !valid_request(total as int, requests@[i as int]),
            Err(BatchError::Limit) => exists|i: int| 0 < i <= requests@.len()
                && #[trigger] cost(total as int, requests@, i) > limit,
        },
{
    let mut intervals = Vec::new();
    let mut left = limit;
    let mut i = 0usize;
    while i < requests.len()
        invariant
            i <= requests.len(), intervals@.len() == i,
            left <= limit,
            limit - left == cost(total as int, requests@, i as int),
            fits(total as int, requests@, limit as int, i as int),
            forall|j: int| 0 <= j < i ==> {
                let interval: (usize,usize) = #[trigger] intervals@[j];
                &&& interval.0 + 1 == requests@[j].0
                &&& interval.0 < interval.1 <= total
                &&& interval.1 == smaller(total as int, requests@[j].1 as int)
            },
        decreases requests.len() - i,
    {
        let (first,last) = requests[i];
        let (lo,hi) = match range(total, first, last, false) {
            Some(pair) => pair,
            None => {
                assert(!fits(total as int, requests@, limit as int, requests@.len() as int));
                return Err(BatchError::Address(i));
            }
        };
        proof {
            reveal_with_fuel(cost, 2);
            assert(cost(total as int, requests@, i + 1) == limit - left + hi - lo);
        }
        left = match charge(left, lo, hi) {
            Some(n) => n,
            None => {
                assert(cost(total as int, requests@, i + 1) > limit);
                assert(!fits(total as int, requests@, limit as int, requests@.len() as int));
                return Err(BatchError::Limit);
            }
        };
        intervals.push((lo,hi));
        i += 1;
    }
    Ok((intervals,left))
}

} // verus!
