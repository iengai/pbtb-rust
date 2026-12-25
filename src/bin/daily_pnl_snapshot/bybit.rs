//! Minimal signed Bybit V5 REST client for the return-curve collector.
//!
//! Only read endpoints are called: the transaction log the return curve is built
//! from, the raw history the monthly archive keeps, and the balance, positions
//! and mark prices the exposures are worked out from. Requests, but for the
//! public mark prices, are signed with `HMAC-SHA256(secret, timestamp + api_key + recv_window + query)`
//! per Bybit V5. The key/secret are never logged: errors carry only the HTTP
//! status or Bybit's own `retMsg`, never request headers (which hold the key).

use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use pbtb_rust::config::bybit::BybitConfig;

use crate::exposure::Holdings;
use crate::model::LedgerEntry;

type HmacSha256 = Hmac<Sha256>;

const DAY_MS: i64 = 86_400_000;
const WINDOW_MS: i64 = 7 * DAY_MS; // Bybit caps each history query at 7 days.

/// Whether a transaction-log `type` moves money into or out of the account
/// rather than earning or losing it: transfers and deposits, exchange gifts,
/// coin conversions, and the institutional-loan legs. Everything else —
/// trades, settlement, funding, fees and their refunds, liquidation, ADL,
/// margin interest — is the cost or the reward of trading, and counts as
/// realized.
pub fn is_capital_flow(kind: &str) -> bool {
    matches!(
        kind,
        "TRANSFER_IN"
            | "TRANSFER_OUT"
            | "DEPOSIT"
            | "WITHDRAW"
            | "AIRDROP"
            | "BONUS"
            | "RECEIVE"
            | "CURRENCY_BUY"
            | "CURRENCY_SELL"
    ) || kind.starts_with("TRANSFER_")
        || kind.starts_with("SPOT_REPAYMENT_")
        || kind.ends_with("_INS_LOAN")
}

/// Bybit occasionally sends `null` for an otherwise-string field (e.g. an empty
/// `nextPageCursor`); map both `null` and an absent field to an empty string.
fn de_null_string<'de, D>(d: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Envelope<T> {
    #[serde(rename = "retCode")]
    ret_code: i64,
    #[serde(rename = "retMsg", default, deserialize_with = "de_null_string")]
    ret_msg: String,
    result: Option<T>,
}

fn sign(secret: &str, payload: &str) -> Result<String> {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).map_err(|e| anyhow!("hmac init: {e}"))?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn now_ms() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64)
}

/// Issue a signed GET and unwrap the Bybit envelope. `query` is the exact query
/// string (without leading `?`) that is both signed and sent, so any pagination
/// cursor must already be in the form Bybit returned it.
async fn signed_get<T: for<'de> Deserialize<'de>>(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
    path: &str,
    query: &str,
) -> Result<T> {
    let ts = now_ms()?.to_string();
    let recv = cfg.recv_window_ms.unwrap_or(5000).to_string();
    let signature = sign(secret, &format!("{ts}{api_key}{recv}{query}"))?;
    let url = format!("{}{}?{}", cfg.base_url.trim_end_matches('/'), path, query);

    let resp = http
        .get(&url)
        .header("X-BAPI-API-KEY", api_key)
        .header("X-BAPI-TIMESTAMP", &ts)
        .header("X-BAPI-RECV-WINDOW", &recv)
        .header("X-BAPI-SIGN", signature)
        .send()
        .await
        .context("bybit request failed")?;
    unwrap_envelope(resp).await
}

async fn unwrap_envelope<T: for<'de> Deserialize<'de>>(resp: reqwest::Response) -> Result<T> {
    let status = resp.status();
    let body = resp.text().await.context("read bybit body")?;
    if !status.is_success() {
        // Status only — the body may echo account data; the key is in a header.
        bail!("bybit HTTP {status}");
    }
    let env: Envelope<T> = serde_json::from_str(&body).context("parse bybit envelope")?;
    if env.ret_code != 0 {
        bail!("bybit retCode {}: {}", env.ret_code, env.ret_msg);
    }
    env.result
        .ok_or_else(|| anyhow!("bybit response missing result"))
}

#[derive(Deserialize)]
struct TxnResult {
    #[serde(default)]
    list: Vec<TxnRow>,
    #[serde(
        rename = "nextPageCursor",
        default,
        deserialize_with = "de_null_string"
    )]
    next_page_cursor: String,
}

#[derive(Deserialize)]
struct TxnRow {
    #[serde(
        rename = "transactionTime",
        default,
        deserialize_with = "de_null_string"
    )]
    transaction_time: String,
    #[serde(rename = "type", default, deserialize_with = "de_null_string")]
    r#type: String,
    #[serde(default, deserialize_with = "de_null_string")]
    change: String,
    #[serde(rename = "cashBalance", default, deserialize_with = "de_null_string")]
    cash_balance: String,
    #[serde(default, deserialize_with = "de_null_string")]
    currency: String,
}

#[derive(Deserialize)]
struct RawPage {
    #[serde(default)]
    list: Vec<Box<serde_json::value::RawValue>>,
    #[serde(
        rename = "nextPageCursor",
        default,
        deserialize_with = "de_null_string"
    )]
    next_page_cursor: String,
}

/// Every row a V5 history endpoint returns for `[from_ms, to_ms)`, exactly as
/// Bybit sent it, in 7-day windows walked forward with cursor pagination.
/// `base_query` carries the endpoint's own filters and page size; the time
/// bounds and cursor are appended here.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_raw_rows(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
    path: &str,
    base_query: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<Box<serde_json::value::RawValue>>> {
    let mut rows = Vec::new();
    let mut win_start = from_ms;
    while win_start < to_ms {
        let win_end = (win_start + WINDOW_MS).min(to_ms);
        let mut cursor = String::new();
        loop {
            // Bybit's endTime is inclusive, so a window stops a millisecond
            // short of where the next one starts.
            let mut query = format!("{base_query}&startTime={win_start}&endTime={}", win_end - 1);
            if !cursor.is_empty() {
                query.push_str(&format!("&cursor={cursor}"));
            }
            let page: RawPage = signed_get(http, cfg, api_key, secret, path, &query).await?;
            rows.extend(page.list);
            if page.next_page_cursor.is_empty() {
                break;
            }
            cursor = page.next_page_cursor;
        }
        win_start = win_end;
    }
    Ok(rows)
}

/// Collect settlement-coin transaction-log entries in `[from_ms, to_ms]`, in
/// 7-day windows (Bybit's per-request cap) with cursor pagination. The caller
/// chooses the window — a small incremental slice on routine runs, a wider one
/// only on a bot's first run — so a long-running deployment relies on its own
/// accumulated state rather than re-fetching everything each day.
pub async fn fetch_transaction_log(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<LedgerEntry>> {
    let mut entries = Vec::new();
    let mut win_end = to_ms;

    while win_end > from_ms {
        let win_start = (win_end - WINDOW_MS).max(from_ms);
        let mut cursor = String::new();
        loop {
            let mut query = format!(
                "accountType=UNIFIED&category=linear&currency={}&limit=50&startTime={}&endTime={}",
                cfg.settle_coin, win_start, win_end
            );
            if !cursor.is_empty() {
                // Bybit returns the cursor already URL-encoded, so it is signed
                // and sent verbatim (re-encoding would break the signature).
                query.push_str(&format!("&cursor={cursor}"));
            }

            let res: TxnResult = signed_get(
                http,
                cfg,
                api_key,
                secret,
                "/v5/account/transaction-log",
                &query,
            )
            .await?;

            for row in &res.list {
                if !row.currency.is_empty() && row.currency != cfg.settle_coin {
                    continue;
                }
                // `change = cashFlow + funding - fee`, the net cash effect;
                // `cashBalance` is the wallet balance after it.
                entries.push(LedgerEntry {
                    ts_ms: row.transaction_time.parse::<i64>().unwrap_or(0),
                    change: row.change.parse::<f64>().unwrap_or(0.0),
                    cash_balance: row.cash_balance.parse::<f64>().unwrap_or(0.0),
                    flow: is_capital_flow(&row.r#type),
                });
            }

            if res.next_page_cursor.is_empty() {
                break;
            }
            cursor = res.next_page_cursor;
        }
        win_end = win_start;
    }

    Ok(entries)
}

#[derive(Deserialize)]
struct WalletResult {
    list: Vec<Wallet>,
}

#[derive(Deserialize)]
struct Wallet {
    #[serde(rename = "totalEquity")]
    total_equity: String,
    #[serde(rename = "totalPerpUPL")]
    total_perp_upl: String,
}

#[derive(Deserialize)]
struct PositionResult {
    list: Vec<PositionRow>,
    #[serde(
        rename = "nextPageCursor",
        default,
        deserialize_with = "de_null_string"
    )]
    next_page_cursor: String,
}

#[derive(Deserialize)]
struct PositionRow {
    symbol: String,
    side: String,
    size: String,
    #[serde(rename = "markPrice")]
    mark_price: String,
}

#[derive(Deserialize)]
struct TickerResult {
    list: Vec<Ticker>,
}

#[derive(Deserialize)]
struct Ticker {
    symbol: String,
    #[serde(rename = "markPrice")]
    mark_price: String,
}

/// The unified account's balance as passivbot reads it: equity less the
/// perpetuals' unrealized PnL.
fn wallet_balance(wallet: &WalletResult) -> Result<f64> {
    let w = wallet
        .list
        .first()
        .ok_or_else(|| anyhow!("bybit wallet-balance without an account"))?;
    let equity: f64 = w.total_equity.parse().context("parse totalEquity")?;
    let upl: f64 = w.total_perp_upl.parse().context("parse totalPerpUPL")?;
    Ok(equity - upl)
}

/// Add the open positions, at the mark, to their side. Bybit lists a symbol
/// with nothing held as a row of size zero and no side.
fn add_positions(held: &mut Holdings, rows: &[PositionRow]) -> Result<()> {
    for row in rows {
        let size: f64 = row
            .size
            .parse()
            .with_context(|| format!("parse size of {}", row.symbol))?;
        if size == 0.0 {
            continue;
        }
        let mark: f64 = row
            .mark_price
            .parse()
            .with_context(|| format!("parse markPrice of {}", row.symbol))?;
        match row.side.as_str() {
            "Buy" => held.long_value += size * mark,
            "Sell" => held.short_value += size * mark,
            other => bail!("{} position of side {other:?}", row.symbol),
        }
    }
    Ok(())
}

/// The account's balance and the value of its open settlement-coin positions.
pub async fn fetch_holdings(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
) -> Result<Holdings> {
    let wallet: WalletResult = signed_get(
        http,
        cfg,
        api_key,
        secret,
        "/v5/account/wallet-balance",
        "accountType=UNIFIED",
    )
    .await
    .context("fetch balance")?;
    let mut held = Holdings {
        balance: wallet_balance(&wallet)?,
        ..Holdings::default()
    };
    let mut cursor = String::new();
    loop {
        let mut query = format!("category=linear&settleCoin={}&limit=200", cfg.settle_coin);
        if !cursor.is_empty() {
            query.push_str(&format!("&cursor={cursor}"));
        }
        let page: PositionResult =
            signed_get(http, cfg, api_key, secret, "/v5/position/list", &query)
                .await
                .context("fetch positions")?;
        add_positions(&mut held, &page.list)?;
        if page.next_page_cursor.is_empty() || page.list.is_empty() {
            return Ok(held);
        }
        cursor = page.next_page_cursor;
    }
}

/// The mark price of every linear contract, by symbol. Public: no key.
pub async fn fetch_marks(
    http: &reqwest::Client,
    cfg: &BybitConfig,
) -> Result<HashMap<String, f64>> {
    let url = format!(
        "{}/v5/market/tickers?category=linear",
        cfg.base_url.trim_end_matches('/')
    );
    let resp = http
        .get(&url)
        .send()
        .await
        .context("bybit request failed")?;
    let tickers: TickerResult = unwrap_envelope(resp).await?;
    Ok(tickers
        .list
        .into_iter()
        .filter_map(|t| Some((t.symbol, t.mark_price.parse().ok()?)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn holdings_are_read_at_the_mark_and_off_the_balance_without_open_pnl() {
        let wallet: WalletResult = serde_json::from_value(json!({ "list": [
            { "accountType": "UNIFIED", "totalEquity": "980", "totalPerpUPL": "-20" }
        ] }))
        .unwrap();
        assert_eq!(wallet_balance(&wallet).unwrap(), 1000.0);

        let rows: Vec<PositionRow> = serde_json::from_value(json!([
            { "symbol": "SOLUSDT", "side": "Buy", "size": "3", "markPrice": "100" },
            { "symbol": "HYPEUSDT", "side": "Sell", "size": "10", "markPrice": "50" },
            { "symbol": "XRPUSDT", "side": "", "size": "0", "markPrice": "" },
        ]))
        .unwrap();
        let mut held = Holdings::default();
        add_positions(&mut held, &rows).unwrap();
        assert_eq!((held.long_value, held.short_value), (300.0, 500.0));
    }

    #[test]
    fn an_unreadable_position_is_a_fault_not_a_smaller_exposure() {
        let rows: Vec<PositionRow> = serde_json::from_value(json!([
            { "symbol": "SOLUSDT", "side": "Buy", "size": "3", "markPrice": "" },
        ]))
        .unwrap();
        assert!(add_positions(&mut Holdings::default(), &rows).is_err());
    }
}
