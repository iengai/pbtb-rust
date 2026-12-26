//! A paper bot's ledger, read from its simulated account instead of an
//! exchange: its fills reach no exchange, and its stored secret is the starting
//! balance rather than a credential.

use anyhow::{Context, Result, bail};

use pbtb_rust::domain::paperfill::{ClosedPaperAccount, PaperFill};

use crate::model::{self, EarlierAccount, LedgerEntry, ReturnSeries};

/// The starting balance a paper bot's secret is stored as.
pub fn starting_balance(secret: &str) -> Result<f64> {
    let balance: f64 = secret
        .trim()
        .parse()
        .context("a paper bot's secret is not a number")?;
    if !balance.is_finite() || balance <= 0.0 {
        bail!("a paper bot's starting balance must be positive");
    }
    Ok(balance)
}

/// One ledger entry per fill or funding settlement that moves cash: realized
/// PnL less the fee, or the funding received, walked forward from the starting
/// balance. None is a deposit, so none is a flow. A fill whose PnL the runtime did not record
/// counts its fee alone.
///
/// Each runtime keeps its own account from the same starting balance, so a
/// bot moved between runtimes has several; the curve is the current one's,
/// the account of the newest fill.
pub fn ledger(fills: &[PaperFill], starting_balance: f64) -> Vec<LedgerEntry> {
    let Some(current) = fills.iter().max_by_key(|f| f.ts_ms).map(|f| f.source) else {
        return Vec::new();
    };
    let mut cash = starting_balance;
    fills
        .iter()
        .filter(|f| f.source == current)
        .filter_map(|f| {
            let change = f.pnl.unwrap_or(0.0) - f.fee;
            if change == 0.0 {
                return None;
            }
            cash += change;
            Some(LedgerEntry {
                ts_ms: f.ts_ms,
                change,
                cash_balance: cash,
                flow: false,
            })
        })
        .collect()
}

/// The daily curve of one simulated account.
pub fn curve(fills: &[PaperFill], starting_balance: f64) -> ReturnSeries {
    let (days, _) = model::aggregate(&ledger(fills, starting_balance));
    model::compute_points(&days, starting_balance)
}

/// The curves of a bot's closed accounts; one that never traded has none.
pub fn earlier_accounts(closed: &[ClosedPaperAccount]) -> Vec<EarlierAccount> {
    closed
        .iter()
        .map(|a| EarlierAccount {
            points: curve(&a.fills, a.starting_balance).points,
        })
        .filter(|a| !a.points.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(ts_ms: i64, pnl: Option<f64>, fee: f64) -> PaperFill {
        from("pbtb1", ts_ms, pnl, fee)
    }

    fn from(source: &'static str, ts_ms: i64, pnl: Option<f64>, fee: f64) -> PaperFill {
        PaperFill {
            ts_ms,
            symbol: "X".into(),
            side: "buy".into(),
            position_side: "long".into(),
            qty: 1.0,
            price: 1.0,
            fee,
            pnl,
            funding_rate: None,
            reason: "entry".into(),
            maker: None,
            source,
        }
    }

    #[test]
    fn the_secret_is_the_starting_balance() {
        assert_eq!(starting_balance(" 300 ").unwrap(), 300.0);
        assert!(starting_balance("abc").is_err());
        assert!(starting_balance("0").is_err());
        assert!(starting_balance("NaN").is_err());
    }

    #[test]
    fn cash_walks_forward_by_pnl_net_of_fees() {
        let fills = [
            fill(1, Some(0.0), 0.5),
            fill(2, None, 0.0),
            fill(3, Some(10.0), 0.5),
            fill(4, Some(-4.0), 0.0),
        ];
        let got = ledger(&fills, 1000.0);
        let walked: Vec<(i64, f64, f64)> = got
            .iter()
            .map(|e| (e.ts_ms, e.change, e.cash_balance))
            .collect();
        assert_eq!(
            walked,
            vec![(1, -0.5, 999.5), (3, 9.5, 1009.0), (4, -4.0, 1005.0)]
        );
        assert!(got.iter().all(|e| !e.flow));
    }

    #[test]
    fn funding_moves_cash_once() {
        let funding = PaperFill {
            reason: "funding".into(),
            funding_rate: Some(-0.01),
            ..fill(2, Some(-3.0), 0.0)
        };
        let got = ledger(&[fill(1, Some(0.0), 0.5), funding], 100.0);
        assert_eq!(got.last().unwrap().cash_balance, 96.5);
        assert!(got.iter().all(|e| !e.flow));
    }

    #[test]
    fn only_the_newest_fill_s_account_counts() {
        let fills = [
            from("py", 1, Some(-900.0), 0.0),
            from("rs", 2, Some(10.0), 0.0),
        ];
        let got = ledger(&fills, 1000.0);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].cash_balance, 1010.0);
    }

    #[test]
    fn each_closed_account_is_measured_from_its_own_balance() {
        let closed = |starting_balance, fills| ClosedPaperAccount {
            started_ms: 1,
            starting_balance,
            fills,
        };
        let got = earlier_accounts(&[
            closed(100.0, vec![fill(1, Some(10.0), 0.0)]),
            closed(200.0, vec![]),
            closed(200.0, vec![fill(1, Some(10.0), 0.0)]),
        ]);
        let ends: Vec<f64> = got.iter().map(|a| a.points[0].index).collect();
        assert_eq!(ends, vec![110.0, 105.0]);
    }

    #[test]
    fn a_bot_that_has_not_traded_has_an_empty_ledger() {
        assert!(ledger(&[], 1000.0).is_empty());
    }
}
