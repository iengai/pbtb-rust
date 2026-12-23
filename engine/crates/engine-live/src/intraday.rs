//! The intraday bars an account keeps, rebuilt from 1m candles when some are
//! missing: after a start, or minutes that were never walked.

use std::collections::{BTreeMap, BTreeSet};

use engine_core::domain::account::Account;
use engine_core::domain::market::{Candle, MINUTE_MS, Ms};
use engine_core::domain::strategy::StrategyConfig;

/// The `watched` symbols that lack an intraday bar completed by `at`, with
/// the start of the 1m bars [`rebuild`] needs for them.
pub fn missing(
    cfg: &StrategyConfig,
    account: &Account,
    watched: BTreeSet<String>,
    at: Ms,
) -> Option<(Ms, BTreeSet<String>)> {
    let history = cfg.intraday_history()?;
    let missing: BTreeSet<String> = watched
        .into_iter()
        .filter(|s| !account.has_history(s, at, &history))
        .collect();
    let from = (at.div_euclid(history.width) - history.bars() as Ms) * history.width;
    (!missing.is_empty()).then_some((from, missing))
}

/// Rebuilds the intraday bars of each symbol from its 1m bars.
pub fn rebuild(cfg: &StrategyConfig, account: &mut Account, bars: &BTreeMap<String, Vec<Candle>>) {
    let Some(history) = cfg.intraday_history() else {
        return;
    };
    for (symbol, bars) in bars {
        account.forget_bars(symbol);
        for b in bars {
            account.observe_bar(symbol, b.ts + MINUTE_MS, b.high, b.close, &history);
        }
    }
}
