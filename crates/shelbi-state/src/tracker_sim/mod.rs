//! Stateful stand-ins for the trackers, for tests here and in consumer crates
//! (enable `shelbi-state`'s `test-support` feature): a Linear team
//! ([`linear::Sim`]) and a GitHub repository ([`github::GhWorld`]), each
//! answering a real store's requests from an in-memory table that its writes
//! change.

pub mod github;
pub mod linear;
