//! Use cases: the steps the engine performs, built only on `domain`.
//!
//! - `decide`: state in, `Plan` out. Pure and deterministic.
//! - `matching`: which resting orders fill in one candle, at what price.
//! - `overlap`: stage-by-stage trade overlap between two traders.
//! - `segments`: breakpoints where a trader's behaviour changes.

pub mod decide;
pub mod matching;
pub mod overlap;
pub mod segments;
