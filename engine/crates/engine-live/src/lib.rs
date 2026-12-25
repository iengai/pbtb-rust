//! The pbtb engine's runner: the `pbtb1` engine line's container on the
//! pbtb-rust platform, trading a paper account or a real Bybit one.
//!
//! - `envelope`: the platform's config envelope and API-key file.
//! - `bybit`: Bybit public market data.
//! - `paper`: the simulated account and the trader over it.
//! - `live`: the trader over a real account.
//! - `spike_desk`: `entry.spike`'s signals, for both.
//! - `intraday`: the intraday bars both keep, rebuilt when missing.
//! - `store`: the account and fill log between tasks.
//! - `memory`: the process's resident memory, for the heartbeat.

pub mod bybit;
pub mod envelope;
pub mod intraday;
pub mod live;
pub mod memory;
pub mod paper;
pub mod spike_desk;
pub mod store;
