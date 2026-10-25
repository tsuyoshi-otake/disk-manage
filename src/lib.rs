//! partmove core: everything that does not touch Win32, so it can be tested against an
//! in-memory disk (tests/pbt.rs) and mutation-tested.

pub mod bitlocker;
pub mod clone;
pub mod engine;
pub mod gpt;
pub mod guid;
pub mod support;
pub mod layout;
/// destination identity + typed confirmation before `--apply` writes, and the run log
pub mod confirm;
pub mod runlog;
/// the `--json` machine interface used by the GUI (docs/json-protocol.md)
pub mod json;
