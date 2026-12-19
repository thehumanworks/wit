//! GitHub caps repository search at 1,000 results and pages of 100.
//! Page progress and incomplete-results reporting are shared by both transports.
use vstd::prelude::*;

verus! {

pub open spec fn join(left: Seq<char>, right: Seq<char>) -> Seq<char> {
    if left.len() == 0 { right } else if right.len() == 0 { left }
    else { left.push(' ') + right }
}

/// Inputs have already been trimmed and multi-word terms quoted. Preserve
/// all supplied qualifiers and raw search syntax, separated by one space.
pub fn query(pattern: &str, language: &str, raw: &str) -> (q: Option<String>)
    ensures
        q.is_some() <==> pattern@.len() > 0 || language@.len() > 0 || raw@.len() > 0,
        match q {
            None => true,
            Some(value) => {
                let by_name = if pattern@.len() > 0 { pattern@ + " in:name"@ } else { Seq::empty() };
                let by_lang = if language@.len() > 0 { "language:"@ + language@ } else { Seq::empty() };
                value@ == join(join(by_name, by_lang), raw@)
            }
        },
{
    let mut text = String::new();
    if !pattern.is_empty() {
        text.push_str(pattern);
        text.push_str(" in:name");
    }
    if !language.is_empty() {
        if !text.is_empty() { text.push(' '); }
        text.push_str("language:");
        text.push_str(language);
    }
    if !raw.is_empty() {
        if !text.is_empty() { text.push(' '); }
        text.push_str(raw);
    }
    if text.is_empty() { None } else { Some(text) }
}

pub const MAX_REPOS: usize = 1000;

pub struct Plan {
    pub limit: usize,
    pub per_page: u8,
    pub pages: usize,
}

pub fn plan(requested: usize) -> (result: Option<Plan>)
    ensures
        result.is_some() <==> requested > 0,
        match result {
            None => true,
            Some(p) => {
                &&& p.limit == crate::lines::smaller(requested as int, 1000)
                &&& 1 <= p.per_page <= 100
                &&& p.per_page == crate::lines::smaller(p.limit as int, 100)
                &&& 1 <= p.pages <= 10
                &&& (p.pages - 1) * p.per_page < p.limit <= p.pages * p.per_page
            },
        },
{
    if requested == 0 { return None; }
    let limit = crate::lines::head(requested, MAX_REPOS);
    if limit <= 100 {
        return Some(Plan { limit, per_page: limit as u8, pages: 1 });
    }
    let pages = (limit - 1) / 100 + 1;
    assert((pages - 1) * 100 < limit <= pages * 100);
    Some(Plan { limit, per_page: 100, pages })
}

pub struct Page {
    pub take: usize,
    pub more: bool,
    pub incomplete: bool,
}

/// Keep the longest permitted prefix in API order. A continuation must
/// make progress and respect the page cap, even for a repeated next link.
/// An early end cannot be reported as complete when more items were promised.
pub fn page(limit: usize, kept: usize, received: usize, promised: u64,
            next: bool, was_incomplete: bool, incomplete: bool)
    -> (step: Page)
    ensures
        step.take <= received,
        kept <= limit ==> kept + step.take == crate::lines::smaller(limit as int, kept + received),
        kept >= limit ==> step.take == 0,
        step.more <==> (received > 0 && next && kept + step.take < limit && kept + step.take < promised),
        step.more ==> step.take > 0,
        step.incomplete <==> (was_incomplete || incomplete ||
            (!step.more && kept + step.take < limit && kept + step.take < promised)),
{
    let capacity = limit.saturating_sub(kept);
    let take = crate::lines::head(received, capacity);
    let missing = kept + take < limit && ((kept + take) as u128) < promised as u128;
    let more = missing && next && take > 0;
    Page { take, more, incomplete: was_incomplete || incomplete || (missing && !more) }
}

/// The separate wits CLI only has a compact mode when printing snippets.
pub fn snippet_mode(enabled: bool, compact: bool) -> (mode: Option<bool>)
    ensures
        mode.is_none() <==> compact && !enabled,
        mode.is_some() ==> mode.unwrap() == (enabled && compact),
{
    if compact && !enabled { None } else { Some(compact) }
}

/// A visible break marks at least one omitted source line. In particular,
/// the first line never has a break and the predecessor cannot overflow.
pub fn gap(previous: Option<u32>, line: u32) -> (jump: bool)
    ensures jump <==> previous.is_some() && previous.unwrap() + 1 < line,
{
    match previous {
        None => false,
        Some(n) => line.saturating_sub(n) > 1,
    }
}

pub fn show_line(compact: bool, jump: bool, matched: bool) -> (show: bool)
    ensures
        compact ==> (show <==> !jump && matched),
        !compact ==> show,
{
    !compact || (!jump && matched)
}

} // verus!
