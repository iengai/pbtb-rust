//! What an account's open positions were worth at the close of each UTC day.
//!
//! The ledger tells realized money alone and the exchange keeps no history of
//! open PnL, so it is worked out: the recorded trades give the positions held
//! at each close, Bybit's public daily mark-price candles their price. Every
//! closing trade carries the PnL the exchange booked, which checks the entry
//! price held for it, and every funding settlement the size it was paid on; a position the trades do not explain, one opened before
//! the record began among them, leaves its days untold rather than guessed.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};
use futures_util::stream::{self, StreamExt, TryStreamExt};
use lambda_runtime::tracing;
use pbtb_rust::domain::Bot;
use pbtb_rust::domain::paperfill::FUNDING;
use pbtb_rust::infra::livefillstore::{LiveFillRow, S3LiveFillStore};
use serde::Deserialize;

use crate::AppState;
use crate::model::DayAgg;

const DAY_MS: i64 = 86_400_000;

/// The most candles one request answers.
const CANDLES: i64 = 1000;

const READS_AT_ONCE: usize = 4;

/// How far the PnL booked on a close may stand from the one the held entry
/// price gives, as a share of the trade's value.
const MISFIT: f64 = 0.002;

/// How far a funding settlement's size may stand from the one held.
const SIZE_MISFIT: f64 = 0.001;

/// How close to a funding settlement a trade may be for the two to be listed
/// in either order.
const SETTLING_MS: i64 = 60_000;

/// The part of a trade's size that is a rounding error in a position's.
const DUST: f64 = 1e-6;

#[derive(Debug, Clone, PartialEq)]
struct Held {
    symbol: String,
    long: bool,
    qty: f64,
    entry: f64,
}

#[derive(Debug)]
struct Position {
    qty: f64,
    entry: f64,
    /// Trades did not add up, so what is held cannot be told.
    broken: bool,
    /// Every trade since the quantity last stood at zero added up.
    fits: bool,
    /// The day it was last known to be flat.
    flat_on: i64,
    traded_ms: i64,
    /// A funding settlement paid on another size than the one held, and when,
    /// until it is clear that no trade beside it explains that.
    doubted_ms: Option<i64>,
}

impl Position {
    fn flat_since(day: i64) -> Self {
        Self {
            qty: 0.0,
            entry: 0.0,
            broken: false,
            fits: true,
            flat_on: day,
            traded_ms: i64::MIN / 2,
            doubted_ms: None,
        }
    }

    fn doubt(&mut self) {
        self.broken = true;
        self.fits = false;
    }

    /// Compare a funding settlement's size with the one held.
    fn check(&mut self, row: &LiveFillRow) {
        if (row.qty - self.qty).abs() > SIZE_MISFIT * row.qty
            && row.ts_ms - self.traded_ms > SETTLING_MS
        {
            self.doubted_ms = Some(row.ts_ms);
        }
    }

    /// Act on a settlement in doubt by the time `now_ms`, where `traded` says
    /// whether a trade came then; whether nothing was wrong.
    fn settle(&mut self, now_ms: i64, traded: bool) -> bool {
        match self.doubted_ms.take() {
            Some(at) if !traded || now_ms - at > SETTLING_MS => {
                self.doubt();
                false
            }
            _ => true,
        }
    }

    /// Close the whole of this side by an order larger than it; the size
    /// closed, and whether that added up.
    fn turn(&mut self, row: &LiveFillRow, long: bool) -> (f64, bool) {
        let qty = self.qty;
        let closing = LiveFillRow { qty, ..row.clone() };
        let known = !self.broken && qty > 0.0 && qty < row.qty;
        let fits = known && self.take(&closing, long);
        if !fits {
            self.doubt();
            self.qty = 0.0;
        }
        (qty, fits)
    }

    /// Apply a trade; whether it added up.
    fn take(&mut self, row: &LiveFillRow, long: bool) -> bool {
        if (row.side == "buy") == long {
            let qty = self.qty + row.qty;
            if qty > 0.0 {
                self.entry = (self.entry * self.qty + row.price * row.qty) / qty;
            }
            self.qty = qty;
            return true;
        }
        let way = if long { 1.0 } else { -1.0 };
        let booked = way * (row.price - self.entry) * row.qty;
        let left = self.qty - row.qty;
        let slack = DUST * row.qty;
        let fits = left >= -slack && (booked - row.pnl).abs() <= MISFIT * row.price * row.qty;
        self.qty = left.max(0.0);
        self.fits &= fits;
        self.broken |= !fits;
        if left <= slack {
            // A round opened and closed again at the prices booked on it had
            // nothing older under it, so the position is known once more.
            if self.fits {
                *self = Self {
                    traded_ms: self.traded_ms,
                    ..Self::flat_since(row.ts_ms / DAY_MS)
                };
            }
            self.fits = true;
            self.qty = 0.0;
        }
        fits
    }
}

/// The positions held at the close of each of `days`, which are in ascending
/// order, from an account's whole record, oldest first. `None` for a day with
/// a position the trades do not explain: from the day it was last known flat
/// until it is again.
fn held_at_closes(rows: &[LiveFillRow], days: &[i64]) -> BTreeMap<i64, Option<Vec<Held>>> {
    let mut book: BTreeMap<(&str, bool), Position> = BTreeMap::new();
    let mut rows = rows.iter().peekable();
    let mut closes = BTreeMap::new();
    for &day in days {
        while let Some(row) = rows.next_if(|r| r.ts_ms < (day + 1) * DAY_MS) {
            let long = row.position_side == "long";
            let funding = row.reason == FUNDING;
            // On an account that holds one side at a time, an order larger than
            // the position turns it. Its row names the new side alone, but
            // books PnL, which an order that only opens does not.
            let turns = !funding && row.pnl != 0.0 && (row.side == "buy") == long;
            let mut opened = Cow::Borrowed(row);
            let mut turned = true;
            if turns {
                let other = book
                    .entry((&row.symbol, !long))
                    .or_insert_with(|| Position::flat_since(i64::MIN));
                let flat_on = other.flat_on;
                let (closed, fits) = other.turn(row, !long);
                if !fits {
                    untell(&mut closes, flat_on);
                }
                opened.to_mut().qty -= closed.min(row.qty);
                turned = fits;
            }
            let position = book
                .entry((&row.symbol, long))
                .or_insert_with(|| Position::flat_since(i64::MIN));
            let flat_on = position.flat_on;
            let mut fits = position.settle(row.ts_ms, !funding);
            if funding {
                position.check(row);
            } else {
                position.traded_ms = row.ts_ms;
                fits &= position.take(&opened, long);
                if !turned {
                    position.doubt();
                    fits = false;
                }
            }
            if !fits {
                untell(&mut closes, flat_on);
            }
        }
        for position in book.values_mut() {
            let flat_on = position.flat_on;
            if !position.settle((day + 1) * DAY_MS, false) {
                untell(&mut closes, flat_on);
            }
        }
        let held = book
            .iter()
            .filter(|(_, p)| p.broken || p.qty > 0.0)
            .map(|((symbol, long), p)| {
                (!p.broken).then(|| Held {
                    symbol: symbol.to_string(),
                    long: *long,
                    qty: p.qty,
                    entry: p.entry,
                })
            })
            .collect();
        closes.insert(day, held);
    }
    closes
}

fn untell(closes: &mut BTreeMap<i64, Option<Vec<Held>>>, from: i64) {
    for (_, held) in closes.range_mut(from..) {
        *held = None;
    }
}

/// Whether a closed day has yet to be looked at.
pub fn pending(days: &[DayAgg], now_ms: i64) -> bool {
    days.iter().any(|d| !d.open_read && d.day < now_ms / DAY_MS)
}

/// Fill in the open PnL of the closed days that lack it. A day whose trades
/// are not all recorded yet, or whose prices could not be read, is left for a
/// later run; one that cannot be told is not asked for again.
pub async fn fill(state: &AppState, bot: &Bot, days: &mut [DayAgg], now_ms: i64) -> Result<()> {
    let today = now_ms / DAY_MS;
    if !pending(days, now_ms) {
        return Ok(());
    }
    let chart = &state.configs.chart;
    let store = S3LiveFillStore::new(
        state.s3.clone(),
        chart.bucket_name.clone(),
        chart.key_prefix.clone(),
    );
    let (rows, through_ms) = store
        .all(&bot.user_id, &bot.id)
        .await
        .context("read the recorded trades")?;
    // Days already filled in are walked too: a later trade may show that one
    // of them held something else.
    let closed: Vec<i64> = days
        .iter()
        .map(|d| d.day)
        .filter(|day| *day < today && (day + 1) * DAY_MS <= through_ms)
        .collect();
    let closes = held_at_closes(&rows, &closed);

    let mut wanted: HashMap<&str, (i64, i64)> = HashMap::new();
    for d in days.iter().filter(|d| !d.open_read) {
        for h in closes.get(&d.day).into_iter().flatten().flatten() {
            wanted.entry(&h.symbol).or_insert((d.day, d.day)).1 = d.day;
        }
    }
    let marks: HashMap<&str, HashMap<i64, f64>> = stream::iter(wanted)
        .map(|(symbol, (from, to))| async move {
            Ok::<_, anyhow::Error>((symbol, mark_closes(state, symbol, from, to).await?))
        })
        .buffer_unordered(READS_AT_ONCE)
        .try_collect()
        .await?;

    let (mut read, mut untold) = (0, 0);
    for d in days.iter_mut() {
        match closes.get(&d.day) {
            Some(None) => d.open = None,
            Some(Some(held)) if !d.open_read => {
                d.open = worth(held, |symbol| marks.get(symbol)?.get(&d.day).copied());
            }
            _ => continue,
        }
        read += usize::from(!d.open_read);
        untold += usize::from(d.open.is_none());
        d.open_read = true;
    }
    tracing::info!(bot_id = %bot.id, read, untold, "open PnL at the closes worked out");
    Ok(())
}

/// What positions are worth over their entry prices; `None` when one has no
/// price.
fn worth(held: &[Held], mark: impl Fn(&str) -> Option<f64>) -> Option<f64> {
    held.iter()
        .map(|h| {
            let way = if h.long { 1.0 } else { -1.0 };
            Some(way * (mark(&h.symbol)? - h.entry) * h.qty)
        })
        .sum()
}

#[derive(Deserialize)]
struct Candles {
    #[serde(rename = "retCode")]
    ret_code: i64,
    result: CandleList,
}

#[derive(Deserialize)]
struct CandleList {
    /// `[start ms, open, high, low, close]`.
    #[serde(default)]
    list: Vec<Vec<String>>,
}

/// A contract's mark price at the close of each day from `from` to `to`.
async fn mark_closes(
    state: &AppState,
    symbol: &str,
    from: i64,
    to: i64,
) -> Result<HashMap<i64, f64>> {
    let mut closes = HashMap::new();
    let mut start = from;
    while start <= to {
        let end = to.min(start + CANDLES - 1);
        let body = state
            .http
            .get(format!(
                "{}/v5/market/mark-price-kline",
                state.configs.bybit.base_url.trim_end_matches('/')
            ))
            .query(&[
                ("category", "linear"),
                ("symbol", symbol),
                ("interval", "D"),
                ("start", &(start * DAY_MS).to_string()),
                ("end", &(end * DAY_MS).to_string()),
                ("limit", &CANDLES.to_string()),
            ])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .with_context(|| format!("fetch {symbol} mark prices"))?
            .text()
            .await
            .context("read mark prices")?;
        closes.extend(parse_closes(&body).with_context(|| format!("{symbol} mark prices"))?);
        start = end + 1;
    }
    Ok(closes)
}

/// Bybit's answer for a contract it no longer lists: its days stay untold.
const UNKNOWN_SYMBOL: i64 = 10001;

fn parse_closes(body: &str) -> Result<Vec<(i64, f64)>> {
    let candles: Candles = serde_json::from_str(body).context("parse candles")?;
    match candles.ret_code {
        0 => {}
        UNKNOWN_SYMBOL => return Ok(Vec::new()),
        code => bail!("bybit retCode {code}"),
    }
    candles
        .result
        .list
        .iter()
        .map(|row| {
            let (Some(start), Some(close)) = (row.first(), row.get(4)) else {
                bail!("a candle is too short");
            };
            Ok((
                start.parse::<i64>().context("a candle's start")? / DAY_MS,
                close.parse().context("a candle's close")?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trade(day: i64, side: &str, position: &str, qty: f64, price: f64, pnl: f64) -> LiveFillRow {
        LiveFillRow {
            id: format!("{day}{side}{qty}{price}"),
            ts_ms: day * DAY_MS + 5,
            symbol: "SOLUSDT".into(),
            side: side.into(),
            position_side: position.into(),
            qty,
            price,
            fee: 0.1,
            pnl,
            funding_rate: None,
            reason: "entry".into(),
        }
    }

    fn held(qty: f64, entry: f64, long: bool) -> Option<Vec<Held>> {
        Some(vec![Held {
            symbol: "SOLUSDT".into(),
            long,
            qty,
            entry,
        }])
    }

    #[test]
    fn a_close_holds_what_the_trades_left_open() {
        let rows = [
            trade(1, "sell", "short", 2.0, 100.0, 0.0),
            trade(2, "sell", "short", 2.0, 110.0, 0.0),
            // A part closed leaves the entry as it was.
            trade(3, "buy", "short", 1.0, 95.0, 10.0),
            trade(5, "buy", "short", 3.0, 105.0, 0.0),
        ];
        let at = held_at_closes(&rows, &[0, 1, 2, 3, 4, 5]);
        assert_eq!(at[&0], Some(vec![]));
        assert_eq!(at[&1], held(2.0, 100.0, false));
        assert_eq!(at[&2], held(4.0, 105.0, false));
        assert_eq!(at[&3], held(3.0, 105.0, false));
        assert_eq!(at[&4], at[&3]);
        assert_eq!(at[&5], Some(vec![]));
    }

    #[test]
    fn a_position_older_than_the_record_is_not_told_until_a_clean_round() {
        let rows = [
            trade(1, "buy", "long", 1.0, 100.0, 0.0),
            // Closes more than was ever seen opened.
            trade(2, "sell", "long", 3.0, 110.0, 60.0),
            trade(4, "buy", "long", 1.0, 100.0, 0.0),
            trade(5, "sell", "long", 1.0, 120.0, 20.0),
            trade(6, "buy", "long", 2.0, 90.0, 0.0),
        ];
        let at = held_at_closes(&rows, &[0, 1, 2, 3, 4, 5, 6]);
        for day in 0..=4 {
            assert_eq!(at[&day], None, "day {day}");
        }
        assert_eq!(at[&5], Some(vec![]));
        assert_eq!(at[&6], held(2.0, 90.0, true));
    }

    #[test]
    fn a_close_booked_on_another_entry_price_unsettles_the_days_since_it_was_flat() {
        let rows = [
            trade(1, "buy", "long", 1.0, 100.0, 0.0),
            trade(1, "sell", "long", 1.0, 110.0, 10.0),
            trade(3, "buy", "long", 2.0, 100.0, 0.0),
            trade(4, "sell", "long", 1.0, 120.0, 40.0),
        ];
        let at = held_at_closes(&rows, &[0, 1, 2, 3, 4]);
        assert_eq!(at[&0], Some(vec![]));
        assert_eq!((&at[&3], &at[&4]), (&None, &None));
    }

    fn funding(day: i64, after_ms: i64, position: &str, qty: f64) -> LiveFillRow {
        LiveFillRow {
            ts_ms: day * DAY_MS + after_ms,
            side: String::new(),
            pnl: 0.3,
            reason: FUNDING.into(),
            ..trade(day, "", position, qty, 100.0, 0.0)
        }
    }

    #[test]
    fn funding_paid_on_another_size_unsettles_the_position() {
        // An older long lies under the one bought, and a short was never seen.
        let rows = [
            trade(1, "buy", "long", 1.0, 90.0, 0.0),
            funding(1, 28_800_000, "long", 2.0),
        ];
        assert_eq!(held_at_closes(&rows, &[0, 1])[&1], None);
        assert_eq!(
            held_at_closes(&[funding(1, 0, "short", 2.0)], &[1])[&1],
            None
        );
        let rows = [
            trade(1, "buy", "long", 1.0, 90.0, 0.0),
            funding(1, 28_800_000, "long", 1.0),
        ];
        assert_eq!(held_at_closes(&rows, &[1])[&1], held(1.0, 90.0, true));
    }

    #[test]
    fn a_trade_beside_the_settlement_may_be_listed_on_either_side_of_it() {
        let rows = [
            trade(1, "buy", "long", 1.0, 90.0, 0.0),
            // Paid before the row above, then before the one below.
            funding(1, 1_005, "long", 3.0),
            funding(2, 0, "long", 2.0),
            trade(2, "buy", "long", 1.0, 90.0, 0.0),
        ];
        assert_eq!(held_at_closes(&rows, &[1, 2])[&2], held(2.0, 90.0, true));
    }

    #[test]
    fn an_order_that_turns_a_position_closes_the_one_and_opens_the_other() {
        let mut rows = [
            trade(1, "buy", "long", 1.0, 100.0, 0.0),
            trade(2, "sell", "short", 3.0, 110.0, 10.0),
            trade(3, "buy", "short", 2.0, 105.0, 10.0),
            trade(4, "sell", "short", 1.0, 90.0, 0.0),
            trade(5, "buy", "short", 1.0, 80.0, 10.0),
        ];
        let at = held_at_closes(&rows, &[1, 2, 3]);
        assert_eq!(at[&1], held(1.0, 100.0, true));
        assert_eq!(at[&2], held(2.0, 110.0, false));
        assert_eq!(at[&3], Some(vec![]));
        // Booked on another entry price than the long's.
        rows[1].pnl = 40.0;
        let at = held_at_closes(&rows, &[1, 2]);
        assert_eq!((&at[&1], &at[&2]), (&None, &None));
    }

    #[test]
    fn only_a_closed_day_not_looked_at_is_pending() {
        let day = |day, open_read| DayAgg {
            day,
            realized: 0.0,
            end_balance: 1.0,
            growth: None,
            open: None,
            open_read,
        };
        let noon = 9 * DAY_MS + DAY_MS / 2;
        assert!(pending(&[day(7, false), day(8, true)], noon));
        // One that cannot be told was looked at; the running day is not over.
        assert!(!pending(&[day(8, true), day(9, false)], noon));
    }

    #[test]
    fn a_missing_price_leaves_the_day_untold() {
        let held = held(2.0, 100.0, false).unwrap();
        assert_eq!(worth(&held, |_| Some(90.0)), Some(20.0));
        assert_eq!(worth(&held, |_| None), None);
        assert_eq!(worth(&[], |_| None), Some(0.0));
    }

    #[test]
    fn candles_give_each_day_its_close() {
        let body = r#"{"retCode":0,"result":{"list":[
            ["172800000","9","9","9","8.5"],["86400000","7","9","6","9"]]}}"#;
        assert_eq!(parse_closes(body).unwrap(), vec![(2, 8.5), (1, 9.0)]);
        let gone = r#"{"retCode":10001,"retMsg":"symbol invalid","result":{}}"#;
        assert_eq!(parse_closes(gone).unwrap(), vec![]);
        assert!(parse_closes(r#"{"retCode":10006,"result":{}}"#).is_err());
    }
}
