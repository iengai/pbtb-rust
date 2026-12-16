//! Funding-rate history and risk-limit tables for backtests.
//!
//! Funding is stored as `<dir>/<SYMBOL>.csv` with rows `ts,rate` (ms, rate
//! per settlement), oldest first. Risk limits are Bybit's
//! `/v5/market/risk-limit` rows saved as one JSON list; the table is today's,
//! so a backtest applies the current tiers to the past.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::sleep;

use anyhow::{Context, Result, bail};
use engine_core::domain::market::{MarginTier, Ms};
use serde_json::Value;

use crate::fetch::{BybitKlines, get_v5};

/// `<dir>/<SYMBOL>.csv` funding settlements.
pub struct FundingStore {
    dir: PathBuf,
}

impl FundingStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, symbol: &str) -> PathBuf {
        self.dir.join(format!("{symbol}.csv"))
    }

    /// Settlements sorted by `ts`; empty for a symbol not stored.
    pub fn rates(&self, symbol: &str) -> Result<Vec<(Ms, f64)>> {
        let path = self.path(symbol);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let mut out = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with("ts") {
                continue;
            }
            let (ts, rate) = line
                .split_once(',')
                .with_context(|| format!("{}:{}: expected ts,rate", path.display(), n + 1))?;
            out.push((ts.trim().parse()?, rate.trim().parse()?));
        }
        out.sort_by_key(|r| r.0);
        out.dedup_by_key(|r| r.0);
        Ok(out)
    }

    /// Adds `new` to the symbol's file; returns how many settlements were new.
    pub fn merge(&self, symbol: &str, new: &[(Ms, f64)]) -> Result<usize> {
        let mut all = self.rates(symbol)?;
        let before = all.len();
        all.extend_from_slice(new);
        all.sort_by_key(|r| r.0);
        all.dedup_by_key(|r| r.0);
        let added = all.len() - before;
        if added == 0 {
            return Ok(0);
        }
        fs::create_dir_all(&self.dir)?;
        let mut text = String::from("ts,rate\n");
        for (ts, rate) in &all {
            text.push_str(&format!("{ts},{rate}\n"));
        }
        let path = self.path(symbol);
        let tmp = path.with_extension("csv.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(added)
    }

    /// Every stored symbol's settlements with `start <= ts < end`.
    pub fn load(
        &self,
        symbols: &[String],
        start: Ms,
        end: Ms,
    ) -> Result<BTreeMap<String, Vec<(Ms, f64)>>> {
        let mut out = BTreeMap::new();
        for s in symbols {
            let rates: Vec<(Ms, f64)> = self
                .rates(s)?
                .into_iter()
                .filter(|r| (start..end).contains(&r.0))
                .collect();
            if !rates.is_empty() {
                out.insert(s.clone(), rates);
            }
        }
        Ok(out)
    }
}

/// Settlements from one `/v5/market/funding/history` reply.
pub fn parse_funding_page(v: &Value) -> Result<Vec<(Ms, f64)>> {
    let Some(list) = v["result"]["list"].as_array() else {
        bail!("no result.list");
    };
    list.iter()
        .map(|r| {
            let ts = r["fundingRateTimestamp"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .with_context(|| format!("bad fundingRateTimestamp in {r}"))?;
            let rate = r["fundingRate"]
                .as_str()
                .and_then(|t| t.parse().ok())
                .with_context(|| format!("bad fundingRate in {r}"))?;
            Ok((ts, rate))
        })
        .collect()
}

/// Downloads `symbol`'s settlements with `start <= ts < end`, newest pages
/// first (the endpoint pages backwards from `endTime`, 200 per reply).
pub fn fetch_funding(
    client: &BybitKlines,
    symbol: &str,
    start: Ms,
    end: Ms,
) -> Result<Vec<(Ms, f64)>> {
    let mut out = Vec::new();
    let mut hi = end - 1;
    while hi >= start {
        let url = format!(
            "{}/v5/market/funding/history?category=linear&symbol={symbol}&startTime={start}&endTime={hi}&limit=200",
            client.base_url
        );
        let page = parse_funding_page(&get_v5(client, &url)?)?;
        let Some(oldest) = page.iter().map(|r| r.0).min() else {
            break;
        };
        out.extend(page.into_iter().filter(|r| (start..end).contains(&r.0)));
        hi = oldest - 1;
        sleep(client.pause);
    }
    out.sort_by_key(|r| r.0);
    out.dedup_by_key(|r| r.0);
    Ok(out)
}

/// Fetches what `store` lacks in `[start, end)`: before its first
/// settlement and after its last (all of it when empty); returns the number
/// added. Gaps between stored settlements are not looked for.
pub fn fill_funding(
    store: &FundingStore,
    client: &BybitKlines,
    symbol: &str,
    start: Ms,
    end: Ms,
) -> Result<usize> {
    let have = store.rates(symbol)?;
    let spans = match (have.first(), have.last()) {
        (Some(first), Some(last)) => {
            vec![(start, first.0.min(end)), ((last.0 + 1).max(start), end)]
        }
        _ => vec![(start, end)],
    };
    let mut new = Vec::new();
    for (lo, hi) in spans {
        if lo < hi {
            new.extend(fetch_funding(client, symbol, lo, hi)?);
        }
    }
    store.merge(symbol, &new)
}

/// Every linear risk-limit row (paged by cursor).
pub fn fetch_risk_limits(client: &BybitKlines) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut cursor = String::new();
    loop {
        let url = format!(
            "{}/v5/market/risk-limit?category=linear&cursor={}",
            client.base_url,
            encode(&cursor)
        );
        let v = get_v5(client, &url)?;
        let Some(list) = v["result"]["list"].as_array() else {
            bail!("risk-limit: no result.list");
        };
        rows.extend(list.iter().cloned());
        cursor = v["result"]["nextPageCursor"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if cursor.is_empty() {
            break;
        }
        sleep(client.pause);
    }
    Ok(rows)
}

/// Percent-encodes everything but unreserved URL characters.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Tier tables per symbol from saved risk-limit rows, ascending by limit.
pub fn load_risk_limits(path: &Path) -> Result<BTreeMap<String, Vec<MarginTier>>> {
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let v: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let Some(rows) = v.as_array() else {
        bail!("{}: expected a list of risk-limit rows", path.display());
    };
    let num = |r: &Value, k: &str| -> Option<f64> {
        match &r[k] {
            Value::String(s) => s.parse().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    };
    let mut out: BTreeMap<String, Vec<MarginTier>> = BTreeMap::new();
    for r in rows {
        let (Some(symbol), Some(risk_limit), Some(mmr)) = (
            r["symbol"].as_str(),
            num(r, "riskLimitValue"),
            num(r, "maintenanceMargin"),
        ) else {
            bail!("{}: malformed risk-limit row {r}", path.display());
        };
        out.entry(symbol.to_string()).or_default().push(MarginTier {
            risk_limit,
            mmr,
            mm_deduction: num(r, "mmDeduction").unwrap_or(0.0),
        });
    }
    for tiers in out.values_mut() {
        tiers.sort_by(|a, b| a.risk_limit.total_cmp(&b.risk_limit));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_a_funding_page() {
        let v = json!({"retCode": 0, "result": {"list": [
            {"symbol": "A", "fundingRate": "0.0001", "fundingRateTimestamp": "1700000000000"},
            {"symbol": "A", "fundingRate": "-0.00025", "fundingRateTimestamp": "1699971200000"}
        ]}});
        assert_eq!(
            parse_funding_page(&v).unwrap(),
            vec![(1_700_000_000_000, 0.0001), (1_699_971_200_000, -0.00025)]
        );
    }

    #[test]
    fn store_merges_and_loads_a_window() {
        let dir = std::env::temp_dir().join(format!("pbtb-funding-{}", std::process::id()));
        let s = FundingStore::new(&dir);
        assert_eq!(s.merge("A", &[(10, 0.1), (20, 0.2)]).unwrap(), 2);
        assert_eq!(s.merge("A", &[(20, 0.2), (30, -0.3)]).unwrap(), 1);
        assert_eq!(
            s.rates("A").unwrap(),
            vec![(10, 0.1), (20, 0.2), (30, -0.3)]
        );
        let got = s.load(&["A".into(), "B".into()], 15, 30).unwrap();
        assert_eq!(got, BTreeMap::from([("A".to_string(), vec![(20, 0.2)])]));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn risk_limits_become_sorted_tiers() {
        let dir = std::env::temp_dir().join(format!("pbtb-risk-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("risk.json");
        fs::write(
            &path,
            json!([
                {"symbol": "A", "riskLimitValue": "50000", "maintenanceMargin": "0.02", "mmDeduction": "250"},
                {"symbol": "A", "riskLimitValue": "25000", "maintenanceMargin": "0.01", "mmDeduction": ""}
            ])
            .to_string(),
        )
        .unwrap();
        let t = &load_risk_limits(&path).unwrap()["A"];
        assert_eq!(
            t[0],
            MarginTier {
                risk_limit: 25000.0,
                mmr: 0.01,
                mm_deduction: 0.0
            }
        );
        assert_eq!(t[1].mm_deduction, 250.0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
