//! Address selection and input consumption for the sed interpreter.
//! Regex matching and replacement expansion are supplied by the Rust adapter.
use vstd::prelude::*;

verus! {

pub enum End {
    Single,
    Number(usize),
    Last,
    Pattern(bool),
}

pub enum Start {
    Number(usize),
    Test(bool),
}

pub enum RangeState {
    Waiting,
    Active(usize),
    Finished,
}

/// n and N can advance past the opening or closing address between visits
/// to a command. A numeric range still covers the lines between its bounds.
/// A descending numeric range covers only the opening line.
pub open spec fn inside(state: RangeState, start: Start, end: End, line: usize) -> bool {
    let past = match end { End::Number(n) => line > n, _ => false };
    if !(end is Single) && state is Active { !past }
    else {
        match start {
            Start::Number(n) => if end is Single { line == n }
                else { state is Waiting && (line == n || (line > n && !past)) },
            Start::Test(matches) => matches,
        }
    }
}

pub open spec fn closed(state: RangeState, end: End, line: usize, last: bool) -> bool {
    match end {
        End::Single => true,
        End::Number(target) => target <= line,
        End::Last => last,
        End::Pattern(matches) => match state {
            RangeState::Active(first) => matches && first < line,
            _ => false,
        }
    }
}

pub struct Selection {
    pub apply: bool,
    pub emit_change: bool,
}

/// The opening and closing lines are included. The second regex is
/// considered only on a later line. Negation cannot change range state.
pub fn select(state: &mut RangeState, start: Start, end: End, line: usize, last: bool, negate: bool)
    -> (s: Selection)
    ensures
        s.apply <==> (inside(*old(state), start, end, line) != negate),
        (*final(state) is Waiting) <==> (*old(state) is Waiting) && !inside(*old(state), start, end, line),
        (*final(state) is Active) <==> inside(*old(state), start, end, line) && !closed(*old(state), end, line, last),
        match *final(state) {
            RangeState::Active(first) => first == match *old(state) {
                RangeState::Active(previous) => previous,
                _ => line,
            },
            _ => true,
        },
        s.emit_change <==> s.apply && (negate || closed(*old(state), end, line, last)),
{
    let expired = matches!(end, End::Number(n) if line > n);
    let active = matches!(*state, RangeState::Active(_)) && !matches!(end, End::Single);
    let picked = if active { !expired } else {
        match start {
            Start::Number(n) if matches!(end, End::Single) => line == n,
            Start::Number(n) => matches!(*state, RangeState::Waiting)
                && line >= n && (!expired || n == line),
            Start::Test(matches) => matches,
        }
    };
    let done = match end {
        End::Single => true,
        End::Number(n) => line >= n,
        End::Last => last,
        End::Pattern(matches) => matches &&
            matches!(*state, RangeState::Active(first) if line > first),
    };
    if picked && !done {
        if !active { *state = RangeState::Active(line); }
    } else if picked || !matches!(*state, RangeState::Waiting) {
        *state = RangeState::Finished;
    }
    let apply = if negate { !picked } else { picked };
    Selection { apply, emit_change: apply && !matches!(*state, RangeState::Active(_)) }
}

/// s/// replaces the first occurrence, s///n the nth, and s///ng the
/// suffix beginning with n. Occurrence zero is never a match.
pub fn replace(index: usize, occurrence: Option<usize>, global: bool) -> (apply: bool)
    ensures
        apply <==> index > 0 && match occurrence {
            None => global || index == 1,
            Some(n) => n > 0 && (index == n || (global && index > n)),
        },
{
    let first = occurrence.unwrap_or(1);
    first > 0 && index >= first && (global || index == first)
}

pub struct Read {
    pub print: bool,
    pub source: Option<usize>,
    pub resume: usize,
}

/// n replaces the pattern, N appends. Both consume exactly one available
/// line and resume at the next instruction. Neither restarts the script.
/// At EOF a non-quiet invocation prints the current pattern once and exits.
pub fn read(consumed: usize, total: usize, pc: usize, instructions: usize, append: bool, quiet: bool)
    -> (r: Read)
    ensures
        r.print <==> !quiet && (!append || consumed >= total),
        r.source.is_some() <==> consumed < total,
        r.source.is_some() ==> r.source.unwrap() == consumed && r.source.unwrap() < total,
        r.resume <= instructions,
        consumed < total && pc < instructions ==> r.resume == pc + 1,
        consumed >= total || pc >= instructions ==> r.resume == instructions,
{
    let eof = consumed >= total;
    Read {
        print: !quiet && (eof || !append),
        source: if eof { None } else { Some(consumed) },
        resume: if eof || pc >= instructions { instructions } else { pc + 1 },
    }
}

} // verus!
