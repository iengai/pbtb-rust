//! Hyperliquid public data: per-asset context (mark, funding, open interest),
//! the leaderboard, and the open positions of the accounts it ranks highest.

use std::collections::BTreeSet;

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::value::RawValue;

pub const INFO: &str = "https://api.hyperliquid.xyz/info";
pub const LEADERBOARD: &str = "https://stats-data.hyperliquid.xyz/Mainnet/leaderboard";

/// One `/info` request; the reply is returned as JSON text.
pub async fn info(http: &reqwest::Client, req: &serde_json::Value) -> anyhow::Result<String> {
    let resp = http.post(INFO).json(req).send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        bail!("hyperliquid info {}: HTTP {status}", req["type"]);
    }
    serde_json::from_str::<&RawValue>(&body).context("hyperliquid info reply")?;
    Ok(body)
}

pub async fn asset_ctxs(http: &reqwest::Client) -> anyhow::Result<String> {
    info(http, &serde_json::json!({ "type": "metaAndAssetCtxs" })).await
}

pub async fn clearinghouse(http: &reqwest::Client, user: &str) -> anyhow::Result<String> {
    info(
        http,
        &serde_json::json!({ "type": "clearinghouseState", "user": user }),
    )
    .await
}

/// The leaderboard rows worth keeping and the accounts to follow.
#[derive(Debug, Default)]
pub struct Board {
    /// Raw rows, in leaderboard order.
    pub rows: Vec<String>,
    pub tracked: Vec<String>,
}

#[derive(Deserialize)]
struct Page<'a> {
    #[serde(rename = "leaderboardRows", borrow)]
    rows: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Row {
    #[serde(rename = "ethAddress")]
    address: String,
    #[serde(rename = "accountValue")]
    value: String,
    #[serde(rename = "windowPerformances", default)]
    windows: Vec<(String, Perf)>,
}

#[derive(Deserialize)]
struct Perf {
    pnl: String,
}

struct Ranked {
    index: usize,
    address: String,
    value: f64,
    month: f64,
    all_time: f64,
}

fn num(s: &str) -> f64 {
    s.parse().unwrap_or(0.0)
}

/// Keeps the union of the top `keep` rows by month PnL, all-time PnL and
/// account value, and follows the top `track` accounts worth at least
/// `min_value`: half by month PnL, half by all-time PnL.
pub fn select(body: &str, keep: usize, track: usize, min_value: f64) -> anyhow::Result<Board> {
    let page: Page = serde_json::from_str(body).context("leaderboard")?;
    let ranked: Vec<Ranked> = page
        .rows
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| {
            let row: Row = serde_json::from_str(raw.get()).ok()?;
            let pnl = |w: &str| {
                row.windows
                    .iter()
                    .find(|(k, _)| k == w)
                    .map_or(0.0, |(_, p)| num(&p.pnl))
            };
            Some(Ranked {
                index,
                month: pnl("month"),
                all_time: pnl("allTime"),
                value: num(&row.value),
                address: row.address.to_lowercase(),
            })
        })
        .collect();
    let top = |key: fn(&Ranked) -> f64, n: usize, min: f64| -> Vec<&Ranked> {
        let mut v: Vec<&Ranked> = ranked.iter().filter(|r| r.value >= min).collect();
        v.sort_by(|a, b| key(b).total_cmp(&key(a)));
        v.truncate(n);
        v
    };
    let mut kept = BTreeSet::new();
    for key in [
        |r: &Ranked| r.month,
        |r: &Ranked| r.all_time,
        |r: &Ranked| r.value,
    ] {
        kept.extend(top(key, keep, f64::MIN).iter().map(|r| r.index));
    }
    let mut tracked: Vec<String> = Vec::new();
    let by_month = top(|r| r.month, track, min_value);
    let by_all = top(|r| r.all_time, track, min_value);
    for r in by_month
        .iter()
        .take(track / 2)
        .chain(by_all.iter())
        .chain(by_month.iter())
    {
        if tracked.len() == track {
            break;
        }
        if !tracked.contains(&r.address) {
            tracked.push(r.address.clone());
        }
    }
    Ok(Board {
        rows: kept
            .into_iter()
            .map(|i| page.rows[i].get().to_owned())
            .collect(),
        tracked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(addr: &str, value: f64, month: f64, all: f64) -> String {
        format!(
            r#"{{"ethAddress":"{addr}","accountValue":"{value}","displayName":null,
            "windowPerformances":[["day",{{"pnl":"1","roi":"0","vlm":"0"}}],
            ["month",{{"pnl":"{month}","roi":"0","vlm":"0"}}],
            ["allTime",{{"pnl":"{all}","roi":"0","vlm":"0"}}]],"prize":0}}"#
        )
    }

    #[test]
    fn select_keeps_the_leaders_and_follows_funded_ones() {
        let rows = [
            row("0xA", 50_000.0, 900.0, 10.0),
            row("0xB", 50_000.0, 10.0, 900.0),
            row("0xC", 500.0, 5_000.0, 5_000.0),
            row("0xD", 20_000.0, 100.0, 100.0),
            row("0xE", 1.0, -5.0, -5.0),
        ];
        let body = format!(r#"{{"leaderboardRows":[{}]}}"#, rows.join(","));
        let board = select(&body, 1, 2, 10_000.0).unwrap();
        // Top month = C, top all-time = C, top value = A (first of the tie).
        assert_eq!(board.rows.len(), 2);
        assert!(board.rows[0].contains("0xA") && board.rows[1].contains("0xC"));
        // C is too small to follow: A by month, B by all-time.
        assert_eq!(board.tracked, ["0xa", "0xb"]);
        let more = select(&body, 10, 10, 10_000.0).unwrap();
        assert_eq!(more.rows.len(), 5);
        assert_eq!(more.tracked, ["0xa", "0xd", "0xb"]);
    }
}
