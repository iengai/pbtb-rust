//! Python module `pbtb_engine_rs`: the backtester and config validation.
//!
//! Bars cross the boundary as raw little-endian f64 rows of
//! `[ts, open, high, low, close, turnover]` (numpy `tobytes()`), configs and
//! reports as JSON, so neither side depends on the other's types.

use std::collections::BTreeMap;

use engine_backtest::{BacktestData, SimParams, decode_bars, run};
use engine_core::market::Instrument;
use engine_core::strategy::StrategyConfig;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

fn bad(e: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(e.to_string())
}

/// Checks a strategy config; raises ValueError with the reason when invalid.
#[pyfunction]
fn validate_config(config_json: &str) -> PyResult<()> {
    StrategyConfig::from_json(config_json)
        .map(|_| ())
        .map_err(bad)
}

/// Runs a backtest and returns the report as JSON.
///
/// `instruments_json`: `[{"symbol": ..., "listed_ms": ...}, ...]`;
/// `bars`: `{symbol: bytes}` with rows sorted by ts.
#[pyfunction]
fn run_backtest(
    py: Python<'_>,
    config_json: &str,
    params_json: &str,
    instruments_json: &str,
    bars: &Bound<'_, PyDict>,
) -> PyResult<String> {
    let cfg = StrategyConfig::from_json(config_json).map_err(bad)?;
    let params: SimParams = serde_json::from_str(params_json).map_err(bad)?;
    let instruments: Vec<Instrument> = serde_json::from_str(instruments_json).map_err(bad)?;
    let mut map = BTreeMap::new();
    for (k, v) in bars.iter() {
        let symbol: String = k.extract()?;
        let raw = v
            .cast::<PyBytes>()
            .map_err(|_| bad(format!("bars[{symbol}] must be bytes")))?;
        let candles =
            decode_bars(raw.as_bytes()).map_err(|e| bad(format!("bars[{symbol}]: {e}")))?;
        map.insert(symbol, candles);
    }
    let data = BacktestData {
        instruments,
        bars: map,
    };
    let report = py.detach(|| run(&cfg, &data, &params)).map_err(bad)?;
    serde_json::to_string(&report).map_err(bad)
}

#[pymodule]
fn pbtb_engine_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(run_backtest, m)?)?;
    m.add_function(wrap_pyfunction!(validate_config, m)?)?;
    m.add("CONFIG_VERSION", engine_core::strategy::CONFIG_VERSION)?;
    Ok(())
}
