//! Passes over an account in memory and a local server that has prices but
//! no bars.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;

use async_trait::async_trait;
use engine_core::domain::strategy::StrategyConfig;
use engine_live::store::MemoryStore;
use pb_exchange_bybit as ex;
use pb_exchange_bybit::MarketSpec;
use serde_json::json;

use super::*;

/// Enough symbols that the start's reads, `SEED_GAP` apart, outlast a pass.
const SYMBOLS: usize = 14;

#[derive(Default)]
struct Account {
    positions: Vec<ex::Position>,
    fills: Vec<ex::Fill>,
    stops: Vec<(String, f64)>,
    market_orders: usize,
}

#[derive(Default)]
struct Fake(Mutex<Account>);

#[async_trait]
impl ExchangeClient for Fake {
    async fn load_markets(&self) -> Result<Vec<MarketSpec>, ExchangeError> {
        let market = |i: usize| MarketSpec {
            symbol: format!("C{i}/USDT:USDT"),
            id: format!("C{i}USDT"),
            qty_step: 0.01,
            price_step: 0.01,
            min_qty: 0.01,
            min_cost: 0.1,
            min_notional: None,
            contract_size: 1.0,
            max_leverage: 20.0,
            maker_fee: 0.0,
            taker_fee: 0.0,
            active: true,
            launch_ms: Some(1),
        };
        Ok((0..SYMBOLS).map(market).collect())
    }
    async fn fetch_balance(&self) -> Result<ex::Balance, ExchangeError> {
        Ok(ex::Balance {
            total_usdt: 100.0,
            available_usdt: 100.0,
            account_type: "UNIFIED".into(),
        })
    }
    async fn fetch_positions(&self) -> Result<Vec<ex::Position>, ExchangeError> {
        Ok(self.0.lock().unwrap().positions.clone())
    }
    async fn fetch_open_orders(&self) -> Result<Vec<ex::OpenOrder>, ExchangeError> {
        Ok(Vec::new())
    }
    async fn fetch_tickers(&self) -> Result<Vec<ex::Ticker>, ExchangeError> {
        unimplemented!()
    }
    async fn fetch_ohlcv(
        &self,
        _: &str,
        _: &str,
        _: Option<u64>,
        _: usize,
    ) -> Result<Vec<ex::Candle>, ExchangeError> {
        unimplemented!()
    }
    async fn fetch_fills(
        &self,
        _: Option<&str>,
        _: Option<u64>,
        _: Option<u64>,
    ) -> Result<Vec<ex::Fill>, ExchangeError> {
        Ok(self.0.lock().unwrap().fills.clone())
    }
    async fn fetch_closed_pnl(
        &self,
        _: Option<u64>,
        _: Option<u64>,
    ) -> Result<Vec<ex::ClosedPnl>, ExchangeError> {
        unimplemented!()
    }
    async fn create_orders(&self, orders: &[ex::NewOrder]) -> Vec<ex::OrderResult<ex::OpenOrder>> {
        self.0.lock().unwrap().market_orders += orders.iter().filter(|o| o.is_market()).count();
        orders
            .iter()
            .map(|_| Err(ExchangeError::NotSupported("orders".into())))
            .collect()
    }
    async fn cancel_orders(&self, _: &[(String, String)]) -> Vec<ex::OrderResult<ex::CancelAck>> {
        Vec::new()
    }
    async fn create_stops(&self, stops: &[ex::NewStop]) -> Vec<ex::OrderResult<ex::OpenStop>> {
        let mut account = self.0.lock().unwrap();
        stops
            .iter()
            .map(|o| {
                account.stops.push((o.symbol.clone(), o.qty));
                Err(ExchangeError::NotSupported("only noted".into()))
            })
            .collect()
    }
    async fn fetch_stops(&self) -> Result<Vec<ex::OpenStop>, ExchangeError> {
        Ok(Vec::new())
    }
    async fn set_hedge_mode(&self) -> Result<(), ExchangeError> {
        Ok(())
    }
    async fn configure_symbol(
        &self,
        _: &str,
        _: f64,
        _: ex::MarginMode,
    ) -> Result<(), ExchangeError> {
        Ok(())
    }
}

/// A market with C3 at 2.0 and no bars; returns its base URL.
fn market_without_bars() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request: Vec<u8> = Vec::new();
            let mut part = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut part) {
                    Ok(n) if n > 0 => request.extend(&part[..n]),
                    _ => break,
                }
            }
            let tickers = request.starts_with(b"GET /v5/market/tickers");
            let body = if tickers {
                r#"{"retCode":0,"result":{"list":[{"symbol":"C3USDT","lastPrice":"2","price24hPcnt":"0"}]}}"#
            } else {
                r#"{"retCode":0,"result":{"list":[]}}"#
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

#[tokio::test]
async fn a_fill_during_the_starts_reads_gets_its_stop_before_they_end() {
    let cfg: StrategyConfig = serde_json::from_value(json!({
        "version": 1, "name": "s", "side": "short",
        "features": {}, "universe": {}, "score": {"terms": []},
        "entry": {"top_n": 1, "spike": {
            "rise": 0.12, "window_seconds": 540, "check_seconds": 2, "delay_seconds": 4, "minute_lows_above": 0.04,
            "max_runup": {"days": 10, "limit": 0.7}
        }},
        "ladder": {"initial": {"balance_fraction": 0.15}, "max_legs": 1},
        "exit": {"scale_out": {"step": 0.025, "parts": 2, "readd": 0.015}, "stop_loss": 0.9},
        "risk": {"max_positions": 6}
    }))
    .unwrap();
    let fake = Arc::new(Fake::default());
    let market = BybitPublic::new(&market_without_bars()).unwrap();
    let store = MemoryStore::default();
    let mut trader = LiveTrader::start(cfg, fake.clone(), None, 5, now_ms())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut desk = SpikeDesk::default();
    let mut reads = StartReads::default();
    let mut fed_to = 0;

    {
        let mut account = fake.0.lock().unwrap();
        account.positions.push(ex::Position {
            symbol: "C3/USDT:USDT".into(),
            pside: ex::PositionSide::Short,
            size: 5.0,
            entry_price: 2.0,
            leverage: None,
            margin_mode: None,
            updated_ms: None,
        });
        account.fills.push(ex::Fill {
            id: "exec1".into(),
            order_id: "order1".into(),
            client_id: Some("pbtb1-a-1-1".into()),
            symbol: "C3/USDT:USDT".into(),
            side: ex::Side::Sell,
            pside: ex::PositionSide::Short,
            qty: 5.0,
            price: 2.0,
            fee: 0.0,
            is_maker: true,
            timestamp_ms: now_ms() as u64,
        });
    }
    let pause = pass(
        &market,
        &mut trader,
        &mut desk,
        &mut reads,
        Stores {
            bot: &store,
            market: None,
        },
        HOUR_MS,
        &mut fed_to,
    )
    .await
    .unwrap();
    assert!(!desk.runup.is_read(), "one pass leaves reads to do");
    assert_eq!(pause, SOON);

    assert_eq!(trader.state.account.positions["C3USDT"].qty, 5.0);
    // Its price came with the first pass's snapshot; the second acts on it
    // before it reads on.
    pass(
        &market,
        &mut trader,
        &mut desk,
        &mut reads,
        Stores {
            bot: &store,
            market: None,
        },
        HOUR_MS,
        &mut fed_to,
    )
    .await
    .unwrap();
    assert_eq!(
        fake.0.lock().unwrap().stops,
        [("C3/USDT:USDT".to_string(), 5.0)]
    );
    while !desk.watch.is_seeded() {
        assert!(
            desk.watch.is_empty(),
            "no snapshot is watched before the end"
        );
        pass(
            &market,
            &mut trader,
            &mut desk,
            &mut reads,
            Stores {
                bot: &store,
                market: None,
            },
            HOUR_MS,
            &mut fed_to,
        )
        .await
        .unwrap();
    }
    assert_eq!(fake.0.lock().unwrap().market_orders, 0);
    assert!((0..SYMBOLS).all(|i| desk.runup.has_hours(&format!("C{i}USDT"))));
}
