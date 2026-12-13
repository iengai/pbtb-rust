"""Python side of the pbtb trading engine: data loading, backtest runs, reports.

Decisions and simulation run in Rust (module ``pbtb_engine_rs``); this package
prepares data, calls it and turns the JSON report into DataFrames.
"""

from .backtest import BacktestResult, run_backtest
from .data import HourlySource, NpyDirSource

__all__ = ["BacktestResult", "HourlySource", "NpyDirSource", "run_backtest"]
