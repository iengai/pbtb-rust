//! Strategy core of the pbtb trading engine.
//!
//! Layers, each depending only on the ones above it in this list:
//! - `market`: data types.
//! - `features`: streaming indicators behind the `Indicator` trait.
//! - `strategy`: the config schema (universe, score, entry, ladder, exit, risk).
//! - `account`: positions and how fills change them.
//! - `decide`: the pure decision step.
//! - `ports`: the interfaces environments implement (`MarketData`, `Broker`).

pub mod account;
pub mod decide;
pub mod features;
pub mod market;
pub mod ports;
pub mod strategy;
