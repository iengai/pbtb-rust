//! Minimal signed Bybit V5 REST client for the return-curve collector.
//!
//! Only read endpoints are called: the transaction log the return curve is built
//! from, the raw history the monthly archive keeps, and what an account holds
//! now. Requests are
//! signed with `HMAC-SHA256(secret, timestamp + api_key + recv_window + query)`
//! per Bybit V5. The key/secret are never logged: errors carry only the HTTP
//! status or Bybit's own `retMsg`, never request headers (which hold the key).

use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use std::time::{SystemTime, UNIX_EPOCH};

use pbtb_rust::config::bybit::BybitConfig;
use pbtb_rust::domain::paperfill::{FUNDING, LIQUIDATION};
use pbtb_rust::infra::livefillstore::{
    LiveAccount, LiveFillRow, LiveOrder, LivePosition, order_reason,
};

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

/// A linear transaction-log row, as far as a trade list needs it.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LogRow {
    #[serde(deserialize_with = "de_null_string")]
    id: String,
    #[serde(deserialize_with = "de_null_string")]
    transaction_time: String,
    #[serde(rename = "type", deserialize_with = "de_null_string")]
    kind: String,
    #[serde(deserialize_with = "de_null_string")]
    symbol: String,
    #[serde(deserialize_with = "de_null_string")]
    side: String,
    #[serde(deserialize_with = "de_null_string")]
    qty: String,
    /// What is left of the position after the entry, negative for a short.
    #[serde(deserialize_with = "de_null_string")]
    size: String,
    #[serde(deserialize_with = "de_null_string")]
    trade_price: String,
    #[serde(deserialize_with = "de_null_string")]
    fee: String,
    #[serde(deserialize_with = "de_null_string")]
    fee_rate: String,
    /// The PnL a closing fill realized, before its fee.
    #[serde(deserialize_with = "de_null_string")]
    cash_flow: String,
    #[serde(deserialize_with = "de_null_string")]
    change: String,
    #[serde(deserialize_with = "de_null_string")]
    order_link_id: String,
}

/// The trade or funding settlement a transaction-log row records; `Ok(None)`
/// for an entry that is neither (a transfer, a bonus).
///
/// The log names no position side. The size left after the entry carries it as
/// a sign, and a position closed to nothing is the one opposite to the order.
pub fn live_fill(raw: &str) -> Result<Option<LiveFillRow>> {
    let r: LogRow = serde_json::from_str(raw).context("parse a transaction-log row")?;
    let reason = match r.kind.as_str() {
        "TRADE" => order_reason(&r.order_link_id),
        "SETTLEMENT" => FUNDING.to_string(),
        "LIQUIDATION" => LIQUIDATION.to_string(),
        "ADL" | "DELIVERY" => r.kind.to_lowercase(),
        _ => return Ok(None),
    };
    let number = |name: &str, v: &str| -> Result<f64> {
        v.parse::<f64>()
            .with_context(|| format!("{name} of a {} row is not a number", r.kind))
    };
    let or_zero = |v: &str| v.parse::<f64>().unwrap_or(0.0);
    if r.id.is_empty() {
        bail!("a {} row has no id", r.kind);
    }
    let funding = reason == FUNDING;
    let buy = r.side == "Buy";
    let left = or_zero(&r.size);
    let long = if left != 0.0 {
        left > 0.0
    } else {
        funding == buy
    };
    Ok(Some(LiveFillRow {
        ts_ms: r
            .transaction_time
            .parse()
            .context("transactionTime is not a number")?,
        symbol: r.symbol,
        side: match (funding, buy) {
            (true, _) => "",
            (false, true) => "buy",
            (false, false) => "sell",
        }
        .to_string(),
        position_side: if long { "long" } else { "short" }.to_string(),
        qty: number("qty", &r.qty)?.abs(),
        price: number("tradePrice", &r.trade_price)?,
        fee: if funding { 0.0 } else { or_zero(&r.fee) },
        // A settlement's whole cash effect is the funding.
        pnl: or_zero(if funding { &r.change } else { &r.cash_flow }),
        funding_rate: funding.then(|| or_zero(&r.fee_rate)),
        reason,
        id: r.id,
    }))
}

#[derive(Deserialize)]
struct WalletResult {
    list: Vec<Wallet>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wallet {
    total_equity: String,
    #[serde(rename = "totalPerpUPL")]
    total_perp_upl: String,
    #[serde(default)]
    coin: Vec<WalletCoin>,
}

/// One coin held: `equity` and `walletBalance` in the coin itself, `usdValue`
/// the worth of its equity in US dollars, as the account's totals are.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WalletCoin {
    coin: String,
    equity: String,
    wallet_balance: String,
    usd_value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PositionResult {
    list: Vec<PositionRow>,
    #[serde(default, deserialize_with = "de_null_string")]
    next_page_cursor: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PositionRow {
    symbol: String,
    side: String,
    size: String,
    avg_price: String,
    #[serde(default, deserialize_with = "de_null_string")]
    mark_price: String,
}

/// The unified account's balance in the settlement coin, without open PnL:
/// what it holds of that coin, and its other coins at the worth of their equity in it. The
/// totals are in US dollars, off by the coin's own price, so they alone serve
/// only an account that holds none of it.
fn wallet_balance(wallet: &WalletResult, settle_coin: &str) -> Result<f64> {
    let w = wallet
        .list
        .first()
        .ok_or_else(|| anyhow!("bybit wallet-balance without an account"))?;
    let total: f64 = w.total_equity.parse().context("parse totalEquity")?;
    if let Some(c) = w.coin.iter().find(|c| c.coin == settle_coin) {
        let own: f64 = c.equity.parse().context("parse coin equity")?;
        let usd: f64 = c.usd_value.parse().context("parse coin usdValue")?;
        if own > 0.0 && usd > 0.0 {
            let held: f64 = c.wallet_balance.parse().context("parse walletBalance")?;
            return Ok(held + (total - usd) * own / usd);
        }
    }
    let upl: f64 = w.total_perp_upl.parse().context("parse totalPerpUPL")?;
    Ok(total - upl)
}

/// An open position; `Ok(None)` for a symbol with nothing held, which Bybit
/// lists with size zero.
fn open_position(row: PositionRow) -> Result<Option<LivePosition>> {
    let number = |name: &str, v: &str| -> Result<f64> {
        v.parse()
            .with_context(|| format!("parse {name} of {}", row.symbol))
    };
    let qty = number("size", &row.size)?;
    if qty == 0.0 {
        return Ok(None);
    }
    let position_side = match row.side.as_str() {
        "Buy" => "long",
        "Sell" => "short",
        other => bail!("{} position of side {other:?}", row.symbol),
    };
    Ok(Some(LivePosition {
        position_side: position_side.to_string(),
        qty,
        entry_price: number("avgPrice", &row.avg_price)?,
        mark_price: row.mark_price.parse().ok(),
        symbol: row.symbol,
    }))
}

/// The account's balance and its open settlement-coin positions. One that
/// cannot be read fails the whole: a missing position would read as no PnL.
pub async fn fetch_account(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
) -> Result<LiveAccount> {
    let read_ms = now_ms()?;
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
    let mut account = LiveAccount {
        read_ms,
        balance: wallet_balance(&wallet, &cfg.settle_coin)?,
        positions: Vec::new(),
        orders: None,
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
        let last = page.list.is_empty() || page.next_page_cursor.is_empty();
        for row in page.list {
            account.positions.extend(open_position(row)?);
        }
        if last {
            return Ok(account);
        }
        cursor = page.next_page_cursor;
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderResult {
    list: Vec<OrderRow>,
    #[serde(default, deserialize_with = "de_null_string")]
    next_page_cursor: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct OrderRow {
    symbol: String,
    side: String,
    #[serde(deserialize_with = "de_null_string")]
    price: String,
    #[serde(deserialize_with = "de_null_string")]
    trigger_price: String,
    #[serde(deserialize_with = "de_null_string")]
    order_status: String,
    #[serde(deserialize_with = "de_null_string")]
    stop_order_type: String,
    #[serde(deserialize_with = "de_null_string")]
    leaves_qty: String,
    #[serde(deserialize_with = "de_null_string")]
    qty: String,
    #[serde(deserialize_with = "de_null_string")]
    order_link_id: String,
    /// 1 the long side of a hedge-mode position, 2 the short one, 0 one-way.
    position_idx: u8,
    reduce_only: bool,
}

/// An order waiting for its price; `None` for one that names no price.
fn waiting_order(row: OrderRow) -> Option<LiveOrder> {
    let conditional = row.order_status == "Untriggered";
    let price = if conditional {
        &row.trigger_price
    } else {
        &row.price
    };
    let price: f64 = price.parse().ok().filter(|p| *p > 0.0)?;
    let size = |qty: &str| qty.parse::<f64>().ok().filter(|q| *q > 0.0);
    let buy = row.side == "Buy";
    let long = match row.position_idx {
        1 => true,
        2 => false,
        // A reducing order trades against its position.
        _ => buy != row.reduce_only,
    };
    // One with no bot's client id is named by what Bybit says it does.
    let reason = match (
        order_reason(&row.order_link_id),
        row.stop_order_type.as_str(),
    ) {
        (r, "TakeProfit" | "PartialTakeProfit") if r == "unknown" => "take_profit".to_string(),
        (r, "StopLoss" | "PartialStopLoss") if r == "unknown" => "stop_loss".to_string(),
        (r, _) => r,
    };
    Some(LiveOrder {
        symbol: row.symbol,
        side: if buy { "buy" } else { "sell" }.to_string(),
        position_side: if long { "long" } else { "short" }.to_string(),
        // Both are zero on an order that closes the whole position.
        qty: size(&row.leaves_qty).or(size(&row.qty)).unwrap_or(0.0),
        price,
        conditional,
        reason,
    })
}

/// The account's waiting settlement-coin orders, conditional ones included.
pub async fn fetch_orders(
    http: &reqwest::Client,
    cfg: &BybitConfig,
    api_key: &str,
    secret: &str,
) -> Result<Vec<LiveOrder>> {
    let mut orders = Vec::new();
    let mut cursor = String::new();
    loop {
        let mut query = format!("category=linear&settleCoin={}&limit=50", cfg.settle_coin);
        if !cursor.is_empty() {
            query.push_str(&format!("&cursor={cursor}"));
        }
        let page: OrderResult =
            signed_get(http, cfg, api_key, secret, "/v5/order/realtime", &query)
                .await
                .context("fetch orders")?;
        let last = page.list.is_empty() || page.next_page_cursor.is_empty();
        orders.extend(page.list.into_iter().filter_map(waiting_order));
        if last {
            return Ok(orders);
        }
        cursor = page.next_page_cursor;
    }
}

/// Collect settlement-coin transaction-log entries in `[from_ms, to_ms]`,
/// oldest first, in 7-day windows (Bybit's per-request cap) with cursor
/// pagination. The caller chooses the window — a small incremental slice on
/// routine runs, a wider one only on a bot's first run — so a long-running
/// deployment relies on its own accumulated state rather than re-fetching
/// everything each day.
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

    // Read newest first throughout, so reversing also puts the entries of one
    // millisecond in the order they happened.
    entries.reverse();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn a_balance_leaves_the_open_pnl_out() {
        let wallet: WalletResult = serde_json::from_value(json!({ "list": [
            { "accountType": "UNIFIED", "totalEquity": "980", "totalPerpUPL": "-20" }
        ] }))
        .unwrap();
        assert_eq!(wallet_balance(&wallet, "USDT").unwrap(), 1000.0);
    }

    #[test]
    fn a_balance_is_in_the_settlement_coin_not_in_dollars() {
        let balance = |total: &str| {
            let wallet: WalletResult = serde_json::from_value(json!({ "list": [{
                "totalEquity": total, "totalPerpUPL": "-199.8",
                "coin": [
                    { "coin": "USDT", "equity": "2800", "walletBalance": "3000", "usdValue": "2797.2" },
                    { "coin": "BTC", "equity": "0", "walletBalance": "0", "usdValue": "0" },
                ],
            }] }))
            .unwrap();
            wallet_balance(&wallet, "USDT").unwrap()
        };
        assert!((balance("2797.2") - 3000.0).abs() < 1e-9);
        assert!(
            (balance("2897.1") - 3100.0).abs() < 1e-9,
            "another coin counts at its worth"
        );
    }

    #[test]
    fn a_position_is_read_by_its_side_and_an_unreadable_one_is_a_fault() {
        let row = |side: &str, size: &str, avg: &str| -> PositionRow {
            serde_json::from_value(json!({
                "symbol": "SOLUSDT", "side": side, "size": size, "avgPrice": avg, "markPrice": "99.5",
            }))
            .unwrap()
        };
        let short = open_position(row("Sell", "3", "101.5")).unwrap().unwrap();
        assert_eq!(short.position_side, "short");
        assert_eq!((short.qty, short.entry_price), (3.0, 101.5));
        let mut account = LiveAccount {
            positions: vec![short],
            ..LiveAccount::default()
        };
        assert_eq!(account.open_pnl(), Some(6.0));
        account.positions[0].mark_price = None;
        assert_eq!(account.open_pnl(), None);
        assert_eq!(open_position(row("", "0", "0")).unwrap(), None);
        assert!(open_position(row("Buy", "3", "")).is_err());
    }

    #[test]
    fn a_waiting_order_carries_the_price_it_waits_for() {
        let order = |over: Value| {
            let mut row = json!({
                "symbol": "REDUSDT", "side": "Buy", "price": "0.12", "triggerPrice": "",
                "orderStatus": "New", "stopOrderType": "", "leavesQty": "100",
                "orderLinkId": "pbtb1-p1-1", "positionIdx": 2, "reduceOnly": true,
            });
            for (k, v) in over.as_object().unwrap() {
                row[k] = v.clone();
            }
            waiting_order(serde_json::from_value(row).unwrap())
        };
        let tp = order(json!({})).unwrap();
        assert_eq!(
            (tp.price, tp.qty, tp.conditional),
            (0.12, 100.0, false),
            "a limit order rests at its price"
        );
        assert_eq!(
            (tp.position_side.as_str(), tp.reason.as_str()),
            ("short", "take_profit")
        );
        let stop = json!({"price": "0", "triggerPrice": "0.27", "orderStatus": "Untriggered",
            "stopOrderType": "StopLoss", "orderLinkId": "", "positionIdx": 0});
        let stop = order(stop).unwrap();
        assert_eq!((stop.price, stop.conditional), (0.27, true));
        assert_eq!(
            (stop.position_side.as_str(), stop.reason.as_str()),
            ("short", "stop_loss")
        );
        let sized = |leaves: &str, qty: &str| {
            let row = json!({"leavesQty": leaves, "qty": qty});
            order(row).unwrap().qty
        };
        assert_eq!(sized("0", "7"), 7.0, "nothing left to fill is no size");
        assert_eq!(sized("0", "0"), 0.0, "the whole position");
        let opening = order(json!({"positionIdx": 0, "reduceOnly": false})).unwrap();
        assert_eq!(opening.position_side, "long");
        assert_eq!(order(json!({"price": "0"})), None);
    }

    fn read(over: Value) -> Option<LiveFillRow> {
        let mut row = json!({
            "id": "1", "transactionTime": "1672121182224", "type": "TRADE",
            "symbol": "XRPUSDT", "side": "Buy", "qty": "10", "size": "10",
            "tradePrice": "0.5", "fee": "0.003", "feeRate": "0.0006",
            "funding": "", "cashFlow": "0", "change": "-0.003",
            "orderLinkId": "pbtb1-e1-1",
        });
        for (k, v) in over.as_object().unwrap() {
            row[k] = v.clone();
        }
        live_fill(&row.to_string()).unwrap()
    }

    fn sides(side: &str, size: &str) -> (String, String) {
        let f = read(json!({"side": side, "size": size})).unwrap();
        (f.side, f.position_side)
    }

    #[test]
    fn the_size_left_tells_the_position_side() {
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(sides("Buy", "10"), pair("buy", "long"));
        assert_eq!(sides("Sell", "4"), pair("sell", "long"));
        assert_eq!(sides("Sell", "0"), pair("sell", "long"));
        assert_eq!(sides("Sell", "-10"), pair("sell", "short"));
        assert_eq!(sides("Buy", "-4"), pair("buy", "short"));
        assert_eq!(sides("Buy", "0"), pair("buy", "short"));
    }

    #[test]
    fn a_close_carries_its_pnl_before_the_fee() {
        let f = read(json!({
            "side": "Sell", "size": "0", "cashFlow": "1.25", "change": "1.247",
            "orderLinkId": "pbtb1-p1-1",
        }))
        .unwrap();
        assert_eq!((f.pnl, f.fee), (1.25, 0.003));
        assert_eq!(f.reason, "take_profit");
        assert_eq!(f.funding_rate, None);
    }

    #[test]
    fn a_settlement_is_what_the_account_received() {
        let f = read(json!({
            "type": "SETTLEMENT", "side": "Sell", "size": "-10", "fee": "",
            "funding": "-0.02", "change": "-0.02", "feeRate": "-0.004", "orderLinkId": "",
        }))
        .unwrap();
        assert_eq!(f.reason, FUNDING);
        assert_eq!((f.pnl, f.fee), (-0.02, 0.0));
        assert_eq!(f.funding_rate, Some(-0.004));
        assert_eq!((f.side.as_str(), f.position_side.as_str()), ("", "short"));
    }

    #[test]
    fn money_moved_is_not_a_trade() {
        assert_eq!(read(json!({"type": "TRANSFER_IN"})), None);
        assert!(live_fill(r#"{"id":"1","type":"TRADE"}"#).is_err());
    }
}
