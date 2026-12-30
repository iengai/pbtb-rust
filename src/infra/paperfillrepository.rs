use crate::domain::error::DomainError;
use crate::domain::paperfill::{
    AccountOrder, ClosedPaperAccount, FUNDING, LIQUIDATION, PaperAccount, PaperFill,
    PaperFillRepository, PaperPosition,
};
use crate::infra::aws_error::{repo_err, sdk_err};
use async_trait::async_trait;
use aws_sdk_s3::Client;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// The rs runner's paper account, on engine lines 8 and 9
/// (`runner/crates/runner/src/paper.rs`).
const RS_STATE: &str = "paper_state_rs.json";
/// The v9 Python image's paper account, `deploy/passivbot-image-v9/pbtb_paper.py`.
const PY_STATE: &str = "paper_state.json";
/// The self-built engine's day files, `engine/crates/engine-live/src/store.rs`.
const ENGINE_FILLS_DIR: &str = "engine_fills/";
/// The self-built engine's funding settlements, day files in the same place.
const ENGINE_FUNDING_DIR: &str = "engine_funding/";
/// The self-built engine's account file, `PaperState` in the same place.
const ENGINE_STATE: &str = "engine_state.json";
/// One directory per account the bot was started over from, each holding that
/// account's `engine_state.json`, `engine_fills/` and `engine_funding/`.
const CLOSED_ACCOUNTS_DIR: &str = "closed_accounts/";

/// passivbot's `OrderType` in id order (`passivbot-rust/src/types.rs`, the
/// same table on v8.1.0 and v9.0.0). A client order id starts with `0x` and
/// the id in four hex digits.
const ORDER_TYPES: [&str; 30] = [
    "entry_initial_normal_long",
    "entry_initial_partial_long",
    "entry_trailing_normal_long",
    "entry_trailing_cropped_long",
    "entry_grid_normal_long",
    "entry_grid_cropped_long",
    "entry_grid_inflated_long",
    "close_grid_long",
    "close_trailing_long",
    "close_unstuck_long",
    "close_auto_reduce_twel_long",
    "entry_initial_normal_short",
    "entry_initial_partial_short",
    "entry_trailing_normal_short",
    "entry_trailing_cropped_short",
    "entry_grid_normal_short",
    "entry_grid_cropped_short",
    "entry_grid_inflated_short",
    "close_grid_short",
    "close_trailing_short",
    "close_unstuck_short",
    "close_auto_reduce_twel_short",
    "close_panic_long",
    "close_panic_short",
    "close_auto_reduce_wel_long",
    "close_auto_reduce_wel_short",
    "entry_ema_anchor_long",
    "close_ema_anchor_long",
    "entry_ema_anchor_short",
    "close_ema_anchor_short",
];

/// The order type a client order id names; `unknown` when it names none.
pub(crate) fn order_type(client_id: &str) -> String {
    if client_id == LIQUIDATION {
        return LIQUIDATION.to_string();
    }
    client_id
        .find("0x")
        .and_then(|pos| client_id.get(pos + 2..pos + 6))
        .and_then(|hex| u16::from_str_radix(hex, 16).ok())
        .and_then(|id| ORDER_TYPES.get(usize::from(id)))
        .map_or_else(|| "unknown".to_string(), |t| (*t).to_string())
}

#[derive(Deserialize)]
struct RsState {
    #[serde(default)]
    fills: Vec<RsFill>,
    #[serde(default)]
    funding: Vec<RsFunding>,
}

#[derive(Deserialize)]
struct RsFunding {
    symbol: String,
    pside: String,
    size: f64,
    price: f64,
    rate: f64,
    paid: f64,
    timestamp_ms: i64,
}

#[derive(Deserialize)]
struct RsFill {
    #[serde(default)]
    client_id: String,
    symbol: String,
    side: String,
    pside: String,
    qty: f64,
    price: f64,
    pnl: f64,
    fee: f64,
    is_maker: bool,
    timestamp_ms: i64,
}

fn parse_rs(text: &[u8]) -> Result<Vec<PaperFill>, serde_json::Error> {
    let state: RsState = serde_json::from_slice(text)?;
    let funding = state.funding.into_iter().map(|f| {
        funding_entry(
            "rs",
            f.timestamp_ms,
            f.symbol,
            f.pside,
            f.size,
            f.price,
            f.rate,
            f.paid,
        )
    });
    Ok(state
        .fills
        .into_iter()
        .map(|f| PaperFill {
            ts_ms: f.timestamp_ms,
            reason: order_type(&f.client_id),
            symbol: f.symbol,
            side: f.side,
            position_side: f.pside,
            qty: f.qty,
            price: f.price,
            fee: f.fee,
            pnl: Some(f.pnl),
            funding_rate: None,
            maker: Some(f.is_maker),
            source: "rs",
        })
        .chain(funding)
        .collect())
}

#[allow(clippy::too_many_arguments)]
fn funding_entry(
    source: &'static str,
    ts_ms: i64,
    symbol: String,
    position_side: String,
    qty: f64,
    price: f64,
    rate: f64,
    paid: f64,
) -> PaperFill {
    PaperFill {
        ts_ms,
        symbol,
        side: String::new(),
        position_side,
        qty,
        price,
        fee: 0.0,
        pnl: Some(-paid),
        funding_rate: Some(rate),
        reason: FUNDING.to_string(),
        maker: None,
        source,
    }
}

/// passivbot's fake exchange fill (`FakeCCXTClient._fill_order`), a ccxt
/// trade; read loosely so a field it drops costs that field, not the list.
fn parse_py(text: &[u8]) -> Result<Vec<PaperFill>, serde_json::Error> {
    let state: Value = serde_json::from_slice(text)?;
    let fills = state["fills"].as_array().cloned().unwrap_or_default();
    Ok(fills
        .iter()
        .filter_map(|f| {
            Some(PaperFill {
                ts_ms: f["timestamp"].as_i64()?,
                symbol: f["symbol"].as_str()?.to_string(),
                side: f["side"].as_str()?.to_lowercase(),
                position_side: f["position_side"]
                    .as_str()
                    .or_else(|| f["info"]["positionSide"].as_str())
                    .unwrap_or("")
                    .to_lowercase(),
                qty: f["amount"].as_f64()?.abs(),
                price: f["price"].as_f64()?,
                fee: f["fee"]["cost"].as_f64().unwrap_or(0.0),
                pnl: f["pnl"].as_f64(),
                funding_rate: None,
                reason: order_type(f["clientOrderId"].as_str().unwrap_or("")),
                maker: f["info"]["liquidity"].as_str().map(|l| l == "maker"),
                source: "py",
            })
        })
        .collect())
}

/// The engine's backtest `Fill`: `side` is the position side, `order_side`
/// the order's.
#[derive(Deserialize)]
struct EngineFill {
    ts: i64,
    symbol: String,
    side: String,
    order_side: String,
    qty: f64,
    price: f64,
    fee: f64,
    reason: String,
}

/// The account both passivbot runtimes save, the Python one naming the
/// position's side `position_side`.
#[derive(Deserialize)]
struct PassivbotAccount {
    balance_total: f64,
    #[serde(default)]
    starting_balance: Option<f64>,
    #[serde(default)]
    positions: Vec<PassivbotPosition>,
    #[serde(default)]
    open_orders: Vec<Value>,
}

#[derive(Deserialize)]
struct PassivbotPosition {
    symbol: String,
    #[serde(alias = "position_side")]
    pside: String,
    size: f64,
    entry_price: f64,
}

/// A resting order of either passivbot runtime: the runner's `PaperOrder`, or
/// a ccxt order of the Python one. `None` for one without its figures.
fn passivbot_order(o: &Value) -> Option<AccountOrder> {
    let text = |keys: &[&str]| keys.iter().find_map(|k| o[*k].as_str());
    let number = |keys: &[&str]| keys.iter().find_map(|k| o[*k].as_f64());
    Some(AccountOrder {
        symbol: text(&["symbol"])?.to_string(),
        side: text(&["side"])?.to_lowercase(),
        position_side: text(&["pside", "position_side"])
            .or_else(|| o["info"]["positionSide"].as_str())
            .unwrap_or("")
            .to_lowercase(),
        qty: number(&["qty", "remaining", "amount"])?.abs(),
        price: number(&["price"])?,
        conditional: false,
        reason: order_type(text(&["client_id", "clientOrderId"]).unwrap_or("")),
    })
}

fn parse_passivbot_account(
    text: &[u8],
    saved_ms: i64,
    source: &'static str,
) -> Result<PaperAccount, serde_json::Error> {
    let state: PassivbotAccount = serde_json::from_slice(text)?;
    Ok(PaperAccount {
        saved_ms,
        balance: state.balance_total,
        starting_balance: state.starting_balance,
        positions: state
            .positions
            .into_iter()
            .filter(|p| p.size != 0.0)
            .map(|p| PaperPosition {
                symbol: p.symbol,
                position_side: p.pside.to_lowercase(),
                qty: p.size.abs(),
                entry_price: p.entry_price,
            })
            .collect(),
        orders: Some(
            state
                .open_orders
                .iter()
                .filter_map(passivbot_order)
                .collect(),
        ),
        source,
    })
}

#[derive(Deserialize)]
struct EngineState {
    #[serde(default)]
    starting_balance: Option<f64>,
    account: EngineHoldings,
    #[serde(default)]
    resting: Vec<EngineOrder>,
}

/// The engine's `Order`: `side` is the position side, `order_side` the order's.
#[derive(Deserialize)]
struct EngineOrder {
    symbol: String,
    side: String,
    order_side: String,
    qty: f64,
    kind: EngineOrderKind,
    reason: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EngineOrderKind {
    Market,
    Limit { price: f64 },
    Stop { trigger: f64 },
}

impl EngineOrder {
    /// `None` for a market order, which waits for no price.
    fn waiting(self) -> Option<AccountOrder> {
        let (price, conditional) = match self.kind {
            EngineOrderKind::Market => return None,
            EngineOrderKind::Limit { price } => (price, false),
            EngineOrderKind::Stop { trigger } => (trigger, true),
        };
        Some(AccountOrder {
            symbol: self.symbol,
            side: self.order_side,
            position_side: self.side,
            qty: self.qty.abs(),
            price,
            conditional,
            reason: self.reason,
        })
    }
}

#[derive(Deserialize)]
struct EngineHoldings {
    balance: f64,
    positions: BTreeMap<String, EnginePosition>,
}

#[derive(Deserialize)]
struct EnginePosition {
    side: String,
    qty: f64,
    avg_price: f64,
}

fn parse_engine_account(text: &[u8], saved_ms: i64) -> Result<PaperAccount, serde_json::Error> {
    let state: EngineState = serde_json::from_slice(text)?;
    Ok(PaperAccount {
        saved_ms,
        balance: state.account.balance,
        starting_balance: state.starting_balance,
        positions: state
            .account
            .positions
            .into_iter()
            .map(|(symbol, p)| PaperPosition {
                symbol,
                position_side: p.side,
                qty: p.qty,
                entry_price: p.avg_price,
            })
            .collect(),
        orders: Some(
            state
                .resting
                .into_iter()
                .filter_map(EngineOrder::waiting)
                .collect(),
        ),
        source: "pbtb1",
    })
}

/// The two figures of an engine account its curve is measured from.
#[derive(Deserialize)]
struct EngineAccount {
    starting_balance: f64,
    started_ms: i64,
}

fn parse_engine_day(text: &[u8]) -> Result<Vec<PaperFill>, serde_json::Error> {
    json_lines::<EngineFill>(text)
        .map(|row| {
            let f = row?;
            Ok(PaperFill {
                ts_ms: f.ts,
                symbol: f.symbol,
                side: f.order_side,
                position_side: f.side,
                qty: f.qty.abs(),
                price: f.price,
                fee: f.fee,
                pnl: None,
                funding_rate: None,
                reason: f.reason,
                maker: None,
                source: "pbtb1",
            })
        })
        .collect()
}

/// The engine's `FundingRow`.
#[derive(Deserialize)]
struct EngineFunding {
    ts: i64,
    symbol: String,
    side: String,
    qty: f64,
    price: f64,
    rate: f64,
    paid: f64,
}

fn parse_engine_funding_day(text: &[u8]) -> Result<Vec<PaperFill>, serde_json::Error> {
    json_lines::<EngineFunding>(text)
        .map(|row| {
            let f = row?;
            Ok(funding_entry(
                "pbtb1", f.ts, f.symbol, f.side, f.qty, f.price, f.rate, f.paid,
            ))
        })
        .collect()
}

fn json_lines<'a, T: Deserialize<'a>>(
    text: &'a [u8],
) -> impl Iterator<Item = Result<T, serde_json::Error>> {
    text.split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .map(|line| serde_json::from_slice(line))
}

/// One object's bytes; `None` when it does not exist.
async fn get_object(
    client: &Client,
    bucket: &str,
    key: &str,
) -> Result<Option<Vec<u8>>, DomainError> {
    Ok(get_object_saved(client, bucket, key)
        .await?
        .map(|(bytes, _)| bytes))
}

/// One object's bytes and when it was written, Unix milliseconds; `None`
/// when it does not exist.
async fn get_object_saved(
    client: &Client,
    bucket: &str,
    key: &str,
) -> Result<Option<(Vec<u8>, i64)>, DomainError> {
    let output = match client.get_object().bucket(bucket).key(key).send().await {
        Ok(o) => o,
        Err(e) => {
            if e.as_service_error().is_some_and(|se| se.is_no_such_key()) {
                return Ok(None);
            }
            return Err(sdk_err("Failed to read a paper account from S3", e));
        }
    };
    let saved_ms = output
        .last_modified()
        .map_or(0, |t| t.secs().saturating_mul(1000));
    let bytes = output
        .body
        .collect()
        .await
        .map_err(|e| repo_err("Failed to read a paper account body", e))?
        .into_bytes();
    Ok(Some((bytes.to_vec(), saved_ms)))
}

/// How many engine day files are read at once: one GET per traded day keeps
/// an old bot's history inside the Lambda's timeout only when they overlap.
const DAY_READS_IN_FLIGHT: usize = 16;

/// The engine's fill log carries no PnL, so it is replayed through the
/// engine's own position rule (`engine-core` `Account::apply_fill`): a fill on
/// the side that opens a position adds at a weighted average, one on the other
/// side realizes `sign * (price - avg) * qty`, and a reduce within rounding of
/// the whole position (`closes_position`) closes it without reversing. Needs
/// the whole log, oldest first.
fn replay_engine_pnl(fills: &mut [PaperFill]) {
    use std::collections::HashMap;
    // symbol -> (qty, avg price)
    let mut held: HashMap<String, (f64, f64)> = HashMap::new();
    for f in fills.iter_mut() {
        let long = f.position_side == "long";
        let opens = (f.side == "buy") == long;
        if opens {
            let e = held.entry(f.symbol.clone()).or_insert((0.0, 0.0));
            let total = e.0 + f.qty;
            e.1 = (e.1 * e.0 + f.price * f.qty) / total;
            e.0 = total;
            f.pnl = Some(0.0);
            continue;
        }
        // The live broker only reduces a held position, so a reduce with
        // nothing held means a lost or reset log line: unknown, not zero.
        let Some((qty, avg)) = held.get(&f.symbol).copied() else {
            f.pnl = None;
            continue;
        };
        let full = f.qty >= qty * (1.0 - 1e-9);
        let q = if full { qty } else { f.qty };
        let sign = if long { 1.0 } else { -1.0 };
        f.pnl = Some(sign * (f.price - avg) * q);
        if full {
            held.remove(&f.symbol);
        } else if let Some(e) = held.get_mut(&f.symbol) {
            e.0 -= q;
        }
    }
}

/// The engine writes a settlement's row again when it cannot tell whether the
/// first write landed. Keeps the last of each.
fn drop_repeated_settlements(rows: &mut Vec<PaperFill>) {
    let mut seen = std::collections::HashSet::new();
    rows.reverse();
    rows.retain(|f| seen.insert((f.ts_ms, f.symbol.clone())));
    rows.reverse();
}

/// Reads every paper account a bot has under `{user_id}/{bot_id}/` in the
/// bot-configs bucket, where the tasks write them.
pub struct S3PaperFillRepository {
    client: Client,
    bucket_name: String,
}

impl S3PaperFillRepository {
    pub fn new(client: Client, bucket_name: String) -> Self {
        Self {
            client,
            bucket_name,
        }
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, DomainError> {
        get_object(&self.client, &self.bucket_name, key).await
    }

    async fn list_keys(&self, prefix: &str, suffix: &str) -> Result<Vec<String>, DomainError> {
        let mut keys = Vec::new();
        let mut pages = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket_name)
            .prefix(prefix)
            .into_paginator()
            .send();
        while let Some(page) = pages.next().await {
            let page = page.map_err(|e| sdk_err("Failed to list a bot's engine fills", e))?;
            keys.extend(
                page.contents()
                    .iter()
                    .filter_map(|o| o.key())
                    .filter(|k| k.ends_with(suffix))
                    .map(str::to_string),
            );
        }
        Ok(keys)
    }

    /// One engine account's whole fill log under `prefix`, priced, and its
    /// funding settlements, oldest first.
    async fn engine_fills(&self, prefix: &str) -> Result<Vec<PaperFill>, DomainError> {
        let (mut fills, mut funding) = tokio::try_join!(
            self.engine_log(prefix, ENGINE_FILLS_DIR, parse_engine_day),
            self.engine_log(prefix, ENGINE_FUNDING_DIR, parse_engine_funding_day),
        )?;
        replay_engine_pnl(&mut fills);
        drop_repeated_settlements(&mut funding);
        fills.extend(funding);
        fills.sort_by_key(|f| f.ts_ms);
        Ok(fills)
    }

    /// Every row of one of an engine account's day logs, oldest first.
    async fn engine_log(
        &self,
        prefix: &str,
        dir: &str,
        parse_day: fn(&[u8]) -> Result<Vec<PaperFill>, serde_json::Error>,
    ) -> Result<Vec<PaperFill>, DomainError> {
        let mut engine = Vec::new();
        let days = self.list_keys(&format!("{prefix}{dir}"), ".jsonl").await?;
        for chunk in days.chunks(DAY_READS_IN_FLIGHT) {
            let mut reads = tokio::task::JoinSet::new();
            for key in chunk {
                let (client, bucket, key) =
                    (self.client.clone(), self.bucket_name.clone(), key.clone());
                reads.spawn(async move { get_object(&client, &bucket, &key).await });
            }
            while let Some(read) = reads.join_next().await {
                let read = read.map_err(|e| repo_err("An engine fills read failed", e))?;
                if let Some(text) = read? {
                    engine.extend(
                        parse_day(&text)
                            .map_err(|e| repo_err("Failed to parse an engine log day", e))?,
                    );
                }
            }
        }
        // Stable: fills of one minute keep their order within the day file.
        engine.sort_by_key(|f| f.ts_ms);
        Ok(engine)
    }
}

#[async_trait]
impl PaperFillRepository for S3PaperFillRepository {
    async fn list(&self, user_id: &str, bot_id: &str) -> Result<Vec<PaperFill>, DomainError> {
        let base = format!("{user_id}/{bot_id}/");
        let mut fills = Vec::new();
        if let Some(text) = self.get(&format!("{base}{RS_STATE}")).await? {
            fills.extend(
                parse_rs(&text).map_err(|e| repo_err("Failed to parse paper_state_rs.json", e))?,
            );
        }
        if let Some(text) = self.get(&format!("{base}{PY_STATE}")).await? {
            fills.extend(
                parse_py(&text).map_err(|e| repo_err("Failed to parse paper_state.json", e))?,
            );
        }
        fills.extend(self.engine_fills(&base).await?);
        fills.sort_by_key(|f| f.ts_ms);
        Ok(fills)
    }

    async fn account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<PaperAccount>, DomainError> {
        let read = |name: &str| {
            let key = format!("{user_id}/{bot_id}/{name}");
            async move { get_object_saved(&self.client, &self.bucket_name, &key).await }
        };
        let (rs, py, engine) =
            tokio::try_join!(read(RS_STATE), read(PY_STATE), read(ENGINE_STATE))?;
        let accounts = [
            rs.map(|(text, at)| parse_passivbot_account(&text, at, "rs")),
            py.map(|(text, at)| parse_passivbot_account(&text, at, "py")),
            engine.map(|(text, at)| parse_engine_account(&text, at)),
        ]
        .into_iter()
        .flatten()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| repo_err("Failed to parse a paper account", e))?;
        Ok(accounts.into_iter().max_by_key(|a| a.saved_ms))
    }

    async fn list_closed(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Vec<ClosedPaperAccount>, DomainError> {
        let base = format!("{user_id}/{bot_id}/{CLOSED_ACCOUNTS_DIR}");
        let mut accounts = Vec::new();
        for key in self.list_keys(&base, &format!("/{ENGINE_STATE}")).await? {
            let Some(text) = self.get(&key).await? else {
                continue;
            };
            let account: EngineAccount = serde_json::from_slice(&text)
                .map_err(|e| repo_err("Failed to parse a closed engine account", e))?;
            let prefix = key.trim_end_matches(ENGINE_STATE);
            accounts.push(ClosedPaperAccount {
                started_ms: account.started_ms,
                starting_balance: account.starting_balance,
                fills: self.engine_fills(prefix).await?,
            });
        }
        accounts.sort_by_key(|a| a.started_ms);
        Ok(accounts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_id_names_its_passivbot_order_type() {
        assert_eq!(order_type("0x0004abcdef"), "entry_grid_normal_long");
        assert_eq!(order_type("0x0014ff"), "close_unstuck_short");
        assert_eq!(order_type("0x001d"), "close_ema_anchor_short");
        assert_eq!(order_type("0x00ff"), "unknown");
        assert_eq!(order_type("plain"), "unknown");
        assert_eq!(order_type("0x"), "unknown");
        assert_eq!(order_type(""), "unknown");
    }

    #[test]
    fn rs_fills_read_from_the_runner_account() {
        let text = br#"{"started_ms":1,"starting_balance":1000.0,"balance_total":1000.0,
            "realized_pnl":0.0,"realized_fees":0.0,"positions":[],"open_orders":[],
            "fills":[{"id":"1","order_id":"7","client_id":"0x0000aa","symbol":"BTC/USDT:USDT",
            "side":"buy","pside":"long","qty":0.01,"price":100000.0,"pnl":0.0,"fee":0.2,
            "is_maker":true,"timestamp_ms":1765800000000}],
            "next_order_id":8,"next_trade_id":2,"swept_until":{}}"#;
        let fills = parse_rs(text).unwrap();
        assert_eq!(fills.len(), 1);
        let f = &fills[0];
        assert_eq!(f.ts_ms, 1_765_800_000_000);
        assert_eq!(f.side, "buy");
        assert_eq!(f.position_side, "long");
        assert_eq!(f.reason, "entry_initial_normal_long");
        assert_eq!(f.maker, Some(true));
        assert_eq!(f.pnl, Some(0.0));
        assert_eq!(f.source, "rs");
    }

    #[test]
    fn rs_funding_reads_as_entries_of_their_own() {
        let text = br#"{"fills":[{"id":"1","order_id":"7","client_id":"liquidation",
            "symbol":"ENA/USDT:USDT","side":"buy","pside":"short","qty":100.0,"price":0.16,
            "pnl":-3.0,"fee":0.01,"is_maker":false,"timestamp_ms":3}],
            "funding":[{"symbol":"ENA/USDT:USDT","pside":"short","size":100.0,"price":0.13,
            "rate":-0.002,"paid":0.026,"timestamp_ms":2}]}"#;
        let fills = parse_rs(text).unwrap();
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].reason, "liquidation");
        assert!(!fills[0].is_funding());
        let f = &fills[1];
        assert!(f.is_funding());
        assert_eq!((f.ts_ms, f.qty, f.price), (2, 100.0, 0.13));
        assert_eq!((f.pnl, f.fee), (Some(-0.026), 0.0));
        assert_eq!(f.funding_rate, Some(-0.002));
        assert_eq!(f.position_side, "short");
    }

    #[test]
    fn a_repeated_engine_settlement_counts_once() {
        let row = |ts: i64, paid: f64| {
            format!(
                r#"{{"ts":{ts},"symbol":"SOLUSDT","side":"short","qty":2.0,"price":150.0,"rate":-0.001,"paid":{paid}}}"#
            )
        };
        let text = [row(1, 0.3), row(1, 0.31), row(2, 0.3)].join("\n");
        let mut rows = parse_engine_funding_day(text.as_bytes()).unwrap();
        drop_repeated_settlements(&mut rows);
        let got: Vec<(i64, Option<f64>)> = rows.iter().map(|f| (f.ts_ms, f.pnl)).collect();
        assert_eq!(got, vec![(1, Some(-0.31)), (2, Some(-0.3))]);
        assert_eq!(rows[0].source, "pbtb1");
    }

    #[test]
    fn py_fills_read_from_the_fake_exchange_trade() {
        let text = br#"{"fills":[{"id":"3","order":"9","timestamp":1765800060000,
            "symbol":"ETH/USDT:USDT","side":"sell","amount":0.5,"price":3000.0,"pnl":12.5,
            "fee":{"currency":"USDT","cost":0.825},"clientOrderId":"0x0007bb",
            "position_side":"long","reduceOnly":true,"info":{"liquidity":"taker"}},
            {"id":"4","symbol":"broken"}]}"#;
        let fills = parse_py(text).unwrap();
        assert_eq!(fills.len(), 1, "a record without its numbers is skipped");
        let f = &fills[0];
        assert_eq!(f.reason, "close_grid_long");
        assert_eq!(f.fee, 0.825);
        assert_eq!(f.pnl, Some(12.5));
        assert_eq!(f.maker, Some(false));
        assert_eq!(f.source, "py");
    }

    #[test]
    fn a_passivbot_account_reads_from_either_runtime() {
        let rs = br#"{"starting_balance":1000.0,"balance_total":990.5,"positions":[{"symbol":"BTC/USDT:USDT",
            "pside":"long","size":0.01,"entry_price":100000.0}],"fills":[]}"#;
        let py = br#"{"balance_total":990.5,"positions":[{"symbol":"BTC/USDT:USDT",
            "position_side":"short","size":-0.01,"entry_price":100000.0},
            {"symbol":"ETH/USDT:USDT","position_side":"long","size":0.0,"entry_price":0.0}]}"#;
        let a = parse_passivbot_account(rs, 7, "rs").unwrap();
        assert_eq!((a.saved_ms, a.balance, a.source), (7, 990.5, "rs"));
        assert_eq!(a.starting_balance, Some(1000.0));
        assert_eq!(a.positions.len(), 1);
        assert_eq!(a.positions[0].position_side, "long");
        let b = parse_passivbot_account(py, 8, "py").unwrap();
        assert_eq!(b.starting_balance, None);
        assert_eq!(b.positions.len(), 1, "a flat side is no position");
        assert_eq!(b.positions[0].position_side, "short");
        assert_eq!(b.positions[0].qty, 0.01);
        assert_eq!(b.positions[0].entry_price, 100_000.0);
    }

    #[test]
    fn an_engine_account_reads_its_positions_by_symbol() {
        let text = br#"{"starting_balance":300.0,"started_ms":1,"account":{"balance":310.0,
            "positions":{"HYPEUSDT":{"side":"short","qty":2.0,"avg_price":60.0,"legs":2}},
            "last_exit_ms":{},"opened_per_day":{}},"resting":[
            {"symbol":"HYPEUSDT","side":"short","order_side":"buy","qty":1.0,"kind":{"type":"limit","price":57.0},"reduce_only":true,"reason":"take_profit"},
            {"symbol":"HYPEUSDT","side":"short","order_side":"buy","qty":2.0,"kind":{"type":"stop","trigger":80.0},"reduce_only":true,"reason":"stop_loss"},
            {"symbol":"HYPEUSDT","side":"short","order_side":"buy","qty":2.0,"kind":{"type":"market"},"reduce_only":true,"reason":"time_exit"}]}"#;
        let a = parse_engine_account(text, 9).unwrap();
        assert_eq!((a.saved_ms, a.balance, a.source), (9, 310.0, "pbtb1"));
        assert_eq!(a.starting_balance, Some(300.0));
        assert_eq!(
            a.positions,
            vec![PaperPosition {
                symbol: "HYPEUSDT".into(),
                position_side: "short".into(),
                qty: 2.0,
                entry_price: 60.0,
            }]
        );
        let orders = a.orders.unwrap();
        assert_eq!(orders.len(), 2, "a market order waits for no price");
        assert_eq!((orders[0].price, orders[0].conditional), (57.0, false));
        assert_eq!((orders[1].price, orders[1].conditional), (80.0, true));
        assert_eq!(orders[1].side, "buy");
        assert_eq!(orders[1].position_side, "short");
        assert_eq!(orders[1].reason, "stop_loss");
    }

    #[test]
    fn a_resting_order_reads_from_either_passivbot_runtime() {
        let rs = br#"{"balance_total":1.0,"open_orders":[{"id":"7","client_id":"0x0007aa",
            "symbol":"BTC/USDT:USDT","side":"sell","pside":"long","qty":0.01,"price":101000.0,
            "reduce_only":true,"created_ms":1}]}"#;
        let py = br#"{"balance_total":1.0,"open_orders":[{"id":"7","clientOrderId":"0x0004aa",
            "symbol":"BTC/USDT:USDT","side":"buy","position_side":"long","amount":0.02,
            "remaining":0.01,"price":99000.0},{"id":"8","symbol":"broken"}]}"#;
        let a = parse_passivbot_account(rs, 1, "rs")
            .unwrap()
            .orders
            .unwrap();
        assert_eq!((a[0].qty, a[0].price), (0.01, 101_000.0));
        assert_eq!(a[0].reason, "close_grid_long");
        let b = parse_passivbot_account(py, 1, "py")
            .unwrap()
            .orders
            .unwrap();
        assert_eq!(b.len(), 1, "one without its figures is left out");
        assert_eq!((b[0].qty, b[0].side.as_str()), (0.01, "buy"));
        assert_eq!(b[0].reason, "entry_grid_normal_long");
    }

    #[test]
    fn engine_fills_read_one_per_line() {
        let text = b"{\"ts\":1765800000000,\"symbol\":\"SOLUSDT\",\"side\":\"short\",\"order_side\":\"sell\",\"qty\":2.0,\"price\":150.0,\"fee\":0.165,\"reason\":\"entry\"}\n\n{\"ts\":1765803600000,\"symbol\":\"SOLUSDT\",\"side\":\"short\",\"order_side\":\"buy\",\"qty\":2.0,\"price\":140.0,\"fee\":0.154,\"reason\":\"take_profit\"}\n";
        let fills = parse_engine_day(text).unwrap();
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].side, "sell");
        assert_eq!(fills[0].position_side, "short");
        assert_eq!(fills[1].reason, "take_profit");
        assert_eq!(fills[1].pnl, None);
        assert_eq!(fills[1].source, "pbtb1");
    }

    #[test]
    fn engine_pnl_is_replayed_from_the_average_entry() {
        let day = b"{\"ts\":1,\"symbol\":\"X\",\"side\":\"short\",\"order_side\":\"sell\",\"qty\":1.0,\"price\":100.0,\"fee\":0.0,\"reason\":\"entry\"}\n{\"ts\":2,\"symbol\":\"X\",\"side\":\"short\",\"order_side\":\"sell\",\"qty\":1.0,\"price\":110.0,\"fee\":0.0,\"reason\":\"add\"}\n{\"ts\":3,\"symbol\":\"X\",\"side\":\"short\",\"order_side\":\"buy\",\"qty\":0.5,\"price\":95.0,\"fee\":0.0,\"reason\":\"take_profit\"}\n{\"ts\":4,\"symbol\":\"X\",\"side\":\"short\",\"order_side\":\"buy\",\"qty\":2.0,\"price\":115.0,\"fee\":0.0,\"reason\":\"stop_loss\"}\n{\"ts\":5,\"symbol\":\"Y\",\"side\":\"long\",\"order_side\":\"sell\",\"qty\":1.0,\"price\":1.0,\"fee\":0.0,\"reason\":\"time_exit\"}\n";
        let mut fills = parse_engine_day(day).unwrap();
        replay_engine_pnl(&mut fills);
        let pnl: Vec<Option<f64>> = fills.iter().map(|f| f.pnl).collect();
        // avg 105; half closed at 95 (+5); the rest (1.5) closed at 115 (-15),
        // the oversized reduce capped at the position; a reduce with nothing
        // held cannot be told.
        assert_eq!(
            pnl,
            vec![Some(0.0), Some(0.0), Some(5.0), Some(-15.0), None]
        );
    }
}
