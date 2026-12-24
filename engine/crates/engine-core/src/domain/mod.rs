//! Domain: the engine's vocabulary and rules, with no I/O and no knowledge
//! of where data comes from or where orders go.
//!
//! - `market`: candles, instruments, sides.
//! - `features`: streaming indicators behind the `Indicator` trait.
//! - `strategy`: the config schema (universe, score, entry, ladder, exit, risk).
//! - `account`: positions and how fills change them.
//! - `order`: orders and the `Plan` a decision returns.
//! - `spike`: the whole-market watch behind `entry.spike`.

pub mod account;
pub mod features;
pub mod market;
pub mod order;
pub mod signals;
pub mod spike;
pub mod strategy;
