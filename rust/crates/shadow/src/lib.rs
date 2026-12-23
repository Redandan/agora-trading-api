//! Shadow mode: for every closed bar Java has stored, work out what Rust would have
//! written, keep it in a local file, and compare that file with what Java wrote. Only
//! `SELECT`s are issued, on a read-only session.

pub mod compare;
pub mod config;
pub mod record;
pub mod run;
