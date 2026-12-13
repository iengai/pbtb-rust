//! Use cases: the steps the engine performs, built only on `domain`.
//!
//! - `decide`: state in, `Plan` out. Pure and deterministic.
//! - `matching`: which resting orders fill in one candle, at what price.

pub mod decide;
pub mod matching;
