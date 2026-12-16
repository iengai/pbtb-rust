use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use engine_core::domain::market::{HOUR_MS, MINUTE_MS, Ms};
use engine_core::ports::{HourlySource, Minute, MinuteSource};
use engine_data::source::STORE_COLS;
use engine_data::{
    Fetcher, InstrumentMeta, Layered, MinuteToHourly, NpyDir, PassivbotCache, fill_missing,
    missing_hours, npy, passivbot_coin, resample_hourly,
};

const DAY: Ms = 24 * HOUR_MS;

struct Tmp(PathBuf);

impl Tmp {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("engine-data-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `n` minutes from `t0`; close = base + i.
fn minutes(t0: Ms, n: usize, base: f64) -> Vec<[f64; 6]> {
    (0..n)
        .map(|i| {
            let c = base + i as f64;
            [
                (t0 + i as i64 * MINUTE_MS) as f64,
                c,
                c + 0.5,
                c - 0.5,
                c,
                1.0,
            ]
        })
        .collect()
}

fn v8_shard(path: &Path, rows: &[[f64; 6]]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    npy::write(path, 6, &rows.iter().flatten().copied().collect::<Vec<_>>()).unwrap();
}

/// passivbot v9 layout: structured `(ts <i8, o h l c bv <f4)`.
fn v9_shard(path: &Path, rows: &[[f64; 6]]) {
    let mut h = "{'descr': [('ts', '<i8'), ('o', '<f4'), ('h', '<f4'), ('l', '<f4'), ('c', '<f4'), ('bv', '<f4')], 'fortran_order': False, 'shape': (N,), }"
        .replace('N', &rows.len().to_string());
    h.push_str(&" ".repeat((64 - (10 + h.len() + 1) % 64) % 64));
    h.push('\n');
    let mut out = b"\x93NUMPY\x01\x00".to_vec();
    out.extend_from_slice(&(h.len() as u16).to_le_bytes());
    out.extend_from_slice(h.as_bytes());
    for r in rows {
        out.extend_from_slice(&(r[0] as i64).to_le_bytes());
        for v in &r[1..] {
            out.extend_from_slice(&(*v as f32).to_le_bytes());
        }
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, out).unwrap();
}

fn meta(dir: &Path, json: &str) -> InstrumentMeta {
    let p = dir.join("instruments.json");
    fs::write(&p, json).unwrap();
    InstrumentMeta::load(&p).unwrap()
}

fn store(dir: &Path, symbol: &str, hours: &[i64], close: f64) -> NpyDir {
    let s = NpyDir::new(
        dir.join("store"),
        meta(
            dir,
            &format!(r#"[{{"symbol": "{symbol}", "launchTime": "0"}}]"#),
        ),
    );
    let rows: Vec<[f64; STORE_COLS]> = hours
        .iter()
        .map(|&h| [(h * HOUR_MS) as f64, close, close, close, close, 1.0, 9.0])
        .collect();
    s.merge(symbol, &rows).unwrap();
    s
}

#[test]
fn resample_aggregates_full_hours_and_drops_partial_ones() {
    let m: Vec<Minute> = minutes(0, 97, 100.0)
        .iter()
        .map(|r| Minute {
            ts: r[0] as Ms,
            open: r[1],
            high: r[2],
            low: r[3],
            close: r[4],
            volume: r[5],
        })
        .collect();
    let h = resample_hourly(&m);
    // Hour 1 has only 37 minutes.
    assert_eq!(h.len(), 1);
    assert_eq!(
        (h[0].ts, h[0].open, h[0].high, h[0].low, h[0].close),
        (0, 100.0, 159.5, 99.5, 159.0)
    );
    assert_eq!(
        h[0].turnover,
        (0..60).map(|i| 100.0 + i as f64).sum::<f64>()
    );
}

#[test]
fn passivbot_cache_reads_both_layouts_v9_first() {
    let t = Tmp::new("pb-layouts");
    let root = &t.0;
    v9_shard(
        &root.join("caches/ohlcv/bybit/1m/AAA_USDT_USDT/1970-01-01.npy"),
        &minutes(0, 60, 1.0),
    );
    v8_shard(
        &root.join("historical_data/ohlcvs_bybit/AAA/1970-01-01.npy"),
        &minutes(0, 120, 50.0),
    );
    v8_shard(
        &root.join("historical_data/ohlcvs_bybit/BBB/1970-01-01.npy"),
        &minutes(0, 60, 100.0),
    );
    let c = PassivbotCache::new(
        root,
        "bybit",
        ["AAAUSDT", "BBBUSDT", "CCCUSDT"].map(String::from),
    );
    assert_eq!(c.symbols(), ["AAAUSDT", "BBBUSDT"]);
    let m = c.minutes("AAAUSDT").unwrap();
    assert_eq!(m.len(), 120);
    assert_eq!((m[0].open, m[60].open), (1.0, 110.0));
    assert!(c.minutes("ZZZUSDT").unwrap().is_empty());
    let ids: Vec<String> = MinuteToHourly::new(c)
        .instruments()
        .unwrap()
        .into_iter()
        .map(|i| i.symbol)
        .collect();
    assert_eq!(ids, ["AAAUSDT", "BBBUSDT"]);
}

#[test]
fn passivbot_v8_dirs_map_only_to_known_symbols() {
    let t = Tmp::new("pb-map");
    let v8 = t.0.join("historical_data/ohlcvs_bybit");
    v8_shard(&v8.join("PEPE/1970-01-01.npy"), &minutes(0, 60, 5.0));
    v8_shard(&v8.join("SHIB/1970-01-01.npy"), &minutes(0, 60, 6.0));
    v8_shard(&v8.join("BTCUSDT/1970-01-01.npy"), &minutes(0, 60, 7.0));
    v8_shard(&v8.join("ORPHAN/1970-01-01.npy"), &minutes(0, 60, 8.0));
    assert_eq!(passivbot_coin("1000PEPEUSDT"), "PEPE");
    assert_eq!(passivbot_coin("10000SATSUSDT"), "SATS");
    // SHIB is ambiguous: both SHIBUSDT and 1000SHIBUSDT exist.
    let c = PassivbotCache::new(
        &t.0,
        "bybit",
        ["1000PEPEUSDT", "SHIBUSDT", "1000SHIBUSDT", "BTCUSDT"].map(String::from),
    );
    assert_eq!(c.symbols(), ["1000PEPEUSDT", "BTCUSDT"]);
    assert_eq!(c.minutes("1000PEPEUSDT").unwrap()[0].open, 5.0);
    assert_eq!(c.minutes("BTCUSDT").unwrap()[0].open, 7.0);
    assert_eq!(c.first_ts("BTCUSDT").unwrap(), Some(0));
    assert_eq!(c.first_ts("SHIBUSDT").unwrap(), None);
}

#[test]
fn layered_first_source_wins_and_earliest_listing() {
    let t = Tmp::new("layered");
    let s = store(&t.0, "AAAUSDT", &[1, 2], 7.0);
    let root = t.0.join("pb");
    v8_shard(
        &root.join("historical_data/ohlcvs_bybit/AAA/1970-01-01.npy"),
        &minutes(0, 180, 100.0),
    );
    let src = Layered {
        sources: vec![
            Box::new(s),
            Box::new(MinuteToHourly::new(PassivbotCache::new(
                &root,
                "bybit",
                ["AAAUSDT".to_string()],
            ))),
        ],
    };
    let b = src.bars("AAAUSDT").unwrap();
    assert_eq!(
        b.iter().map(|c| c.ts).collect::<Vec<_>>(),
        [0, HOUR_MS, 2 * HOUR_MS]
    );
    assert_eq!(
        b.iter().map(|c| c.close).collect::<Vec<_>>(),
        [159.0, 7.0, 7.0]
    );
    let i = src.instruments().unwrap();
    assert_eq!((i.len(), i[0].listed_ms), (1, 0));
}

#[test]
fn missing_hours_ranges() {
    let have = [0, 1, 4, 5].map(|h| h * HOUR_MS);
    assert_eq!(
        missing_hours(&have, 0, 8 * HOUR_MS),
        [(2 * HOUR_MS, 4 * HOUR_MS), (6 * HOUR_MS, 8 * HOUR_MS)]
    );
    assert!(missing_hours(&have, 0, 2 * HOUR_MS).is_empty());
    assert_eq!(
        missing_hours(&[], HOUR_MS + 1, 3 * HOUR_MS),
        [(2 * HOUR_MS, 3 * HOUR_MS)]
    );
}

struct Fake(RefCell<Vec<(i64, i64)>>);

impl Fetcher for Fake {
    fn klines(&self, _: &str, interval_min: i64, lo: Ms, hi: Ms) -> Result<Vec<[f64; STORE_COLS]>> {
        assert_eq!(interval_min, 60);
        self.0.borrow_mut().push((lo / HOUR_MS, hi / HOUR_MS));
        Ok((lo / HOUR_MS..hi / HOUR_MS)
            .map(|h| [(h * HOUR_MS) as f64, 2.0, 2.0, 2.0, 2.0, 1.0, 9.0])
            .collect())
    }
}

#[test]
fn fill_downloads_only_what_no_source_has() {
    let t = Tmp::new("fill");
    let s = std::sync::Arc::new(store(&t.0, "AAAUSDT", &[0, 1], 1.0));
    let root = t.0.join("pb");
    // passivbot holds hours 3 and 4.
    v8_shard(
        &root.join("historical_data/ohlcvs_bybit/AAA/1970-01-01.npy"),
        &minutes(3 * HOUR_MS, 120, 1.0),
    );
    let have = Layered {
        sources: vec![
            Box::new(std::sync::Arc::clone(&s)),
            Box::new(MinuteToHourly::new(PassivbotCache::new(
                &root,
                "bybit",
                ["AAAUSDT".to_string()],
            ))),
        ],
    };
    let f = Fake(RefCell::new(Vec::new()));
    assert_eq!(
        fill_missing(&s, &have, &f, "AAAUSDT", (0, 7 * HOUR_MS), 0, DAY).unwrap(),
        3
    );
    assert_eq!(*f.0.borrow(), [(2, 3), (5, 7)]);
    let ts: Vec<Ms> = s
        .bars("AAAUSDT")
        .unwrap()
        .iter()
        .map(|c| c.ts / HOUR_MS)
        .collect();
    assert_eq!(ts, [0, 1, 2, 5, 6]);
    assert!(
        fs::read_dir(&s.dir)
            .unwrap()
            .all(|e| e.unwrap().path().extension().unwrap() == "npy")
    );
    f.0.borrow_mut().clear();
    assert_eq!(
        fill_missing(&s, &have, &f, "AAAUSDT", (0, 7 * HOUR_MS), 0, DAY).unwrap(),
        0
    );
    assert!(f.0.borrow().is_empty());
}

#[test]
fn fill_never_fetches_the_open_hour() {
    let t = Tmp::new("open-hour");
    let s = store(&t.0, "AAAUSDT", &[0], 1.0);
    let f = Fake(RefCell::new(Vec::new()));
    // 03:37: hour 3 is still open although `end` is later.
    let now = 3 * HOUR_MS + 37 * MINUTE_MS;
    assert_eq!(
        fill_missing(&s, &s, &f, "AAAUSDT", (0, 10 * HOUR_MS), 0, now).unwrap(),
        2
    );
    assert_eq!(*f.0.borrow(), [(1, 3)]);
}

#[test]
fn instrument_meta_reads_bybit_rows() {
    let t = Tmp::new("meta");
    let m = meta(
        &t.0,
        r#"[{"symbol":"AUSDT","launchTime":"5","deliveryTime":"9","contractType":"LinearPerpetual","quoteCoin":"USDT","status":"Closed"},
            {"symbol":"BUSDC","contractType":"LinearPerpetual","quoteCoin":"USDC"}]"#,
    );
    assert_eq!(
        (
            m.launch_ms("AUSDT"),
            m.delivery_ms("AUSDT"),
            m.delivery_ms("BUSDC")
        ),
        (5, 9, 0)
    );
    assert_eq!(m.usdt_perps(), ["AUSDT"]);
}

#[test]
fn lot_size_filter_gives_min_qty_and_step() {
    let dir = Tmp::new("lot-size");
    let m = meta(
        &dir.0,
        r#"[{"symbol": "A", "lotSizeFilter": {"minOrderQty": "0.1", "qtyStep": "0.01"}},
            {"symbol": "B"}]"#,
    );
    assert_eq!((m.min_qty("A"), m.qty_step("A")), (0.1, 0.01));
    assert_eq!((m.min_qty("B"), m.qty_step("B")), (0.0, 0.0));
}
