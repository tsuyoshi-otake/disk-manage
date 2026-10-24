//! partmove core: everything that does not touch Win32, so it can be tested against an
//! in-memory disk (tests/pbt.rs) and mutation-tested.

pub mod clone;
pub mod engine;
pub mod gpt;
pub mod guid;
/// destination identity + typed confirmation before `--apply` writes, and the run log
pub mod confirm;
pub mod runlog;
