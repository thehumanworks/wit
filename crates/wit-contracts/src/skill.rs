//! Both skill commands use the same canonical payload. The destination
//! suffix is fixed regardless of the caller's installation root.
use vstd::prelude::*;

verus! {

pub open spec fn canonical(source: Seq<u8>) -> Seq<u8> {
    if source.len() == 0 || source.last() != 10 { source.push(10u8) } else { source }
}

pub fn load(mut source: Vec<u8>) -> (bytes: Vec<u8>)
    ensures
        bytes@ == canonical(source@),
        bytes@.len() > 0 && bytes@.last() == 10,
        source@.len() <= bytes@.len() <= source@.len() + 1,
{
    if source.is_empty() || source[source.len() - 1] != 10 {
        source.push(10);
    }
    source
}

pub fn install(source: Vec<u8>) -> (file: (&'static str, &'static str, Vec<u8>))
    ensures
        file.0 == "wit-skill",
        file.1 == "SKILL.md",
        file.2@ == canonical(source@),
{
    ("wit-skill", "SKILL.md", load(source))
}

} // verus!
