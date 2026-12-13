//! Strategy core of the pbtb trading engine. No I/O: no network, files or
//! clock. Layers (`usecase` and `ports` each depend on `domain` only):
//!
//! - `domain`: types and rules (market, indicators, strategy config,
//!   account, orders).
//! - `usecase`: the decision step.
//! - `ports`: the interfaces that outer crates implement (`MarketData`,
//!   `Broker`, `HourlySource`, `MinuteSource`). Implementations live in
//!   `engine-data`, `engine-backtest` and the live crates, never here.

pub mod domain;
pub mod ports;
pub mod usecase;
