//! The pbtb engine's paper runner: the `pbtb1` engine line's container on
//! the pbtb-rust platform.
//!
//! - `envelope`: the platform's config envelope and API-key file.
//! - `bybit`: Bybit public market data.
//! - `store`: the paper account and fill log between tasks.

pub mod bybit;
pub mod envelope;
pub mod paper;
pub mod store;
