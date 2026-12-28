//! The live trader against an exchange in memory that fills what the test
//! says it fills.

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;

use super::*;

const SYM: &str = "AUSDT";
const UNIFIED: &str = "A/USDT:USDT";
/// 2026-01-01T00:00Z, a five-minute mark.
const T0: Ms = 1_767_225_600_000;

#[derive(Default)]
struct Book {
    balance: f64,
    positions: Vec<ex::Position>,
    orders: Vec<ex::OpenOrder>,
    /// Conditional stops waiting for their trigger.
    stops: Vec<ex::OpenStop>,
    fills: Vec<ex::Fill>,
    /// Every create and cancel, in order.
    log: Vec<String>,
    refuse: Option<ExchangeError>,
    /// Fills `(id, qty, ts)` right after the open orders are read.
    after_orders: Option<(&'static str, f64, Ms)>,
    /// Lists no executions, as an exchange that is late with them.
    late: bool,
    next: u64,
}

#[derive(Default)]
struct Fake(Mutex<Book>);

impl Fake {
    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.0.lock().unwrap()
    }

    /// Fills `qty` of the open order whose id starts with `id`.
    fn fill(&self, id: &str, qty: f64, ts: Ms) {
        let mut b = self.book();
        let i = b
            .orders
            .iter()
            .position(|o| o.client_id.as_deref().unwrap().starts_with(id))
            .unwrap_or_else(|| panic!("no order {id}: {:?}", b.orders));
        let mut o = b.orders[i].clone();
        b.execute(&o, qty, o.price, ts);
        o.qty -= qty;
        if o.qty < 1e-9 {
            b.orders.remove(i);
        } else {
            b.orders[i] = o;
        }
    }
}

impl Fake {
    /// The stop of `pside` triggers and fills whole at `price`.
    fn trigger(&self, pside: ex::PositionSide, price: f64, ts: Ms) {
        let mut b = self.book();
        let i = b.stops.iter().position(|s| s.pside == pside).unwrap();
        let s = b.stops.remove(i);
        let o = ex::OpenOrder {
            id: s.id,
            client_id: s.client_id,
            symbol: s.symbol,
            side: s.side,
            pside: s.pside,
            qty: s.qty,
            price,
            reduce_only: true,
            created_ms: None,
        };
        b.execute(&o, o.qty, price, ts);
    }
}

impl Book {
    fn execute(&mut self, o: &ex::OpenOrder, qty: f64, price: f64, ts: Ms) {
        self.next += 1;
        self.fills.push(ex::Fill {
            id: format!("exec{}", self.next),
            order_id: o.id.clone(),
            client_id: o.client_id.clone(),
            symbol: o.symbol.clone(),
            side: o.side,
            pside: o.pside,
            qty,
            price,
            fee: 0.0,
            is_maker: true,
            timestamp_ms: ts as u64,
        });
        let opening = (o.pside == ex::PositionSide::Long) == (o.side == ex::Side::Buy);
        let signed = if opening { qty } else { -qty };
        match self.positions.iter_mut().find(|p| p.pside == o.pside) {
            Some(p) => {
                if signed > 0.0 {
                    p.entry_price = (p.entry_price * p.size + price * qty) / (p.size + qty);
                }
                p.size += signed;
            }
            None => self.positions.push(ex::Position {
                pside: o.pside,
                ..position(qty, price)
            }),
        }
        self.positions.retain(|p| p.size > 1e-9);
    }
}

fn position(size: f64, price: f64) -> ex::Position {
    ex::Position {
        symbol: UNIFIED.into(),
        pside: ex::PositionSide::Long,
        size,
        entry_price: price,
        leverage: None,
        margin_mode: None,
        updated_ms: None,
    }
}

#[async_trait]
impl ExchangeClient for Fake {
    async fn load_markets(&self) -> Result<Vec<MarketSpec>, ExchangeError> {
        Ok(vec![MarketSpec {
            symbol: UNIFIED.into(),
            id: SYM.into(),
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
        }])
    }
    async fn fetch_balance(&self) -> Result<ex::Balance, ExchangeError> {
        let total = self.book().balance;
        Ok(ex::Balance {
            total_usdt: total,
            available_usdt: total,
            account_type: "UNIFIED".into(),
        })
    }
    async fn fetch_positions(&self) -> Result<Vec<ex::Position>, ExchangeError> {
        Ok(self.book().positions.clone())
    }
    async fn fetch_open_orders(&self) -> Result<Vec<ex::OpenOrder>, ExchangeError> {
        // As Bybit, the conditional orders too, without a price.
        let mut orders = self.book().orders.clone();
        orders.extend(self.book().stops.iter().map(|s| ex::OpenOrder {
            id: s.id.clone(),
            client_id: s.client_id.clone(),
            symbol: s.symbol.clone(),
            side: s.side,
            pside: s.pside,
            qty: s.qty,
            price: 0.0,
            reduce_only: true,
            created_ms: None,
        }));
        let fill = self.book().after_orders.take();
        if let Some((id, qty, ts)) = fill {
            self.fill(id, qty, ts);
        }
        Ok(orders)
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
        start_ms: Option<u64>,
        _: Option<u64>,
    ) -> Result<Vec<ex::Fill>, ExchangeError> {
        if self.book().late {
            return Ok(Vec::new());
        }
        let from = start_ms.unwrap_or(0);
        let fills = self.book().fills.clone();
        Ok(fills
            .into_iter()
            .filter(|f| f.timestamp_ms >= from)
            .collect())
    }
    async fn fetch_closed_pnl(
        &self,
        _: Option<u64>,
        _: Option<u64>,
    ) -> Result<Vec<ex::ClosedPnl>, ExchangeError> {
        unimplemented!()
    }
    async fn create_orders(&self, orders: &[ex::NewOrder]) -> Vec<ex::OrderResult<ex::OpenOrder>> {
        let mut b = self.book();
        orders
            .iter()
            .map(|o| {
                let tag = o.client_id.split('-').nth(1).unwrap().to_string();
                b.log.push(format!("{tag} {} @ {}", o.qty, o.price));
                if let Some(e) = &b.refuse {
                    return Err(e.clone());
                }
                b.next += 1;
                let open = ex::OpenOrder {
                    id: format!("order{}", b.next),
                    client_id: Some(o.client_id.clone()),
                    symbol: o.symbol.clone(),
                    side: o.side,
                    pside: o.pside,
                    qty: o.qty,
                    price: o.price,
                    reduce_only: o.reduce_only,
                    created_ms: None,
                };
                b.orders.push(open.clone());
                Ok(open)
            })
            .collect()
    }
    async fn cancel_orders(
        &self,
        orders: &[(String, String)],
    ) -> Vec<ex::OrderResult<ex::CancelAck>> {
        let mut b = self.book();
        orders
            .iter()
            .map(|(id, _)| {
                let found = b.orders.iter().position(|o| &o.id == id);
                if let Some(i) = found {
                    let o = b.orders.remove(i);
                    b.log.push(format!("cancel @ {}", o.price));
                }
                let stop = b.stops.iter().position(|o| &o.id == id);
                if let Some(i) = stop {
                    let o = b.stops.remove(i);
                    b.log.push(format!("cancel ^ {}", o.trigger));
                }
                Ok(ex::CancelAck {
                    id: id.clone(),
                    already_gone: found.is_none() && stop.is_none(),
                })
            })
            .collect()
    }
    async fn create_stops(&self, stops: &[ex::NewStop]) -> Vec<ex::OrderResult<ex::OpenStop>> {
        let mut b = self.book();
        stops
            .iter()
            .map(|o| {
                b.log.push(format!("S {} ^ {}", o.qty, o.trigger));
                b.next += 1;
                let open = ex::OpenStop {
                    id: format!("stop{}", b.next),
                    client_id: Some(o.client_id.clone()),
                    symbol: o.symbol.clone(),
                    side: o.side,
                    pside: o.pside,
                    qty: o.qty,
                    trigger: o.trigger,
                };
                b.stops.push(open.clone());
                Ok(open)
            })
            .collect()
    }
    async fn fetch_stops(&self) -> Result<Vec<ex::OpenStop>, ExchangeError> {
        Ok(self.book().stops.clone())
    }
    async fn set_hedge_mode(&self) -> Result<(), ExchangeError> {
        self.book().log.push("hedge".into());
        Ok(())
    }
    async fn configure_symbol(
        &self,
        _: &str,
        leverage: f64,
        _: ex::MarginMode,
    ) -> Result<(), ExchangeError> {
        self.book().log.push(format!("leverage {leverage}"));
        Ok(())
    }
}

/// Opens at five-minute marks with 10 USDT, two adds 2% apart, x2, TP 1%.
fn cfg(extra: serde_json::Value) -> StrategyConfig {
    let mut v = json!({
        "version": 1,
        "name": "t",
        "side": "long",
        "features": {},
        "universe": {"include": [SYM]},
        "score": {"terms": []},
        "entry": {"top_n": 1, "every_minute": true, "cadence_minutes": 5},
        "ladder": {
            "initial": {"quote": 10.0},
            "repeat": {"distance": 0.02, "from": "first_fill", "qty_mult": 2.0},
            "max_legs": 3
        },
        "exit": {"take_profit": 0.01},
        "risk": {"max_positions": 1}
    });
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    let cfg: StrategyConfig = serde_json::from_value(v).unwrap();
    cfg.validate().unwrap();
    cfg
}

fn exchange() -> Arc<Fake> {
    let fake = Fake::default();
    fake.book().balance = 100.0;
    Arc::new(fake)
}

async fn trader(fake: &Arc<Fake>, extra: serde_json::Value) -> LiveTrader {
    let t = LiveTrader::start(cfg(extra), fake.clone(), None, 50, T0 - HOUR_MS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    fake.book().log.clear();
    t
}

/// The minute closing at `to` trades at `price`; then one pass `late` ms
/// after it.
async fn minute(t: &mut LiveTrader, to: Ms, price: f64, late: Ms) -> Vec<Fill> {
    let bar = Candle {
        ts: to - MINUTE_MS,
        open: price,
        high: price,
        low: price,
        close: price,
        turnover: 1.0,
    };
    t.observe(&BTreeMap::from([(SYM.to_string(), vec![bar])]), to);
    pass(t, to + late).await
}

async fn pass(t: &mut LiveTrader, now: Ms) -> Vec<Fill> {
    let fills = t.sync(now).await.unwrap();
    t.act(now).await.unwrap();
    fills
}

fn log(fake: &Fake) -> Vec<String> {
    std::mem::take(&mut fake.book().log)
}

/// A trader holding its first leg, 0.1 at 100, with its orders resting.
async fn holding(fake: &Arc<Fake>, extra: serde_json::Value) -> LiveTrader {
    let mut t = trader(fake, extra).await;
    minute(&mut t, T0, 100.0, 2_000).await;
    fake.book().orders[0].price = 100.0;
    fake.fill("pbtb1-e", 0.1, T0 + 2_100);
    pass(&mut t, T0 + 2_500).await;
    t
}

#[tokio::test]
async fn opens_ladders_and_takes_profit() {
    let fake = exchange();
    let mut t = trader(&fake, json!({})).await;
    minute(&mut t, T0 - MINUTE_MS, 100.0, 2_000).await;
    assert!(log(&fake).is_empty(), "not at a mark");
    minute(&mut t, T0, 100.0, 2_000).await;
    assert_eq!(log(&fake), ["e 0.1 @ 0"]);

    fake.book().orders[0].price = 100.0;
    fake.fill("pbtb1-e", 0.1, T0 + 2_100);
    let s = pass(&mut t, T0 + 2_500).await;
    assert_eq!(s[0].reason, Reason::Entry);
    assert_eq!(log(&fake), ["p 0.1 @ 101", "a 0.2 @ 98", "a 0.4 @ 96"]);
    pass(&mut t, T0 + 5_500).await;
    assert!(log(&fake).is_empty(), "nothing to change");

    // The add moves the take-profit and leaves the last add alone.
    fake.fill("pbtb1-a", 0.2, T0 + 6_000);
    pass(&mut t, T0 + 8_500).await;
    let l = log(&fake);
    assert_eq!(l[0], "cancel @ 101");
    assert!(l[1].starts_with("p 0.3"), "{l:?}");
    assert_eq!(l.len(), 2, "{l:?}");

    // The take-profit fills; the leftover add goes.
    fake.fill("pbtb1-p", 0.3, T0 + 9_000);
    let s = pass(&mut t, T0 + 11_500).await;
    assert_eq!(s[0].reason, Reason::TakeProfit);
    assert_eq!(log(&fake), ["cancel @ 96"]);
    assert!(t.state.account.positions.is_empty());
}

#[tokio::test]
async fn an_add_filled_in_parts_is_one_leg_and_keeps_its_rest() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    log(&fake);
    fake.fill("pbtb1-a", 0.05, T0 + 3_000);
    pass(&mut t, T0 + 5_500).await;
    let l = log(&fake);
    assert_eq!(l[0], "cancel @ 101");
    assert_eq!(l.len(), 2, "only the take-profit moves: {l:?}");
    fake.fill("pbtb1-a", 0.15, T0 + 6_000);
    pass(&mut t, T0 + 8_500).await;
    let p = &t.state.account.positions[SYM];
    assert_eq!(p.legs, 2);
    assert!((p.qty - 0.3).abs() < 1e-9);
}

#[tokio::test]
async fn an_add_that_fills_between_two_reads_is_not_placed_again() {
    for part in [0.2, 0.05] {
        let fake = exchange();
        let mut t = holding(&fake, json!({})).await;
        log(&fake);
        fake.book().after_orders = Some(("pbtb1-a", part, T0 + 3_000));
        pass(&mut t, T0 + 3_100).await;
        pass(&mut t, T0 + 6_100).await;
        let l = log(&fake);
        assert!(!l.iter().any(|x| x.starts_with("a ")), "{l:?}");
        assert_eq!(t.state.account.positions[SYM].legs, 2);
    }
}

#[tokio::test]
async fn an_order_that_vanished_waits_for_its_execution() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    log(&fake);
    fake.fill("pbtb1-a", 0.2, T0 + 3_000);
    fake.book().late = true;
    let filled = std::mem::replace(&mut fake.book().positions[0], position(0.1, 100.0));
    pass(&mut t, T0 + 3_100).await;
    assert!(!t.settled() && log(&fake).is_empty());
    fake.book().positions[0] = filled;
    fake.book().late = false;
    pass(&mut t, T0 + 6_100).await;
    assert!(t.settled());
    assert_eq!(log(&fake).len(), 2, "the take-profit moves");
}

#[tokio::test]
async fn parts_of_two_adds_in_any_order_are_two_legs() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    fake.fill("pbtb1-a", 0.05, T0 + 3_000);
    pass(&mut t, T0 + 3_100).await;
    fake.fill("pbtb1-a", 0.15, T0 + 4_000);
    fake.fill("pbtb1-a", 0.4, T0 + 4_000);
    let n = fake.book().fills.len();
    fake.book().fills.swap(n - 1, n - 2);
    pass(&mut t, T0 + 6_000).await;
    let p = &t.state.account.positions[SYM];
    assert_eq!((p.legs, p.last_fill_qty), (3, 0.4));
    assert!((p.qty - 0.7).abs() < 1e-9);
}

#[tokio::test]
async fn a_position_that_grew_unexplained_takes_no_adds() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    fake.fill("pbtb1-a", 0.2, T0 + 3_000);
    fake.book().late = true;
    pass(&mut t, T0 + 4_000).await;
    log(&fake);
    pass(&mut t, T0 + 4_000 + ADOPT_AFTER_MS).await;
    let l = log(&fake);
    assert!(l.iter().any(|x| x.starts_with("p 0.3")), "{l:?}");
    assert!(!l.iter().any(|x| x.starts_with("a ")), "{l:?}");
    fake.book().late = false;
    let s = pass(&mut t, T0 + 7_000 + ADOPT_AFTER_MS).await;
    assert!(s.is_empty());
    assert!((t.state.account.positions[SYM].qty - 0.3).abs() < 1e-9);
}

#[tokio::test]
async fn an_adopted_position_restarts_the_trailing_run_only_if_it_grew() {
    let exit = json!({"exit": {
        "take_profit": 0.5,
        "trailing": {"threshold": 0.01, "retracement": 0.005}
    }});
    for (side, qty, exits) in [("pbtb1-a", 0.2, false), ("pbtb1-p", 0.04, true)] {
        let fake = exchange();
        let mut t = holding(&fake, exit.clone()).await;
        minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
        fake.book().late = true;
        let at = T0 + 2 * MINUTE_MS + 3_000;
        fake.fill(side, qty, at);
        pass(&mut t, at + 1_000).await;
        pass(&mut t, at + 1_000 + ADOPT_AFTER_MS).await;
        log(&fake);
        // The bar the add filled in: its high may be from before the add.
        let bar = Candle {
            ts: T0 + 2 * MINUTE_MS,
            open: 102.0,
            high: 102.0,
            low: 98.0,
            close: 101.0,
            turnover: 1.0,
        };
        let to = T0 + 3 * MINUTE_MS;
        t.observe(&BTreeMap::from([(SYM.to_string(), vec![bar])]), to);
        pass(&mut t, to + 2_000).await;
        let sent = log(&fake).iter().any(|x| x.starts_with("t "));
        assert_eq!(sent, exits, "{side}");
    }
}

#[tokio::test]
async fn a_restart_refuses_a_config_that_does_not_trade_what_is_held() {
    let fake = exchange();
    let t = holding(&fake, json!({})).await;
    let mut saved = t.state.clone();
    let p = saved.account.positions.remove(SYM).unwrap();
    saved.account.positions.insert("BUSDT".into(), p);
    let r = LiveTrader::start(cfg(json!({})), fake.clone(), Some(saved), 10, T0).await;
    assert!(matches!(r, Err(StartError::Refused(_))));
}

#[tokio::test]
async fn an_exit_due_in_a_minute_already_decided_leaves_the_orders() {
    let fake = exchange();
    let exit = json!({"exit": {
        "take_profit": 0.5,
        "trailing": {"threshold": 0.01, "retracement": 0.005}
    }});
    let mut t = holding(&fake, exit).await;
    minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
    log(&fake);
    // As after a restart: an older price, no new minute.
    t.prices.insert(SYM.into(), 101.0);
    pass(&mut t, T0 + 2 * MINUTE_MS + 5_000).await;
    assert!(log(&fake).is_empty());
}

#[tokio::test]
async fn an_exit_waits_for_its_own_symbol_only() {
    let fake = exchange();
    let exit = json!({"exit": {
        "take_profit": 0.5,
        "trailing": {"threshold": 0.01, "retracement": 0.005}
    }});
    let mut t = holding(&fake, exit).await;
    minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
    log(&fake);
    let bar = Candle {
        ts: T0 + 2 * MINUTE_MS,
        open: 101.0,
        high: 101.0,
        low: 101.0,
        close: 101.0,
        turnover: 1.0,
    };
    let to = T0 + 3 * MINUTE_MS;
    t.observe(&BTreeMap::from([(SYM.to_string(), vec![bar])]), to);
    t.sync(to + 2_000).await.unwrap();
    t.unsettled.insert(SYM.into());
    t.act(to + 2_000).await.unwrap();
    assert!(log(&fake).is_empty(), "its own symbol is unsettled");
    t.unsettled = BTreeSet::from(["BUSDT".to_string()]);
    t.act(to + 5_000).await.unwrap();
    assert_eq!(log(&fake).last().unwrap(), "t 0.1 @ 0");
}

#[tokio::test]
async fn a_refused_exit_is_tried_in_every_minute_it_is_due() {
    let fake = exchange();
    let exit = json!({"exit": {
        "take_profit": 0.5,
        "trailing": {"threshold": 0.01, "retracement": 0.005}
    }});
    let mut t = holding(&fake, exit).await;
    minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
    log(&fake);
    fake.book().refuse = Some(ExchangeError::Rejected {
        code: "110007".into(),
        msg: "ab not enough".into(),
    });
    for (i, late) in [(3, 2_000), (4, 4_000), (5, 1_000), (6, 5_000)] {
        let to = T0 + i * MINUTE_MS;
        minute(&mut t, to, 101.0, late).await;
        assert_eq!(log(&fake).last().unwrap(), "t 0.1 @ 0", "minute {i}");
        pass(&mut t, to + 50_000).await;
        assert_eq!(log(&fake).last().unwrap(), "t 0.1 @ 0", "minute {i}, later");
    }
}

#[tokio::test]
async fn an_exit_no_longer_due_is_given_up_after_a_minute() {
    let fake = exchange();
    let exit = json!({"intraday": {"bar_minutes": 1}, "exit": {
        "take_profit": 0.5,
        "trailing": {
            "threshold": 0.01, "retracement": 0.005,
            "threshold_on_close": true, "recent_high": {"bars": 2, "min": 0.015}
        }
    }});
    let mut t = holding(&fake, exit).await;
    minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
    log(&fake);
    fake.book().refuse = Some(ExchangeError::Rejected {
        code: "110007".into(),
        msg: "ab not enough".into(),
    });
    let due = T0 + 3 * MINUTE_MS;
    minute(&mut t, due, 101.0, 2_000).await;
    assert_eq!(log(&fake).last().unwrap(), "t 0.1 @ 0");
    pass(&mut t, due + 50_000).await;
    assert_eq!(log(&fake).last().unwrap(), "t 0.1 @ 0");
    // The high is older than two bars now.
    minute(&mut t, due + MINUTE_MS, 101.0, 5_000).await;
    let l = log(&fake);
    assert!(l.iter().all(|x| !x.starts_with('t')), "{l:?}");
}

#[tokio::test]
async fn a_held_symbol_without_a_price_keeps_its_orders() {
    let fake = exchange();
    let t = holding(&fake, json!({})).await;
    let mut t = LiveTrader::start(cfg(json!({})), fake.clone(), Some(t.state), 10, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    log(&fake);
    pass(&mut t, T0 + 10_000).await;
    assert!(log(&fake).is_empty());
}

#[tokio::test]
async fn a_late_minute_opens_nothing() {
    let fake = exchange();
    let mut t = trader(&fake, json!({})).await;
    minute(&mut t, T0, 100.0, 40_000).await;
    pass(&mut t, T0 + 43_000).await;
    assert!(log(&fake).is_empty());
}

#[tokio::test]
async fn a_minute_opens_once_when_its_order_is_refused_or_lost() {
    for e in [
        ExchangeError::Network("timeout".into()),
        ExchangeError::Rejected {
            code: "110007".into(),
            msg: "ab not enough".into(),
        },
    ] {
        let fake = exchange();
        let mut t = trader(&fake, json!({})).await;
        fake.book().refuse = Some(e);
        minute(&mut t, T0, 100.0, 2_000).await;
        pass(&mut t, T0 + 5_000).await;
        assert_eq!(log(&fake).len(), 1);
    }
}

#[tokio::test]
async fn a_refused_resting_order_waits() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    fake.book().orders.clear();
    log(&fake);
    fake.book().refuse = Some(ExchangeError::Rejected {
        code: "110007".into(),
        msg: "ab not enough".into(),
    });
    // The vanished orders are given up first.
    pass(&mut t, T0 + 10_000).await;
    let t1 = T0 + 10_000 + ADOPT_AFTER_MS;
    pass(&mut t, t1).await;
    assert_eq!(log(&fake).len(), 3);
    pass(&mut t, t1 + 3_000).await;
    assert_eq!(log(&fake), ["p 0.1 @ 101"], "a take-profit does not wait");
    pass(&mut t, t1 + REFUSED_HOLD_MS).await;
    assert_eq!(log(&fake).len(), 3);
}

#[tokio::test]
async fn a_forced_exit_cancels_first_and_is_retried() {
    let fake = exchange();
    let exit = json!({"exit": {
        "take_profit": 0.5,
        "trailing": {"threshold": 0.01, "retracement": 0.005}
    }});
    let mut t = holding(&fake, exit).await;
    minute(&mut t, T0 + 2 * MINUTE_MS, 102.0, 2_000).await;
    log(&fake);
    minute(&mut t, T0 + 3 * MINUTE_MS, 101.0, 2_000).await;
    let l = log(&fake);
    assert_eq!(l.len(), 4, "{l:?}");
    assert!(l[..3].iter().all(|x| x.starts_with("cancel")), "{l:?}");
    assert_eq!(l[3], "t 0.1 @ 0");
    // Cancelled by the exchange: sent again while the position is there.
    fake.book().orders.clear();
    pass(&mut t, T0 + 3 * MINUTE_MS + 5_000).await;
    assert!(log(&fake).is_empty(), "it may still execute");
    pass(&mut t, T0 + 3 * MINUTE_MS + 5_000 + ADOPT_AFTER_MS).await;
    assert_eq!(log(&fake), ["t 0.1 @ 0"]);
}

#[tokio::test]
async fn nothing_is_ordered_while_positions_differ_then_the_exchange_wins() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    log(&fake);
    // Liquidated: the position is gone and no trade says so.
    fake.book().positions.clear();
    let now = T0 + 10_000;
    pass(&mut t, now).await;
    assert!(!t.settled());
    assert!(log(&fake).is_empty());
    pass(&mut t, now + ADOPT_AFTER_MS).await;
    assert!(t.settled());
    assert!(t.state.account.positions.is_empty());
    assert_eq!(log(&fake).len(), 3, "its orders are cancelled");
}

#[tokio::test]
async fn an_adopted_position_does_not_count_its_late_fill_again() {
    let fake = exchange();
    let mut t = trader(&fake, json!({})).await;
    minute(&mut t, T0 + MINUTE_MS, 100.0, 2_000).await;
    fake.book().positions.push(position(0.1, 100.0));
    let now = T0 + 70_000;
    pass(&mut t, now).await;
    pass(&mut t, now + ADOPT_AFTER_MS).await;
    assert_eq!(t.state.account.positions[SYM].qty, 0.1);
    let order = ex::OpenOrder {
        id: "o".into(),
        client_id: None,
        symbol: UNIFIED.into(),
        side: ex::Side::Buy,
        pside: ex::PositionSide::Long,
        qty: 0.1,
        price: 100.0,
        reduce_only: false,
        created_ms: None,
    };
    fake.book().execute(&order, 0.1, 100.0, now);
    fake.book().positions[0].size = 0.1;
    let s = pass(&mut t, now + ADOPT_AFTER_MS + 3_000).await;
    assert!(t.settled() && s.is_empty());
    assert_eq!(t.state.account.positions[SYM].qty, 0.1);
}

#[tokio::test]
async fn orders_placed_by_hand_are_left_alone() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    let mut by_hand = fake.book().orders[0].clone();
    by_hand.id = "mine".into();
    by_hand.client_id = None;
    by_hand.price = 150.0;
    fake.book().orders.push(by_hand);
    log(&fake);
    pass(&mut t, T0 + 10_000).await;
    assert!(log(&fake).is_empty());
}

#[tokio::test]
async fn a_restart_resumes_the_ladder_and_repeats_no_fill() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    fake.fill("pbtb1-a", 0.2, T0 + 6_000);
    pass(&mut t, T0 + 8_500).await;
    let saved = serde_json::to_string(&t.state).unwrap();
    let saved = Some(serde_json::from_str(&saved).unwrap());
    let mut t = LiveTrader::start(cfg(json!({})), fake.clone(), saved, 50, T0 + MINUTE_MS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    log(&fake);
    let s = minute(&mut t, T0 + MINUTE_MS, 98.0, 2_000).await;
    assert!(t.settled() && s.is_empty());
    assert_eq!(t.state.account.positions[SYM].legs, 2);
    assert!(log(&fake).is_empty());
}

#[tokio::test]
async fn a_new_bot_needs_a_flat_account() {
    let fake = exchange();
    fake.book().positions.push(position(1.0, 100.0));
    let r = LiveTrader::start(cfg(json!({})), fake.clone(), None, 10, T0).await;
    assert!(matches!(r, Err(StartError::Refused(_))));
    assert!(log(&fake).is_empty(), "nothing on the account changed");
}

#[tokio::test]
async fn leverage_is_capped_at_the_exchange_maximum() {
    let fake = exchange();
    LiveTrader::start(cfg(json!({})), fake.clone(), None, 50, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(log(&fake), ["hedge", "leverage 20"]);
}

/// A short spike rule: opens on a jump, closes in two parts, re-adds above
/// and has a stop.
fn spike_cfg() -> StrategyConfig {
    let v = json!({
        "version": 1, "name": "s", "side": "short",
        "features": {}, "universe": {}, "score": {"terms": []},
        "entry": {"top_n": 1, "spike": {"rise": 0.2, "window_seconds": 300, "check_seconds": 2, "delay_seconds": 4}},
        "ladder": {"initial": {"balance_fraction": 0.2}, "max_legs": 1},
        "exit": {"scale_out": {"step": 0.04, "parts": 2, "readd": 0.03}, "stop_loss": 0.5, "max_hold_hours": 100},
        "risk": {"max_positions": 4}
    });
    let cfg: StrategyConfig = serde_json::from_value(v).unwrap();
    cfg.validate().unwrap();
    cfg
}

/// A spike trader short 20 at 1.0, its take-profit and stop placed.
async fn spike_short(fake: &Arc<Fake>) -> LiveTrader {
    spike_short_with(fake, spike_cfg()).await
}

/// The same, closing in four parts of 5.
async fn spike_short_in_four(fake: &Arc<Fake>) -> LiveTrader {
    let mut cfg = spike_cfg();
    cfg.exit.scale_out.as_mut().unwrap().parts = 4;
    let t = spike_short_with(fake, cfg).await;
    log(fake);
    t
}

/// [`spike_short_in_four`] with `rest_all`: the four parts rest together.
async fn spike_short_resting_four(fake: &Arc<Fake>) -> LiveTrader {
    let mut cfg = spike_cfg();
    let so = cfg.exit.scale_out.as_mut().unwrap();
    (so.parts, so.rest_all) = (4, true);
    let t = spike_short_with(fake, cfg).await;
    log(fake);
    t
}

async fn spike_short_with(fake: &Arc<Fake>, cfg: StrategyConfig) -> LiveTrader {
    let mut t = LiveTrader::start(cfg, fake.clone(), None, 3, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(log(fake), ["hedge"], "no symbol is set before it opens");
    let prices = BTreeMap::from([(SYM.to_string(), 1.0)]);
    let opened = t
        .open_spikes(&[SYM.to_string()], &prices, T0)
        .await
        .unwrap();
    assert_eq!(opened, [SYM]);
    assert_eq!(log(fake), ["leverage 3", "e 20 @ 0"]);
    fake.book().orders[0].price = 1.0;
    fake.fill("pbtb1-e", 20.0, T0 + 100);
    pass(&mut t, T0 + 500).await;
    t
}

#[tokio::test]
async fn a_spike_opens_at_the_market_with_its_parts_and_an_exchange_stop() {
    let fake = exchange();
    let mut t = spike_short(&fake).await;
    let mut l = log(&fake);
    l.sort();
    assert_eq!(l, ["S 20 ^ 1.5", "p 10 @ 0.96"]);
    pass(&mut t, T0 + 3_500).await;
    assert!(
        log(&fake).is_empty(),
        "the stop listed among the open orders stays"
    );

    // A part fills: the stop shrinks to what is held, the re-add rests.
    fake.fill("pbtb1-p", 10.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    let mut l = log(&fake);
    l.sort();
    assert_eq!(l[..3], ["S 10 ^ 1.5", "a 10 @ 1.03", "cancel ^ 1.5"]);
    assert!(l[3].starts_with("p 10 @ 0.92"), "{l:?}");

    // The stop fires: flat, the rest of the orders go.
    fake.trigger(ex::PositionSide::Short, 1.51, T0 + 7_000);
    let fills = pass(&mut t, T0 + 9_500).await;
    assert_eq!(fills[0].reason, Reason::StopLoss);
    assert!(t.state.account.positions.is_empty());
    let mut l = log(&fake);
    l.sort();
    assert_eq!(l.len(), 2, "{l:?}");
    assert!(
        l[0].starts_with("cancel @ 0.92") && l[1] == "cancel @ 1.03",
        "{l:?}"
    );
}

fn sorted_log(fake: &Fake) -> Vec<String> {
    let mut l = log(fake);
    l.sort();
    l
}

#[tokio::test]
async fn a_scale_out_part_filled_in_two_executions_is_one_part() {
    let fake = exchange();
    let mut t = spike_short_in_four(&fake).await;
    fake.fill("pbtb1-p", 2.0, T0 + 4_000);
    fake.fill("pbtb1-p", 3.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    let p = &t.state.account.positions[SYM];
    assert_eq!((p.reductions, p.reduced_qty, p.qty), (1, 5.0, 15.0));
    let l = sorted_log(&fake);
    assert!(l.iter().any(|x| x.starts_with("p 5 @ 0.92")), "{l:?}");
}

#[tokio::test]
async fn the_rest_of_a_scale_out_part_stays_until_it_is_filled() {
    let fake = exchange();
    let mut t = spike_short_in_four(&fake).await;
    fake.fill("pbtb1-p", 2.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    assert_eq!(
        sorted_log(&fake),
        ["S 18 ^ 1.5", "a 2 @ 1.03", "cancel ^ 1.5"],
        "the rest of 3 stays at 0.96 and no further part is placed"
    );

    // A restart keeps it too.
    let saved = serde_json::from_str(&serde_json::to_string(&t.state).unwrap()).unwrap();
    let mut t = LiveTrader::start(t.cfg.clone(), fake.clone(), Some(saved), 3, T0 + 7_000)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    t.prices.insert(SYM.to_string(), 1.0);
    log(&fake);
    pass(&mut t, T0 + 7_500).await;
    assert!(sorted_log(&fake).is_empty());

    fake.fill("pbtb1-p", 3.0, T0 + 8_000);
    pass(&mut t, T0 + 9_500).await;
    let p = &t.state.account.positions[SYM];
    assert_eq!((p.reductions, p.reduced_qty, p.qty), (1, 5.0, 15.0));
    let l = sorted_log(&fake);
    assert!(l.iter().any(|x| x.starts_with("p 5 @ 0.92")), "{l:?}");
}

#[tokio::test]
async fn the_rest_of_a_scale_out_part_goes_when_the_re_add_fills() {
    let fake = exchange();
    let mut t = spike_short_in_four(&fake).await;
    fake.fill("pbtb1-p", 2.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    log(&fake);
    fake.fill("pbtb1-a", 2.0, T0 + 7_000);
    pass(&mut t, T0 + 9_500).await;
    assert_eq!(t.state.account.positions[SYM].reductions, 0);
    let l = sorted_log(&fake);
    assert!(l.iter().any(|x| x == "cancel @ 0.96"), "{l:?}");
    assert_eq!(l.iter().filter(|x| x.starts_with("p 5 @")).count(), 1);
}

#[tokio::test]
async fn a_later_execution_of_the_re_add_leaves_the_part_being_filled() {
    let fake = exchange();
    let mut t = spike_short_in_four(&fake).await;
    fake.fill("pbtb1-p", 5.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    fake.fill("pbtb1-a", 2.0, T0 + 7_000);
    pass(&mut t, T0 + 9_500).await;
    fake.fill("pbtb1-p", 2.0, T0 + 10_000);
    pass(&mut t, T0 + 12_500).await;
    log(&fake);

    fake.fill("pbtb1-a", 3.0, T0 + 13_000);
    pass(&mut t, T0 + 15_500).await;
    let l = sorted_log(&fake);
    assert!(!l.iter().any(|x| x.contains("@ 0.9")), "{l:?}");
    fake.fill("pbtb1-p", 1.0, T0 + 16_000);
    pass(&mut t, T0 + 18_500).await;
    assert_eq!(t.state.account.positions[SYM].reductions, 1);
}

#[tokio::test]
async fn a_scale_out_part_cancelled_after_a_part_of_it_filled_gives_way_to_the_next() {
    let fake = exchange();
    let mut t = spike_short_in_four(&fake).await;
    fake.fill("pbtb1-p", 2.0, T0 + 4_000);
    pass(&mut t, T0 + 6_500).await;
    log(&fake);
    fake.book()
        .orders
        .retain(|o| !o.client_id.as_deref().unwrap().starts_with("pbtb1-p"));
    pass(&mut t, T0 + 9_500).await;
    pass(&mut t, T0 + 9_500 + ADOPT_AFTER_MS).await;
    let l = sorted_log(&fake);
    assert!(l.iter().any(|x| x.starts_with("p 6 @ 0.92")), "{l:?}");
}

/// The open take-profits as `(qty, price in cents)`, nearest first.
fn take_profits(fake: &Fake) -> Vec<(f64, i64)> {
    let mut l: Vec<(f64, i64)> = fake
        .book()
        .orders
        .iter()
        .filter(|o| o.client_id.as_deref().unwrap().starts_with("pbtb1-p"))
        .map(|o| (o.qty, (o.price * 100.0).round() as i64))
        .collect();
    l.sort_by_key(|&(_, p)| -p);
    l
}

#[tokio::test]
async fn every_part_rests_at_once_and_a_fall_through_two_leaves_the_others() {
    let fake = exchange();
    let mut t = spike_short_resting_four(&fake).await;
    assert_eq!(
        take_profits(&fake),
        [(5.0, 96), (5.0, 92), (5.0, 88), (5.0, 84)]
    );

    // The second part fills only in part, between the same two passes.
    fake.fill("pbtb1-p", 5.0, T0 + 4_000);
    fake.fill("pbtb1-p", 2.0, T0 + 4_100);
    pass(&mut t, T0 + 6_500).await;
    let p = &t.state.account.positions[SYM];
    assert_eq!((p.reductions, p.reduced_qty, p.qty), (2, 7.0, 13.0));
    assert_eq!(
        sorted_log(&fake),
        ["S 13 ^ 1.5", "a 7 @ 1.03", "cancel ^ 1.5"]
    );
    assert_eq!(take_profits(&fake), [(3.0, 92), (5.0, 88), (5.0, 84)]);

    // Every remaining part fills: flat, the re-add and the stop are cancelled.
    for qty in [3.0, 5.0, 5.0] {
        fake.fill("pbtb1-p", qty, T0 + 7_000);
    }
    pass(&mut t, T0 + 9_500).await;
    assert!(t.state.account.positions.is_empty());
    assert_eq!(sorted_log(&fake), ["cancel @ 1.03", "cancel ^ 1.5"]);
}

#[tokio::test]
async fn a_re_add_replaces_every_part_at_the_new_average() {
    let fake = exchange();
    let mut t = spike_short_resting_four(&fake).await;
    for _ in 0..2 {
        fake.fill("pbtb1-p", 5.0, T0 + 4_000);
    }
    pass(&mut t, T0 + 6_500).await;
    log(&fake);
    // 10 at 1.0 and 10 at 1.03: the average is 1.015.
    fake.fill("pbtb1-a", 10.0, T0 + 7_000);
    pass(&mut t, T0 + 9_500).await;
    assert_eq!(t.state.account.positions[SYM].qty, 20.0);
    let l = sorted_log(&fake);
    assert!(
        l.contains(&"cancel @ 0.88".into()) && l.contains(&"cancel @ 0.84".into()),
        "{l:?}"
    );
    assert_eq!(
        take_profits(&fake),
        [(5.0, 97), (5.0, 93), (5.0, 89), (5.0, 85)]
    );
}

#[tokio::test]
async fn a_restart_with_rest_all_places_the_other_parts_beside_the_one_resting() {
    let fake = exchange();
    let mut t = spike_short_resting_four(&fake).await;
    let mut parts = 0;
    fake.book().orders.retain(|o| {
        parts += usize::from(o.client_id.as_deref().unwrap().starts_with("pbtb1-p"));
        parts <= 1
    });
    let saved = serde_json::from_str(&serde_json::to_string(&t.state).unwrap()).unwrap();
    t = LiveTrader::start(t.cfg.clone(), fake.clone(), Some(saved), 3, T0 + 7_000)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    t.prices.insert(SYM.to_string(), 1.0);
    log(&fake);
    pass(&mut t, T0 + 7_500).await;
    assert_eq!(
        take_profits(&fake),
        [(5.0, 96), (5.0, 92), (5.0, 88), (5.0, 84)]
    );
    assert!(!log(&fake).iter().any(|x| x.starts_with("cancel")));
}

#[tokio::test]
async fn a_restart_without_rest_all_cancels_the_parts_after_the_nearest() {
    // With nothing filled, and with the nearest part filled only in part.
    for filled in [0.0, 2.0] {
        let fake = exchange();
        let mut t = spike_short_resting_four(&fake).await;
        if filled > 0.0 {
            fake.fill("pbtb1-p", filled, T0 + 4_000);
            pass(&mut t, T0 + 6_500).await;
        }
        let mut cfg = t.cfg.clone();
        cfg.exit.scale_out.as_mut().unwrap().rest_all = false;
        let saved = serde_json::from_str(&serde_json::to_string(&t.state).unwrap()).unwrap();
        t = LiveTrader::start(cfg, fake.clone(), Some(saved), 3, T0 + 7_000)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        t.prices.insert(SYM.to_string(), 1.0);
        pass(&mut t, T0 + 7_500).await;
        if filled > 0.0 {
            let rest = 5.0 - filled;
            assert_eq!(take_profits(&fake).len(), 4, "nothing moves yet");
            fake.fill("pbtb1-p", rest, T0 + 8_000);
            pass(&mut t, T0 + 9_500).await;
            assert_eq!(take_profits(&fake), [(5.0, 92)]);
        } else {
            assert_eq!(take_profits(&fake), [(5.0, 96)]);
        }
    }
}

#[tokio::test]
async fn a_price_past_the_stop_with_the_position_still_held_is_closed_at_the_market() {
    let fake = exchange();
    let mut t = spike_short(&fake).await;
    log(&fake);
    let past = BTreeMap::from([(SYM.to_string(), 1.6)]);
    t.on_prices(&past);
    pass(&mut t, T0 + 3_500).await;
    assert!(log(&fake).is_empty(), "the exchange's stop gets its moment");
    pass(&mut t, T0 + 8_500).await;
    let l = log(&fake);
    assert!(l.contains(&"s 20 @ 0".to_string()), "{l:?}");
    assert!(l.contains(&"cancel @ 0.96".to_string()), "{l:?}");
}

#[tokio::test]
async fn a_spike_opens_nothing_while_the_exchange_differs() {
    let fake = exchange();
    let mut t = LiveTrader::start(spike_cfg(), fake.clone(), None, 3, T0)
        .await
        .unwrap();
    fake.book().positions.push(ex::Position {
        pside: ex::PositionSide::Short,
        ..position(1.0, 1.0)
    });
    t.sync(T0).await.unwrap();
    log(&fake);
    let prices = BTreeMap::from([(SYM.to_string(), 1.0)]);
    let opened = t
        .open_spikes(&[SYM.to_string()], &prices, T0)
        .await
        .unwrap();
    assert!(opened.is_empty() && log(&fake).is_empty());
}

#[test]
fn refuses_what_it_cannot_place() {
    assert_eq!(unsupported(&cfg(json!({}))), None);
    assert_eq!(unsupported(&spike_cfg()), None);
    let stop = json!({"exit": {"take_profit": 0.01, "stop_loss": 0.1}});
    assert_eq!(unsupported(&cfg(stop)), None);
    let mut whole = cfg(json!({}));
    whole.universe.include = None;
    assert!(unsupported(&whole).is_some());
    let pullback = json!({"entry": {"top_n": 1, "every_minute": true, "pullback": 0.01}});
    assert!(unsupported(&cfg(pullback)).is_some());
}

#[tokio::test]
async fn a_stop_the_config_no_longer_places_is_cancelled() {
    let fake = exchange();
    let mut t = holding(&fake, json!({})).await;
    log(&fake);
    for (n, symbol) in [SYM, "OTHERUSDT"].into_iter().enumerate() {
        fake.book().stops.push(ex::OpenStop {
            id: format!("old{n}"),
            client_id: Some(format!("pbtb1-S-1-{n}")),
            symbol: symbol.into(),
            side: ex::Side::Sell,
            pside: ex::PositionSide::Long,
            qty: 0.1,
            trigger: 50.0,
        });
    }
    pass(&mut t, T0 + 5_500).await;
    assert_eq!(log(&fake), ["cancel ^ 50", "cancel ^ 50"]);
    assert!(fake.book().stops.is_empty());
}
