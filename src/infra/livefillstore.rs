//! Where the trades of real accounts are kept in the chart bucket: written by
//! the collector, read by the API. One file holds the layout for both.
//!
//! `<prefix>/_fills/{user_id}/{bot_id}/{YYYY-MM}.json` is one UTC month's rows,
//! `index.json` beside it the totals of each month and how far the exchange
//! has been read. A month is written before the index, and rows are told apart
//! by the exchange's own id, so a write cut short is repaired by reading the
//! same window again.

use std::collections::{BTreeMap, HashSet};

use crate::domain::error::DomainError;
use crate::domain::livefill::{BYBIT, LiveFillRepository, LiveHistory};
use crate::domain::paperfill::{FUNDING, PaperFill, PaperTotals};
use crate::infra::aws_error::{repo_err, sdk_err};
use crate::infra::paperfillrepository::order_type;
use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::primitives::ByteStream;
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
        let mut t = Self {
            rows: rows.len(),
            ..Self::default()
        };
        for r in rows {
            if r.reason == FUNDING {
                t.funding += r.pnl;
            } else {
                t.trades += 1;
                t.fees += r.fee;
                t.realized_pnl += r.pnl;
            }
        }
        t
    }
}

/// Why an order was placed, read from the client id its runtime gave it: the
/// self-built engine's reason (`pbtb1-<code>…`, `REASONS` in
/// `engine/crates/engine-live/src/live.rs`) or passivbot's order type;
/// `unknown` for an order no bot placed.
pub fn order_reason(client_id: &str) -> String {
    let Some(rest) = client_id.strip_prefix("pbtb1-") else {
        return order_type(client_id);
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

/// `have` with the rows of `new` it lacks, oldest first; `None` when it lacks
/// none.
fn merge(have: Vec<LiveFillRow>, new: Vec<LiveFillRow>) -> Option<Vec<LiveFillRow>> {
    let mut seen: HashSet<String> = have.iter().map(|r| r.id.clone()).collect();
    let before = have.len();
    let mut rows = have;
    rows.extend(new.into_iter().filter(|r| seen.insert(r.id.clone())));
    if rows.len() == before {
        return None;
    }
    rows.sort_by(|a, b| (a.ts_ms, &a.id).cmp(&(b.ts_ms, &b.id)));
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

    /// Record what a read up to `through_ms` returned, by `YYYY-MM`, and move
    /// `index` on. Returns how many rows were new.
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
    ) -> Result<Option<LiveHistory>, DomainError> {
        let Some(index) = self.index(user_id, bot_id).await? else {
            return Ok(None);
        };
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
            held += rows.len();
            months.push(rows);
        }
        let fills: Vec<PaperFill> = months
            .into_iter()
            .rev()
            .flatten()
            .skip(held.saturating_sub(cap))
            .map(PaperFill::from)
            .collect();
        let sum = |f: fn(&MonthTotals) -> f64| index.months.values().map(f).sum::<f64>();
        Ok(Some(LiveHistory {
            through_ms: index.through_ms,
            total: index.months.values().map(|t| t.rows).sum(),
            totals: PaperTotals {
                trades: index.months.values().map(|t| t.trades).sum(),
                fees: sum(|t| t.fees),
                realized_pnl: Some(sum(|t| t.realized_pnl)),
                funding: sum(|t| t.funding),
            },
            fills,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_client_id_says_why_an_order_was_placed() {
        assert_eq!(order_reason("pbtb1-p1798285514-3"), "take_profit");
        assert_eq!(order_reason("pbtb1-S-1798285514-3"), "stop_loss");
        assert_eq!(order_reason("0x0007abcdef"), "close_grid_long");
        assert_eq!(
            order_reason("passivbotbybit0x0004ab"),
            "entry_grid_normal_long"
        );
        assert_eq!(order_reason(""), "unknown");
        assert_eq!(order_reason("pbtb1-"), "unknown");
    }
}
