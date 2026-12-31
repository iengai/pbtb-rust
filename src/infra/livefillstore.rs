//! Where the trades and holdings of real accounts are kept in the chart bucket: written by
//! the collector, read by the API. One file holds the layout for both.
//!
//! `<prefix>/_fills/{user_id}/{bot_id}/{YYYY-MM}.json` is one UTC month's rows,
//! `index.json` beside it the totals of each month and how far the exchange
//! has been read. A month is written before the index, and rows are told apart
//! by the exchange's own id, so a write cut short is repaired by reading the
//! same window again.
//!
//! `account.json` beside them is the balance, open positions and waiting orders as last read,
//! overwritten by each read.

use std::collections::{BTreeMap, HashSet};

use crate::domain::error::DomainError;
use crate::domain::livefill::{BYBIT, LiveFillRepository, LiveHistory, PeriodTotals};
use crate::domain::paperfill::{AccountOrder, PaperAccount, PaperFill, PaperPosition, PaperTotals};
use crate::infra::aws_error::{repo_err, sdk_err};
use crate::infra::paperfillrepository::order_type;
use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::{ByteStream, DateTime, DateTimeFormat};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The directory under the chart prefix. No account id starts with an
/// underscore, so it never meets a tenant's own.
const DIR: &str = "_fills";

/// One stored row: a fill, or a funding settlement as in [`PaperFill`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveFillRow {
    /// The exchange's id of the entry.
    pub id: String,
    pub ts_ms: i64,
    pub symbol: String,
    /// `buy` or `sell`; empty on a funding settlement.
    pub side: String,
    pub position_side: String,
    pub qty: f64,
    pub price: f64,
    pub fee: f64,
    /// Realized PnL of a fill before its fee, or the funding received.
    pub pnl: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub funding_rate: Option<f64>,
    pub reason: String,
}

impl From<LiveFillRow> for PaperFill {
    fn from(r: LiveFillRow) -> Self {
        PaperFill {
            ts_ms: r.ts_ms,
            symbol: r.symbol,
            side: r.side,
            position_side: r.position_side,
            qty: r.qty,
            price: r.price,
            fee: r.fee,
            pnl: Some(r.pnl),
            funding_rate: r.funding_rate,
            reason: r.reason,
            maker: None,
            source: BYBIT,
        }
    }
}

/// `account.json`: a real account's holdings at one moment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveAccount {
    pub read_ms: i64,
    /// In the settlement coin, without open PnL: what is held of that coin, and
    /// other coins at their worth in it.
    pub balance: f64,
    pub positions: Vec<LivePosition>,
    /// `None` where the read of the orders failed or predates them.
    #[serde(default)]
    pub orders: Option<Vec<LiveOrder>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LivePosition {
    pub symbol: String,
    /// `long` or `short`.
    pub position_side: String,
    /// Always positive.
    pub qty: f64,
    pub entry_price: f64,
    /// What the exchange valued it at when it was read; `None` on a record
    /// that predates it.
    #[serde(default)]
    pub mark_price: Option<f64>,
}

impl LiveAccount {
    /// What the open positions are worth over their entry prices; `None` while
    /// one of them has no price.
    pub fn open_pnl(&self) -> Option<f64> {
        self.positions
            .iter()
            .map(|p| {
                let rise = p.mark_price? - p.entry_price;
                Some(
                    p.qty
                        * if p.position_side == "short" {
                            -rise
                        } else {
                            rise
                        },
                )
            })
            .sum()
    }
}

/// An [`AccountOrder`] as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveOrder {
    pub symbol: String,
    pub side: String,
    pub position_side: String,
    pub qty: f64,
    pub price: f64,
    pub conditional: bool,
    pub reason: String,
}

impl From<LiveOrder> for AccountOrder {
    fn from(o: LiveOrder) -> Self {
        AccountOrder {
            symbol: o.symbol,
            side: o.side,
            position_side: o.position_side,
            qty: o.qty,
            price: o.price,
            conditional: o.conditional,
            reason: o.reason,
        }
    }
}

impl From<LiveAccount> for PaperAccount {
    fn from(a: LiveAccount) -> Self {
        PaperAccount {
            saved_ms: a.read_ms,
            balance: a.balance,
            starting_balance: None,
            positions: a
                .positions
                .into_iter()
                .map(|p| PaperPosition {
                    symbol: p.symbol,
                    position_side: p.position_side,
                    qty: p.qty,
                    entry_price: p.entry_price,
                })
                .collect(),
            orders: a
                .orders
                .map(|orders| orders.into_iter().map(AccountOrder::from).collect()),
            source: BYBIT,
        }
    }
}

/// How far an account has been read, and each month's totals by `YYYY-MM`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveFillIndex {
    pub through_ms: i64,
    pub months: BTreeMap<String, MonthTotals>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MonthTotals {
    pub rows: usize,
    pub trades: usize,
    pub fees: f64,
    pub funding: f64,
    pub realized_pnl: f64,
}

impl MonthTotals {
    fn of(rows: &[LiveFillRow]) -> Self {
        let fills: Vec<PaperFill> = rows.iter().cloned().map(PaperFill::from).collect();
        let t = PaperTotals::of(&fills);
        Self {
            rows: rows.len(),
            trades: t.trades,
            fees: t.fees,
            funding: t.funding,
            realized_pnl: t.realized_pnl.unwrap_or(0.0),
        }
    }

    fn sum<'a>(months: impl Iterator<Item = &'a MonthTotals>) -> Self {
        months.fold(Self::default(), |sum, m| Self {
            rows: sum.rows + m.rows,
            trades: sum.trades + m.trades,
            fees: sum.fees + m.fees,
            funding: sum.funding + m.funding,
            realized_pnl: sum.realized_pnl + m.realized_pnl,
        })
    }

    fn totals(&self) -> PaperTotals {
        PaperTotals {
            trades: self.trades,
            fees: self.fees,
            realized_pnl: Some(self.realized_pnl),
            funding: self.funding,
        }
    }
}

/// The `YYYY-MM` a moment falls in, UTC.
fn month_of(ms: i64) -> String {
    let mut text = DateTime::from_millis(ms)
        .fmt(DateTimeFormat::DateTime)
        .unwrap_or_default();
    text.truncate(7);
    text
}

/// What an account made from `since_ms` on: the months after that moment's own
/// by their totals, and of its own the rows not before it.
fn period(index: &LiveFillIndex, since_ms: i64, own_month: &[LiveFillRow]) -> PeriodTotals {
    let month = month_of(since_ms);
    let rest: Vec<LiveFillRow> = own_month
        .iter()
        .filter(|r| r.ts_ms >= since_ms)
        .cloned()
        .collect();
    let first = MonthTotals::of(&rest);
    let later = index
        .months
        .iter()
        .filter(|(label, _)| **label > month)
        .map(|(_, totals)| totals);
    let sum = MonthTotals::sum(std::iter::once(&first).chain(later));
    PeriodTotals {
        since_ms,
        total: sum.rows,
        totals: sum.totals(),
    }
}

/// Why an order was placed, read from the client id its runtime gave it: the
/// self-built engine's reason (`pbtb1-<code>…`, `REASONS` in
/// `engine/crates/engine-live/src/live.rs`) or passivbot's order type;
/// `unknown` for an order no bot placed.
pub fn order_reason(client_id: &str) -> String {
    let Some(rest) = client_id.strip_prefix("pbtb1-") else {
        return worded_type(client_id).unwrap_or_else(|| order_type(client_id));
    };
    match rest.chars().next() {
        Some('e') => "entry",
        Some('a') => "add",
        Some('p') => "take_profit",
        Some('t') => "trailing_exit",
        Some('g') => "signal_exit",
        Some('s' | 'S') => "stop_loss",
        Some('h') => "time_exit",
        Some('r') => "risk_close",
        _ => "unknown",
    }
    .to_string()
}

/// The order type in a client id of passivbot versions that wrote it in words,
/// shortened by its `shorten_custom_id` (`clsgridlng…`, and before v7
/// `lngncls…`), as today's name less the size variant.
fn worded_type(client_id: &str) -> Option<String> {
    const KINDS: [(&str, &str); 11] = [
        ("ustk", "close_unstuck"),
        ("pnc", "close_panic"),
        ("clsautoreduce", "close_auto_reduce"),
        ("clstrailing", "close_trailing"),
        ("clsgrid", "close_grid"),
        ("ncls", "close_grid"),
        ("etrinitial", "entry_initial"),
        ("ietr", "entry_initial"),
        ("etrtrailing", "entry_trailing"),
        ("etrgrid", "entry_grid"),
        ("retr", "entry_grid"),
    ];
    let side = if client_id.contains("lng") {
        "long"
    } else if client_id.contains("shrt") {
        "short"
    } else {
        return None;
    };
    let (_, kind) = KINDS.iter().find(|(word, _)| client_id.contains(word))?;
    Some(format!("{kind}_{side}"))
}

/// `have` with the rows of `new` it lacks, oldest first; `None` when it lacks
/// none. Rows of one millisecond, which ids do not order, keep the order they
/// come in.
fn merge(have: Vec<LiveFillRow>, new: Vec<LiveFillRow>) -> Option<Vec<LiveFillRow>> {
    let mut seen: HashSet<String> = have.iter().map(|r| r.id.clone()).collect();
    let before = have.len();
    let mut rows = have;
    rows.extend(new.into_iter().filter(|r| seen.insert(r.id.clone())));
    if rows.len() == before {
        return None;
    }
    rows.sort_by_key(|r| r.ts_ms);
    Some(rows)
}

/// The recorded trades of real accounts, in the chart bucket.
pub struct S3LiveFillStore {
    client: Client,
    bucket_name: String,
    key_prefix: String,
}

impl S3LiveFillStore {
    pub fn new(client: Client, bucket_name: String, key_prefix: String) -> Self {
        Self {
            client,
            bucket_name,
            key_prefix,
        }
    }

    fn key(&self, user_id: &str, bot_id: &str, name: &str) -> String {
        let prefix = self.key_prefix.trim_matches('/');
        format!("{prefix}/{DIR}/{user_id}/{bot_id}/{name}.json")
    }

    async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, DomainError> {
        let output = match self
            .client
            .get_object()
            .bucket(&self.bucket_name)
            .key(key)
            .send()
            .await
        {
            Ok(o) => o,
            Err(e) => {
                if e.as_service_error().is_some_and(|se| se.is_no_such_key()) {
                    return Ok(None);
                }
                return Err(sdk_err("Failed to read recorded trades from S3", e));
            }
        };
        let bytes = output
            .body
            .collect()
            .await
            .map_err(|e| repo_err("Failed to read a recorded trades body", e))?
            .into_bytes();
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| repo_err("Failed to parse recorded trades", e))
    }

    async fn put<T: Serialize + Sync>(&self, key: &str, value: &T) -> Result<(), DomainError> {
        let body =
            serde_json::to_vec(value).map_err(|e| repo_err("Failed to serialize trades", e))?;
        self.client
            .put_object()
            .bucket(&self.bucket_name)
            .key(key)
            .body(ByteStream::from(body))
            .content_type("application/json")
            .send()
            .await
            .map_err(|e| sdk_err("Failed to write recorded trades to S3", e))?;
        Ok(())
    }

    pub async fn index(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<LiveFillIndex>, DomainError> {
        self.get(&self.key(user_id, bot_id, "index")).await
    }

    pub async fn put_account(
        &self,
        user_id: &str,
        bot_id: &str,
        account: &LiveAccount,
    ) -> Result<(), DomainError> {
        self.put(&self.key(user_id, bot_id, "account"), account)
            .await
    }

    /// The account as last read, with the exchange's prices.
    pub async fn live_account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<LiveAccount>, DomainError> {
        self.get(&self.key(user_id, bot_id, "account")).await
    }

    /// What the account realized from each of `since_ms` on, after fees and
    /// funding; `None` before the first read of its trades.
    pub async fn realized_since(
        &self,
        user_id: &str,
        bot_id: &str,
        since_ms: &[i64],
    ) -> Result<Option<Vec<Option<f64>>>, DomainError> {
        let Some(index) = self.index(user_id, bot_id).await? else {
            return Ok(None);
        };
        let mut months: BTreeMap<String, Vec<LiveFillRow>> = BTreeMap::new();
        let mut nets = Vec::with_capacity(since_ms.len());
        for &since_ms in since_ms {
            let month = month_of(since_ms);
            if index.months.contains_key(&month) && !months.contains_key(&month) {
                let rows = self.get(&self.key(user_id, bot_id, &month)).await?;
                months.insert(month.clone(), rows.unwrap_or_default());
            }
            let own_month = months.get(&month).map_or(&[][..], Vec::as_slice);
            nets.push(period(&index, since_ms, own_month).totals.net());
        }
        Ok(Some(nets))
    }

    /// Every recorded row of an account, oldest first, and up to when the
    /// exchange was read.
    pub async fn all(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<(Vec<LiveFillRow>, i64), DomainError> {
        let index = self.index(user_id, bot_id).await?.unwrap_or_default();
        let mut rows = Vec::new();
        for month in index.months.keys() {
            let of_month: Option<Vec<LiveFillRow>> =
                self.get(&self.key(user_id, bot_id, month)).await?;
            rows.extend(of_month.unwrap_or_default());
        }
        Ok((rows, index.through_ms))
    }

    /// Record what a read up to `through_ms` returned, by `YYYY-MM` with the
    /// rows of one millisecond in the order they happened, and move `index` on. Returns how many rows were new.
    pub async fn record(
        &self,
        user_id: &str,
        bot_id: &str,
        index: &mut LiveFillIndex,
        by_month: BTreeMap<String, Vec<LiveFillRow>>,
        through_ms: i64,
    ) -> Result<usize, DomainError> {
        let mut added = 0;
        for (month, new) in by_month {
            let key = self.key(user_id, bot_id, &month);
            let have: Vec<LiveFillRow> = self.get(&key).await?.unwrap_or_default();
            let before = have.len();
            let counted = index.months.get(&month).map_or(0, |t| t.rows);
            let Some(rows) = merge(have.clone(), new) else {
                // Stored by a run that stopped before its index write.
                if counted != before {
                    index.months.insert(month, MonthTotals::of(&have));
                }
                continue;
            };
            self.put(&key, &rows).await?;
            added += rows.len() - before;
            index.months.insert(month, MonthTotals::of(&rows));
        }
        index.through_ms = through_ms;
        self.put(&self.key(user_id, bot_id, "index"), index).await?;
        Ok(added)
    }
}

#[async_trait]
impl LiveFillRepository for S3LiveFillStore {
    async fn newest(
        &self,
        user_id: &str,
        bot_id: &str,
        cap: usize,
        since_ms: i64,
    ) -> Result<Option<LiveHistory>, DomainError> {
        let Some(index) = self.index(user_id, bot_id).await? else {
            return Ok(None);
        };
        let start = month_of(since_ms);
        let mut own_month = None;
        let mut months = Vec::new();
        let mut held = 0;
        for month in index.months.keys().rev() {
            if held >= cap {
                break;
            }
            let rows: Vec<LiveFillRow> = self
                .get(&self.key(user_id, bot_id, month))
                .await?
                .unwrap_or_default();
            if *month == start {
                own_month = Some(rows.clone());
            }
            held += rows.len();
            months.push(rows);
        }
        let own_month = match own_month {
            Some(rows) => rows,
            None if index.months.contains_key(&start) => self
                .get(&self.key(user_id, bot_id, &start))
                .await?
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let fills: Vec<PaperFill> = months
            .into_iter()
            .rev()
            .flatten()
            .skip(held.saturating_sub(cap))
            .map(PaperFill::from)
            .collect();
        let sum = MonthTotals::sum(index.months.values());
        Ok(Some(LiveHistory {
            through_ms: index.through_ms,
            total: sum.rows,
            totals: sum.totals(),
            period: period(&index, since_ms, &own_month),
            fills,
        }))
    }

    async fn period(
        &self,
        user_id: &str,
        bot_id: &str,
        since_ms: i64,
    ) -> Result<Option<PeriodTotals>, DomainError> {
        let Some(index) = self.index(user_id, bot_id).await? else {
            return Ok(None);
        };
        let start = month_of(since_ms);
        let own_month: Vec<LiveFillRow> = if index.months.contains_key(&start) {
            self.get(&self.key(user_id, bot_id, &start))
                .await?
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(Some(period(&index, since_ms, &own_month)))
    }

    async fn account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<PaperAccount>, DomainError> {
        let account = self.live_account(user_id, bot_id).await?;
        Ok(account.map(PaperAccount::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::paperfill::FUNDING;

    fn row(id: &str, ts_ms: i64, reason: &str, pnl: f64) -> LiveFillRow {
        LiveFillRow {
            id: id.into(),
            ts_ms,
            symbol: "SOLUSDT".into(),
            side: "buy".into(),
            position_side: "long".into(),
            qty: 1.0,
            price: 100.0,
            fee: 0.5,
            pnl,
            funding_rate: None,
            reason: reason.into(),
        }
    }

    #[test]
    fn a_row_read_twice_is_kept_once() {
        let have = vec![row("b", 2, "entry", 0.0)];
        assert_eq!(merge(have.clone(), have.clone()), None);
        let merged = merge(
            have,
            vec![
                row("c", 3, "entry", 0.0),
                row("b", 2, "entry", 0.0),
                row("a", 1, "entry", 0.0),
            ],
        )
        .unwrap();
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn rows_of_one_millisecond_keep_the_order_they_came_in() {
        let new = vec![row("9", 5, "entry", 0.0), row("1", 5, "add", 0.0)];
        let merged = merge(vec![row("x", 6, "entry", 0.0)], new).unwrap();
        let ids: Vec<&str> = merged.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["9", "1", "x"]);
    }

    #[test]
    fn a_month_totals_funding_apart_from_trades() {
        let funding = LiveFillRow {
            fee: 0.0,
            ..row("f", 2, FUNDING, -0.25)
        };
        let t = MonthTotals::of(&[
            row("a", 1, "entry", 0.0),
            funding,
            row("b", 3, "take_profit", 4.0),
        ]);
        assert_eq!((t.rows, t.trades), (3, 2));
        assert_eq!((t.fees, t.funding, t.realized_pnl), (1.0, -0.25, 4.0));
    }

    #[test]
    fn a_period_opens_inside_a_month_and_takes_the_later_ones_whole() {
        // 2026-11-30T00:00:00Z, the last day of its month.
        let since_ms = 1_795_996_800_000;
        let november = [
            row("a", since_ms - 1, "take_profit", 100.0),
            row("b", since_ms, "take_profit", 4.0),
        ];
        let december = [row("c", since_ms + 86_400_000, "stop_loss", -1.0)];
        let index = LiveFillIndex {
            through_ms: 0,
            months: BTreeMap::from([
                (month_of(november[0].ts_ms), MonthTotals::of(&november)),
                (month_of(december[0].ts_ms), MonthTotals::of(&december)),
            ]),
        };
        assert_eq!(index.months.len(), 2);
        let p = period(&index, since_ms, &november);
        assert_eq!((p.total, p.totals.trades), (2, 2));
        assert_eq!(p.totals.realized_pnl, Some(3.0));
        assert_eq!(p.totals.fees, 1.0);
        let later = period(&index, since_ms + 40 * 86_400_000, &[]);
        assert_eq!(later.total, 0);
    }

    #[test]
    fn the_client_id_says_why_an_order_was_placed() {
        assert_eq!(order_reason("pbtb1-p1798285514-3"), "take_profit");
        assert_eq!(order_reason("pbtb1-S-1798285514-3"), "stop_loss");
        assert_eq!(order_reason("0x0007abcdef"), "close_grid_long");
        assert_eq!(
            order_reason("passivbotbybit0x0004ab"),
            "entry_grid_normal_long"
        );
        assert_eq!(order_reason("clsgridlng1f2e"), "close_grid_long");
        assert_eq!(order_reason("lngnclsb8c4"), "close_grid_long");
        assert_eq!(order_reason("etrinitialnrmlshrt0a"), "entry_initial_short");
        assert_eq!(order_reason("clsustklng0a"), "close_unstuck_long");
        assert_eq!(order_reason(""), "unknown");
        assert_eq!(order_reason("pbtb1-"), "unknown");
    }
}
