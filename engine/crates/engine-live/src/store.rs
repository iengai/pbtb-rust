//! Where a bot keeps what must outlive its task: the account, a paper bot's
//! resting orders and the fill log; and what a bot reads that others keep.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use async_trait::async_trait;
use engine_core::domain::account::Account;
use engine_core::domain::market::{Ms, Side};
use engine_core::domain::order::Order;
use engine_core::domain::spike::{Deferred, SymbolFacts, TurnoverTable};
use serde::{Deserialize, Serialize};

/// The paper account between tasks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaperState {
    pub starting_balance: f64,
    pub started_ms: Ms,
    pub account: Account,
    /// The working orders the last plan left.
    pub resting: Vec<Order>,
    /// When `resting` was placed: a 1m bar that opened before this cannot
    /// fill it.
    pub resting_since_ms: Ms,
    /// Per symbol, the price its resting orders were placed at, until they
    /// meet their first 1m bar.
    #[serde(default)]
    pub placed_at: BTreeMap<String, f64>,
    /// Open time of the last 1m bar matched against `resting`.
    pub matched_through_ms: Ms,
    /// Open time of the last 1h bar the strategy decided on.
    pub decided_through_ms: Ms,
    /// Per symbol, the newest funding settlement paid.
    #[serde(default)]
    pub funding_through: BTreeMap<String, Ms>,
    /// No settlement at or before this is paid: the account's start, or when
    /// an account saved without funding first resumed (0 until then).
    #[serde(default)]
    pub funding_since_ms: Ms,
    /// Funding paid, net of funding received.
    #[serde(default)]
    pub funding_paid: f64,
    /// Settlements paid whose rows are not known to be in [`FUNDING_LOG`]
    /// yet; a row may be written twice, and its reader counts it once.
    #[serde(default)]
    pub funding_unlogged: Vec<FundingRow>,
    /// Under `squeeze_guard.release`, the symbols whose flagged jump waits
    /// for its release.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deferred: BTreeMap<String, Deferred>,
    /// Held symbols whose position a release opened; their fills carry a
    /// mark.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub released: BTreeSet<String>,
}

impl PaperState {
    pub fn new(balance: f64, now: Ms) -> Self {
        Self {
            starting_balance: balance,
            started_ms: now,
            account: Account::new(balance),
            resting: Vec::new(),
            resting_since_ms: now,
            placed_at: BTreeMap::new(),
            matched_through_ms: now,
            decided_through_ms: 0,
            funding_through: BTreeMap::new(),
            funding_since_ms: now,
            funding_paid: 0.0,
            funding_unlogged: Vec::new(),
            deferred: BTreeMap::new(),
            released: BTreeSet::new(),
        }
    }

    /// The settlement time after which `symbol`, held since `opened_ms`,
    /// still owes funding: its newest paid settlement, else its opening,
    /// never before `funding_since_ms`.
    pub fn funding_from(&self, symbol: &str, opened_ms: Ms) -> Ms {
        let paid = self.funding_through.get(symbol).copied().unwrap_or(0);
        paid.max(opened_ms).max(self.funding_since_ms)
    }
}

/// One funding settlement paid on a paper position.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FundingRow {
    /// Settlement time.
    pub ts: Ms,
    pub symbol: String,
    pub side: Side,
    pub qty: f64,
    /// The price that valued the position.
    pub price: f64,
    pub rate: f64,
    /// What the position paid; negative when it received.
    pub paid: f64,
}

/// What a live bot must remember between tasks. The exchange holds the money
/// and the orders; this holds what it does not say: which leg the ladder is
/// on, which partial closes are done, when the position opened, its best price
/// and close.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LiveState {
    pub starting_balance: f64,
    pub started_ms: Ms,
    pub account: Account,
    /// Executions are read from shortly before this.
    pub fills_through_ms: Ms,
    /// Executions already applied, by id, with their times.
    pub seen_fills: BTreeMap<String, Ms>,
    /// Per held symbol, the orders that opened or added to it, oldest first:
    /// a leg each.
    pub opening_orders: BTreeMap<String, Vec<String>>,
    /// Per held symbol, the orders that reduced it since the first execution
    /// of its last opening or add order: a partial close each. A saved state
    /// without this field reads as empty.
    #[serde(default)]
    pub closing_orders: BTreeMap<String, Vec<String>>,
    /// Quantity executed so far of each engine order still followed, in
    /// `opening_orders` or in `closing_orders`.
    pub executed: BTreeMap<String, f64>,
    /// Held symbols whose ladder leg is unknown: they take no adds until they
    /// close.
    pub no_adds: BTreeSet<String>,
    /// Per symbol, when its position was last taken over from the exchange:
    /// executions up to then are part of it.
    pub adopted: BTreeMap<String, Ms>,
    /// Close time of the last 1m bar observed.
    pub observed_to_ms: Ms,
    /// Close time of the last minute decided.
    pub decided_to_ms: Ms,
}

impl LiveState {
    pub fn new(balance: f64, now: Ms) -> Self {
        Self {
            starting_balance: balance,
            started_ms: now,
            account: Account::new(balance),
            fills_through_ms: now,
            seen_fills: BTreeMap::new(),
            opening_orders: BTreeMap::new(),
            closing_orders: BTreeMap::new(),
            executed: BTreeMap::new(),
            no_adds: BTreeSet::new(),
            adopted: BTreeMap::new(),
            observed_to_ms: 0,
            decided_to_ms: 0,
        }
    }
}

/// Raw objects by name. A missing object is `Ok(None)`; any other failure is
/// an error, so an unreadable account is never replaced by a new one.
#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>>;
    async fn put(&self, name: &str, body: String) -> anyhow::Result<()>;
}

/// `s3://<bucket>/<prefix><name>`.
pub struct S3Store {
    client: aws_sdk_s3::Client,
    bucket: String,
    prefix: String,
}

impl S3Store {
    pub fn new(client: aws_sdk_s3::Client, bucket: String, prefix: String) -> Self {
        Self {
            client,
            bucket,
            prefix,
        }
    }
}

#[async_trait]
impl ObjectStore for S3Store {
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>> {
        let key = format!("{}{name}", self.prefix);
        match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(out) => {
                let bytes = out.body.collect().await?.into_bytes();
                Ok(Some(String::from_utf8(bytes.to_vec())?))
            }
            Err(e) if e.as_service_error().is_some_and(|s| s.is_no_such_key()) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("s3://{}/{key}: {e:?}", self.bucket)),
        }
    }

    async fn put(&self, name: &str, body: String) -> anyhow::Result<()> {
        let key = format!("{}{name}", self.prefix);
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(&key)
            .content_type("application/json")
            .body(body.into_bytes().into())
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("s3://{}/{key}: {e:?}", self.bucket))?;
        Ok(())
    }
}

/// For a run with no bucket (local testing): nothing outlives the process.
#[derive(Default)]
pub struct MemoryStore(Mutex<BTreeMap<String, String>>);

#[async_trait]
impl ObjectStore for MemoryStore {
    async fn get(&self, name: &str) -> anyhow::Result<Option<String>> {
        Ok(self.0.lock().expect("poisoned").get(name).cloned())
    }

    async fn put(&self, name: &str, body: String) -> anyhow::Result<()> {
        self.0
            .lock()
            .expect("poisoned")
            .insert(name.to_string(), body);
        Ok(())
    }
}

pub const STATE_OBJECT: &str = "engine_state.json";
/// A live bot's state, apart from a paper account the same bot had.
pub const LIVE_STATE_OBJECT: &str = "engine_live_state.json";

/// The paper account's fill log, and a real account's, apart because the
/// console replays the paper one from an empty account.
pub const FILLS_LOG: &str = "engine_fills";
pub const LIVE_FILLS_LOG: &str = "engine_live_fills";
/// The paper account's funding settlements, a [`FundingRow`] each.
pub const FUNDING_LOG: &str = "engine_funding";
/// A spike bot's jumps and what it did with them, one UTC day per object.
pub const SPIKES_LOG: &str = "engine_spikes";

/// The day's object of a day log: one JSON row per line (a fill log holds the backtest
/// report's `Fill` shape), rewritten whole on each new row of that UTC day.
pub fn fills_object(log: &str, day: &str) -> String {
    format!("{log}/{day}.jsonl")
}

/// `YYYY-MM-DD` of a UTC millisecond timestamp.
pub fn utc_day(ms: Ms) -> String {
    let days = ms.div_euclid(engine_core::domain::market::DAY_MS);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

async fn load<T: serde::de::DeserializeOwned>(
    store: &dyn ObjectStore,
    name: &str,
) -> anyhow::Result<Option<T>> {
    match store.get(name).await? {
        None => Ok(None),
        Some(text) => Ok(Some(serde_json::from_str(&text)?)),
    }
}

pub async fn load_state(store: &dyn ObjectStore) -> anyhow::Result<Option<PaperState>> {
    load(store, STATE_OBJECT).await
}

pub async fn save_state(store: &dyn ObjectStore, state: &PaperState) -> anyhow::Result<()> {
    store.put(STATE_OBJECT, serde_json::to_string(state)?).await
}

/// `entry.spike`'s facts per contract, written by whoever keeps them (the
/// bot only reads it): `{"updated_at": .., "symbols": {"<SYMBOL>": {"circ_ratio": ..,
/// "circ_fd": .., "ath": .., "copy_trading": "both", "crypto": true}}}`. Re-read every hour.
pub const SYMBOL_TABLE_OBJECT: &str = "symbol_table.json";

#[derive(Debug, Default, serde::Deserialize)]
pub struct SymbolTable {
    #[serde(default)]
    pub symbols: BTreeMap<String, SymbolFacts>,
}

pub async fn load_symbol_table(store: &dyn ObjectStore) -> anyhow::Result<Option<SymbolTable>> {
    load(store, SYMBOL_TABLE_OBJECT).await
}

/// The turnover table of every Bybit perpetual, at the root of the
/// market-data bucket; the engine only reads it.
pub const TURNOVER_OBJECT: &str = "derived/bybit/turnover_14d.json";

pub async fn load_turnover(market: &dyn ObjectStore) -> anyhow::Result<Option<TurnoverTable>> {
    load(market, TURNOVER_OBJECT).await
}

pub async fn load_live_state(store: &dyn ObjectStore) -> anyhow::Result<Option<LiveState>> {
    load(store, LIVE_STATE_OBJECT).await
}

pub async fn save_live_state(store: &dyn ObjectStore, state: &LiveState) -> anyhow::Result<()> {
    store
        .put(LIVE_STATE_OBJECT, serde_json::to_string(state)?)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_days() {
        assert_eq!(utc_day(0), "1970-01-01");
        assert_eq!(utc_day(951_782_400_000), "2000-02-29");
        assert_eq!(utc_day(1_797_206_399_999), "2026-12-13");
        assert_eq!(utc_day(1_797_206_400_000), "2026-12-14");
    }

    #[tokio::test]
    async fn state_round_trips_and_absent_is_none() {
        let store = MemoryStore::default();
        assert!(load_state(&store).await.unwrap().is_none());
        let s = PaperState::new(300.0, 42);
        save_state(&store, &s).await.unwrap();
        assert_eq!(load_state(&store).await.unwrap(), Some(s));
    }

    #[test]
    fn funding_is_owed_after_the_newest_paid_settlement_or_the_opening() {
        let mut s = PaperState::new(300.0, 100);
        assert_eq!(s.funding_from("A", 50), 100);
        assert_eq!(s.funding_from("A", 500), 500);
        s.funding_through.insert("A".into(), 900);
        assert_eq!(s.funding_from("A", 500), 900);
        assert_eq!(s.funding_from("A", 1_000), 1_000);
    }

    #[tokio::test]
    async fn state_saved_without_funding_fields_loads() {
        let store = MemoryStore::default();
        let mut v = serde_json::to_value(PaperState::new(300.0, 42)).unwrap();
        let o = v.as_object_mut().unwrap();
        for k in ["funding_through", "funding_since_ms", "funding_paid"] {
            o.remove(k);
        }
        store.put(STATE_OBJECT, v.to_string()).await.unwrap();
        let s = load_state(&store).await.unwrap().unwrap();
        assert!(s.funding_through.is_empty());
        assert_eq!((s.funding_since_ms, s.funding_paid), (0, 0.0));
    }

    #[tokio::test]
    async fn unreadable_state_is_an_error_not_a_fresh_account() {
        let store = MemoryStore::default();
        store.put(STATE_OBJECT, "{".into()).await.unwrap();
        assert!(load_state(&store).await.is_err());
    }
}
