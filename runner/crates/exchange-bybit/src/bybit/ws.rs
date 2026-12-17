//! Bybit's public kline stream for the runner's 1m and 1h candles, after
//! passivbot's websocket candle ingestion (`live/candle_ws.py`).
//!
//! Only bars Bybit marks `confirm: true` (closed) are kept. The stream is a
//! best-effort source: the runner's REST refresh still owns startup history,
//! gaps, reconnects and any minute the stream has not delivered.

use crate::Candle;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

pub const MAINNET_PUBLIC_LINEAR: &str = "wss://stream.bybit.com/v5/public/linear";

/// Bybit kline intervals the feed subscribes, with their periods.
const INTERVALS: [(&str, u64); 2] = [("1", 60_000), ("60", 3_600_000)];
/// Bybit drops a public connection that sends nothing for 30 s.
const PING_EVERY: Duration = Duration::from_secs(20);
/// A connection silent this long (no bar, no pong) is reconnected.
const SILENCE_LIMIT: Duration = Duration::from_secs(60);
const TOPICS_PER_REQUEST: usize = 10;
/// Confirmed bars kept for the runner between two takes; older ones are
/// dropped (REST refetches what they covered).
const MAX_PENDING: usize = 20_000;

/// One closed bar of a subscribed symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmedKline {
    /// Unified symbol, e.g. `BTC/USDT:USDT`.
    pub symbol: String,
    pub period_ms: u64,
    /// `[start, open, high, low, close, volume]`, as the REST kline rows.
    pub candle: Candle,
}

/// `candle_ws.reconnect_delay_seconds`: 1, 2, 4, 8 s, then 300 s once a
/// stream has failed five times in a row.
pub fn reconnect_delay(consecutive_failures: u32) -> Duration {
    let failures = consecutive_failures.max(1);
    if failures >= 5 {
        return Duration::from_secs(300);
    }
    Duration::from_secs((1u64 << (failures - 1)).min(30))
}

fn topic(interval: &str, id: &str) -> String {
    format!("kline.{interval}.{id}")
}

/// The closed bars of one stream message, as `(exchange id, period, bar)`.
/// Anything else (acks, pongs, open bars, malformed rows) yields nothing.
pub fn parse_kline_message(text: &str) -> Vec<(String, u64, Candle)> {
    let Ok(msg) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(t) = msg.get("topic").and_then(Value::as_str) else {
        return Vec::new();
    };
    let mut parts = t.splitn(3, '.');
    let (Some("kline"), Some(interval), Some(id)) = (parts.next(), parts.next(), parts.next())
    else {
        return Vec::new();
    };
    let Some(&(_, period)) = INTERVALS.iter().find(|(i, _)| *i == interval) else {
        return Vec::new();
    };
    let Some(rows) = msg.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let num = |row: &Value, key: &str| -> Option<f64> {
        match row.get(key)? {
            Value::String(s) => s.parse::<f64>().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
        .filter(|v| v.is_finite())
    };
    rows.iter()
        .filter(|row| row.get("confirm").and_then(Value::as_bool) == Some(true))
        .filter_map(|row| {
            let start = num(row, "start")?;
            if start < 0.0 || !(start as u64).is_multiple_of(period) {
                return None;
            }
            let bar = [
                start,
                num(row, "open")?,
                num(row, "high")?,
                num(row, "low")?,
                num(row, "close")?,
                num(row, "volume")?,
            ];
            Some((id.to_string(), period, bar))
        })
        .collect()
}

#[derive(Default)]
struct Shared {
    /// exchange id -> unified symbol of every wanted symbol.
    wanted: BTreeMap<String, String>,
    pending: Vec<ConfirmedKline>,
    connected: bool,
}

/// A background task holding one public connection subscribed to the 1m and
/// 1h klines of the symbols last passed to [`KlineFeed::set_symbols`].
pub struct KlineFeed {
    shared: Arc<Mutex<Shared>>,
    changed: Arc<Notify>,
    task: JoinHandle<()>,
}

impl KlineFeed {
    pub fn spawn(url: impl Into<String>) -> Self {
        Self::spawn_with(url.into(), SILENCE_LIMIT)
    }

    fn spawn_with(url: String, silence: Duration) -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let changed = Arc::new(Notify::new());
        let task = tokio::spawn(run(url, silence, shared.clone(), changed.clone()));
        Self {
            shared,
            changed,
            task,
        }
    }

    /// Subscribe exactly these unified symbols; symbols that are not USDT
    /// linear perpetuals are ignored.
    pub fn set_symbols<'a>(&self, symbols: impl IntoIterator<Item = &'a String>) {
        let wanted: BTreeMap<String, String> = symbols
            .into_iter()
            .filter_map(|s| super::parse::exchange_id(s).map(|id| (id, s.clone())))
            .collect();
        let mut shared = self.shared.lock().expect("kline feed");
        if shared.wanted != wanted {
            shared.wanted = wanted;
            drop(shared);
            self.changed.notify_one();
        }
    }

    /// The closed bars received since the last take, in arrival order.
    pub fn take(&self) -> Vec<ConfirmedKline> {
        std::mem::take(&mut self.shared.lock().expect("kline feed").pending)
    }

    pub fn connected(&self) -> bool {
        self.shared.lock().expect("kline feed").connected
    }
}

impl Drop for KlineFeed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn run(url: String, silence: Duration, shared: Arc<Mutex<Shared>>, changed: Arc<Notify>) {
    let mut failures = 0u32;
    loop {
        let received = match session(&url, silence, &shared, &changed).await {
            Ok(received) => received,
            Err((received, e)) => {
                tracing::warn!(error = %e, "[candle] kline stream failed; REST covers its symbols");
                received
            }
        };
        shared.lock().expect("kline feed").connected = false;
        failures = if received { 1 } else { failures + 1 };
        tokio::time::sleep(reconnect_delay(failures)).await;
    }
}

fn tls() -> tokio_tungstenite::Connector {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("rustls protocol versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(config))
}

/// One connection, until it fails. Returns whether any closed bar arrived.
async fn session(
    url: &str,
    silence_limit: Duration,
    shared: &Mutex<Shared>,
    changed: &Notify,
) -> Result<bool, (bool, String)> {
    let connector = url.starts_with("wss:").then(tls);
    let (mut ws, _) = tokio_tungstenite::connect_async_tls_with_config(url, None, false, connector)
        .await
        .map_err(|e| (false, format!("connect: {e}")))?;
    shared.lock().expect("kline feed").connected = true;
    tracing::info!("[candle] kline stream connected");
    let mut subscribed: BTreeSet<String> = BTreeSet::new();
    let mut received = false;
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut resubscribe = true;
    let silence = tokio::time::sleep(silence_limit);
    tokio::pin!(silence);
    loop {
        if resubscribe {
            resubscribe = false;
            let (want, ids) = {
                let s = shared.lock().expect("kline feed");
                let want: BTreeSet<String> = s
                    .wanted
                    .keys()
                    .flat_map(|id| INTERVALS.iter().map(move |(i, _)| topic(i, id)))
                    .collect();
                (want, s.wanted.len())
            };
            let add: Vec<String> = want.difference(&subscribed).cloned().collect();
            let drop: Vec<String> = subscribed.difference(&want).cloned().collect();
            for (op, topics) in [("unsubscribe", &drop), ("subscribe", &add)] {
                for chunk in topics.chunks(TOPICS_PER_REQUEST) {
                    let req = json!({ "op": op, "args": chunk }).to_string();
                    ws.send(Message::text(req))
                        .await
                        .map_err(|e| (received, format!("{op}: {e}")))?;
                }
            }
            if !add.is_empty() || !drop.is_empty() {
                tracing::debug!(
                    symbols = ids,
                    added = add.len(),
                    removed = drop.len(),
                    "[candle] kline topics"
                );
            }
            subscribed = want;
        }
        tokio::select! {
            _ = changed.notified() => resubscribe = true,
            _ = ping.tick() => {
                ws.send(Message::text(r#"{"op":"ping"}"#))
                    .await
                    .map_err(|e| (received, format!("ping: {e}")))?;
            }
            _ = &mut silence => return Err((received, format!("silent for {silence_limit:?}"))),
            next = ws.next() => {
                let text = match next {
                    None => return Err((received, "closed".into())),
                    Some(Err(e)) => return Err((received, format!("read: {e}"))),
                    Some(Ok(frame)) => {
                        silence.as_mut().reset(tokio::time::Instant::now() + silence_limit);
                        match frame {
                            Message::Text(t) => t,
                            Message::Close(_) => return Err((received, "closed by server".into())),
                            _ => continue,
                        }
                    }
                };
                let bars = parse_kline_message(&text);
                if bars.is_empty() {
                    if let Ok(v) = serde_json::from_str::<Value>(&text) {
                        if v.get("op").and_then(Value::as_str) == Some("subscribe")
                            && v.get("success").and_then(Value::as_bool) == Some(false)
                        {
                            tracing::warn!(msg = %text, "[candle] kline subscription refused");
                        }
                    }
                    continue;
                }
                received = true;
                let mut s = shared.lock().expect("kline feed");
                for (id, period_ms, candle) in bars {
                    let Some(symbol) = s.wanted.get(&id).cloned() else {
                        continue;
                    };
                    s.pending.push(ConfirmedKline { symbol, period_ms, candle });
                }
                let len = s.pending.len();
                if len > MAX_PENDING {
                    s.pending.drain(..len - MAX_PENDING);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_closed_bars_parse() {
        let msg = r#"{"topic":"kline.1.BTCUSDT","type":"snapshot","ts":1765000020100,"data":[
            {"start":1764999960000,"end":1765000019999,"interval":"1","open":"100.5","close":"101","high":"102","low":"99.5","volume":"12.3","turnover":"1240","confirm":true,"timestamp":1765000020050},
            {"start":1765000020000,"end":1765000079999,"interval":"1","open":"101","close":"101","high":"101","low":"101","volume":"0.1","turnover":"10","confirm":false,"timestamp":1765000020100}]}"#;
        assert_eq!(
            parse_kline_message(msg),
            vec![(
                "BTCUSDT".to_string(),
                60_000,
                [1764999960000.0, 100.5, 102.0, 99.5, 101.0, 12.3]
            )]
        );
        let hour = msg
            .replace("kline.1.", "kline.60.")
            .replace("1764999960000", "1764997200000");
        assert_eq!(parse_kline_message(&hour)[0].1, 3_600_000);
        // An hourly bar whose start is not on the hour is malformed.
        assert!(parse_kline_message(&msg.replace("kline.1.", "kline.60.")).is_empty());
        assert!(parse_kline_message(r#"{"success":true,"ret_msg":"pong","op":"ping"}"#).is_empty());
        assert!(parse_kline_message(&msg.replace("kline.1.", "kline.5.")).is_empty());
        assert!(parse_kline_message(&msg.replace(r#""open":"100.5""#, r#""open":"x""#)).is_empty());
    }

    /// Both ring and aws-lc-rs are compiled in, so rustls has no default
    /// provider and `ClientConfig::builder()` would panic.
    #[test]
    fn tls_config_builds() {
        assert!(matches!(tls(), tokio_tungstenite::Connector::Rustls(_)));
    }

    #[test]
    fn reconnect_backs_off_then_cools_down() {
        let secs: Vec<u64> = (1..=6).map(|f| reconnect_delay(f).as_secs()).collect();
        assert_eq!(secs, vec![1, 2, 4, 8, 300, 300]);
        assert_eq!(reconnect_delay(0).as_secs(), 1);
    }

    /// A server that accepts, takes the subscription and then says nothing
    /// (pings keep arriving): the feed drops it after the silence limit and
    /// connects again.
    #[tokio::test]
    async fn silence_reconnects() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<tokio::time::Instant>();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                tx.send(tokio::time::Instant::now()).unwrap();
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    while let Some(Ok(_)) = ws.next().await {}
                });
            }
        });
        let limit = Duration::from_millis(500);
        let feed = KlineFeed::spawn_with(format!("ws://{addr}"), limit);
        feed.set_symbols(&["ADA/USDT:USDT".to_string()]);
        let first = rx.recv().await.unwrap();
        let second = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("no reconnect after silence")
            .unwrap();
        let gap = second - first;
        // The silence limit, then the 1 s reconnect delay.
        assert!(
            gap >= limit + Duration::from_secs(1) && gap < Duration::from_secs(5),
            "{gap:?}"
        );
    }

    /// A local stream server: the feed subscribes the wanted symbols' 1m and
    /// 1h topics, keeps only closed bars of wanted symbols, and resubscribes
    /// after the server drops it.
    #[tokio::test]
    async fn subscribes_collects_and_reconnects() {
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            for round in 0..2 {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                // Wait for the subscription before sending bars.
                loop {
                    let Some(Ok(Message::Text(t))) = ws.next().await else {
                        return;
                    };
                    if t.contains("subscribe") {
                        seen_tx.send(t.to_string()).unwrap();
                        break;
                    }
                }
                for (id, confirm) in [("ADAUSDT", true), ("ADAUSDT", false), ("XRPUSDT", true)] {
                    let start = 1764999960000u64 + round * 60_000;
                    let bar = format!(
                        r#"{{"topic":"kline.1.{id}","data":[{{"start":{start},"open":"1","high":"2","low":"0.5","close":"1.5","volume":"3","confirm":{confirm}}}]}}"#
                    );
                    ws.send(Message::text(bar)).await.unwrap();
                }
                ws.close(None).await.ok();
            }
        });
        let feed = KlineFeed::spawn(format!("ws://{addr}"));
        let wanted = ["ADA/USDT:USDT".to_string()];
        feed.set_symbols(&wanted);
        for _ in 0..2 {
            let sub = tokio::time::timeout(Duration::from_secs(10), seen_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                sub.contains("kline.1.ADAUSDT") && sub.contains("kline.60.ADAUSDT"),
                "{sub}"
            );
            assert!(!sub.contains("XRP"), "{sub}");
        }
        let mut got = Vec::new();
        for _ in 0..50 {
            got.extend(feed.take());
            if got.len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let starts: Vec<f64> = got.iter().map(|k| k.candle[0]).collect();
        assert_eq!(starts, vec![1764999960000.0, 1765000020000.0]);
        assert!(got
            .iter()
            .all(|k| k.symbol == "ADA/USDT:USDT" && k.period_ms == 60_000));
    }
}
