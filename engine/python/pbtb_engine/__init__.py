"""Python side of the pbtb trading engine: data loading, backtest runs, reports.

Decisions and simulation run in Rust (module ``pbtb_engine_rs``); this package
prepares data, calls it and turns the JSON report into DataFrames.
"""

from .backtest import BacktestResult, run_backtest
from .data import (
    HourlySource,
    LayeredSource,
    MinuteSource,
    MinuteToHourly,
    NpyDirSource,
    PassivbotCache,
    resample_hourly,
)
from .fetch import bybit_hourly, fill_missing

__all__ = [
    "BacktestResult",
    "HourlySource",
    "LayeredSource",
    "MinuteSource",
    "MinuteToHourly",
    "NpyDirSource",
    "PassivbotCache",
    "bybit_hourly",
    "fill_missing",
    "resample_hourly",
    "run_backtest",
]
