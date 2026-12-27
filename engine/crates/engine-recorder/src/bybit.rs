//! Bybit v5 public market data: the linear instrument list, the 1-minute
//! ticker snapshot and the all-liquidation WebSocket stream.

use std::time::Duration;

use anyhow::{Context, bail};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio_tungstenite::tungstenite::Message;

pub const REST: &str = "https://api.bybit.com";
pub const WS: &str = "wss://stream.bybit.com/v5/public/linear";

/// Topics per subscribe request.
const SUBSCRIBE_CHUNK: usize = 10;
/// Bybit drops a public connection after 30 s without a ping.
const PING_EVERY: Duration = Duration::from_secs(20);
/// Pongs arrive every `PING_EVERY`, so this much silence means a dead link.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// One order book request; a book that arrives later than this is stale.
const BOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Bybit refused a request for coming too often. An IP over its limit is
/// banned for at least ten minutes, and the live bots share this IP, so the
/// caller must stop asking.
#[derive(Debug)]
pub struct RateLimited(String);

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bybit rate limit: {}", self.0)
    }
}

impl std::error::Error for RateLimited {}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "retCode")]
    ret_code: i64,
    #[serde(rename = "retMsg", default)]
    ret_msg: String,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

/// The `result` of a v5 response, or an error for a non-zero `retCode`.
fn result(body: &str) -> anyhow::Result<&str> {
    let env: Envelope = serde_json::from_str(body).context("bybit response")?;
    // 10006: too many visits; 10018: over the IP limit.
    if matches!(env.ret_code, 10006 | 10018) {
        bail!(RateLimited(format!(
            "retCode {}: {}",
            env.ret_code, env.ret_msg
        )));
    }
    if env.ret_code != 0 {
        bail!("bybit retCode {}: {}", env.ret_code, env.ret_msg);
    }
    Ok(env.result.map(RawValue::get).unwrap_or("null"))
}

async fn get(http: &reqwest::Client, path: &str) -> anyhow::Result<String> {
    read(http.get(format!("{REST}{path}")), path).await
}

async fn read(req: reqwest::RequestBuilder, path: &str) -> anyhow::Result<String> {
    let resp = req.send().await?;
    let status = resp.status();
    if matches!(status.as_u16(), 403 | 429) {
        bail!(RateLimited(format!("{path}: HTTP {status}")));
    }
    let body = resp.text().await?;
    if !status.is_success() {
        bail!("bybit {path}: HTTP {status}");
    }
    Ok(result(&body)?.to_owned())
}

/// Every linear ticker (price, funding, open interest, 24h volume) as one
/// raw `result` object.
pub async fn tickers(http: &reqwest::Client) -> anyhow::Result<String> {
    get(http, "/v5/market/tickers?category=linear").await
}

/// One symbol's order book, `levels` a side, as the raw `result`.
pub async fn orderbook(
    http: &reqwest::Client,
    symbol: &str,
    levels: usize,
) -> anyhow::Result<String> {
    let symbol = urlencode(symbol);
    let path = format!("/v5/market/orderbook?category=linear&symbol={symbol}&limit={levels}");
    read(
        http.get(format!("{REST}{path}")).timeout(BOOK_TIMEOUT),
        &path,
    )
    .await
}

/// The raw instrument pages and the perpetuals that are trading.
pub struct Instruments {
    pub pages: Vec<String>,
    pub perps: Vec<String>,
}

#[derive(Deserialize)]
struct Page {
    list: Vec<Instrument>,
    #[serde(rename = "nextPageCursor", default)]
    next: String,
}

#[derive(Deserialize)]
struct Instrument {
    symbol: String,
    status: String,
    #[serde(rename = "contractType")]
    contract_type: String,
}

fn parse_page(raw: &str, perps: &mut Vec<String>) -> anyhow::Result<Option<String>> {
    let page: Page = serde_json::from_str(raw).context("instruments page")?;
    perps.extend(
        page.list
            .into_iter()
            .filter(|i| i.status == "Trading" && i.contract_type == "LinearPerpetual")
            .map(|i| i.symbol),
    );
    Ok(Some(page.next).filter(|c| !c.is_empty()))
}

pub async fn instruments(http: &reqwest::Client) -> anyhow::Result<Instruments> {
    let mut out = Instruments {
        pages: Vec::new(),
        perps: Vec::new(),
    };
    let mut cursor: Option<String> = None;
    loop {
        let mut path = "/v5/market/instruments-info?category=linear&limit=1000".to_owned();
        if let Some(c) = &cursor {
            path.push_str("&cursor=");
            path.push_str(&urlencode(c));
        }
        let raw = get(http, &path).await?;
        cursor = parse_page(&raw, &mut out.perps)?;
        out.pages.push(raw);
        if cursor.is_none() || out.pages.len() >= 10 {
            break;
        }
    }
    out.perps.sort();
    out.perps.dedup();
    Ok(out)
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn liquidation_topics(perps: &[String]) -> Vec<String> {
    perps
        .iter()
        .map(|s| format!("allLiquidation.{s}"))
        .collect()
}

#[derive(Deserialize)]
struct Push<'a> {
    #[serde(borrow)]
    topic: &'a str,
    #[serde(borrow)]
    data: &'a RawValue,
}

/// What identifies a pushed message across connections: its topic and data,
/// without the push time, which each connection may stamp on its own.
/// Unparsable text is its own key.
pub fn message_key(text: &str) -> String {
    match serde_json::from_str::<Push>(text) {
        Ok(p) => format!("{}|{}", p.topic, p.data.get()),
        Err(_) => text.to_owned(),
    }
}

/// A pushed data message, as opposed to a subscribe or ping reply.
fn is_data(text: &str) -> bool {
    text.contains("\"topic\"")
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    success: Option<bool>,
    #[serde(default)]
    ret_msg: String,
    #[serde(default)]
    op: String,
}

/// Subscribes `topics` on one connection and hands every data message to
/// `on_data` until the link fails. Returns only with an error.
pub async fn stream(
    url: &str,
    topics: &[String],
    mut on_data: impl FnMut(&str),
) -> anyhow::Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .context("connect")?;
    let (mut tx, mut rx) = ws.split();
    for chunk in topics.chunks(SUBSCRIBE_CHUNK) {
        let req = serde_json::json!({ "op": "subscribe", "args": chunk });
        tx.send(Message::Text(req.to_string().into())).await?;
    }
    let mut ping = tokio::time::interval(PING_EVERY);
    loop {
        tokio::select! {
            _ = ping.tick() => {
                tx.send(Message::Text(r#"{"op":"ping"}"#.into())).await?;
            }
            next = tokio::time::timeout(READ_TIMEOUT, rx.next()) => {
                let msg = match next {
                    Err(_) => bail!("no message for {}s", READ_TIMEOUT.as_secs()),
                    Ok(None) => bail!("closed by the server"),
                    Ok(Some(m)) => m?,
                };
                match msg {
                    Message::Text(t) if is_data(&t) => on_data(&t),
                    Message::Text(t) => {
                        if let Ok(r) = serde_json::from_str::<Reply>(&t)
                            && r.success == Some(false)
                        {
                            tracing::warn!(op = r.op, msg = r.ret_msg, "bybit ws request refused");
                        }
                    }
                    Message::Close(f) => bail!("closed by the server: {f:?}"),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_unwraps_or_reports_the_ret_code() {
        assert_eq!(
            result(r#"{"retCode":0,"retMsg":"OK","result":{"list":[]}}"#).unwrap(),
            r#"{"list":[]}"#
        );
        let err = result(r#"{"retCode":10006,"retMsg":"Too many visits!"}"#).unwrap_err();
        assert!(err.to_string().contains("10006"));
        assert!(err.is::<RateLimited>());
        let err = result(r#"{"retCode":10001,"retMsg":"params error"}"#).unwrap_err();
        assert!(!err.is::<RateLimited>());
    }

    #[test]
    fn pages_keep_trading_perpetuals_and_the_cursor() {
        let mut perps = Vec::new();
        let raw = r#"{"category":"linear","list":[
            {"symbol":"BTCUSDT","status":"Trading","contractType":"LinearPerpetual"},
            {"symbol":"BTC-26DEC26","status":"Trading","contractType":"LinearFutures"},
            {"symbol":"OLDUSDT","status":"Closed","contractType":"LinearPerpetual"}],
            "nextPageCursor":"abc=="}"#;
        assert_eq!(
            parse_page(raw, &mut perps).unwrap().as_deref(),
            Some("abc==")
        );
        assert_eq!(perps, ["BTCUSDT"]);
        let last = r#"{"list":[],"nextPageCursor":""}"#;
        assert_eq!(parse_page(last, &mut perps).unwrap(), None);
        assert_eq!(urlencode("a+b=="), "a%2Bb%3D%3D");
    }

    #[test]
    fn the_message_key_ignores_the_push_time() {
        let a = r#"{"topic":"allLiquidation.A","type":"snapshot","ts":1,"data":[{"T":5,"s":"A"}]}"#;
        let b = r#"{"topic":"allLiquidation.A","type":"snapshot","ts":2,"data":[{"T":5,"s":"A"}]}"#;
        let c = r#"{"topic":"allLiquidation.A","type":"snapshot","ts":2,"data":[{"T":6,"s":"A"}]}"#;
        assert_eq!(message_key(a), message_key(b));
        assert_ne!(message_key(b), message_key(c));
        assert_eq!(message_key("x"), "x");
    }

    #[test]
    fn only_topic_messages_are_data() {
        assert!(is_data(
            r#"{"topic":"allLiquidation.BTCUSDT","type":"snapshot","ts":1,"data":[]}"#
        ));
        assert!(!is_data(r#"{"success":true,"ret_msg":"pong","op":"ping"}"#));
        assert_eq!(
            liquidation_topics(&["ETHUSDT".into()]),
            ["allLiquidation.ETHUSDT"]
        );
    }
}
