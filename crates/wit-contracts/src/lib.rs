//! Executable semantics for Wit. The ordinary Rust build erases specifications
//! and proofs. Verus checks these same function bodies.
pub mod ast;
pub mod cache;
pub mod lines;
pub mod mcp;
pub mod navigation;
pub mod paths;
pub mod refs;
pub mod rg;
pub mod search;
pub mod sed;
pub mod skill;
