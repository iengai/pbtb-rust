//! Line 9 realized-loss memory: the account's canonical net-realized fills
//! replayed from a fixed origin through the engine's single continuous filter.
//!
//! Sources (passivbot v9.0.0): `Passivbot._get_realized_loss_memory`,
//! `_realized_memory_start_ms`, `_loss_gate_enabled`, `_unstuck_uses_realized_pnl`;
//! `live/realized_facts.py` `canonical_realized_facts`; `config/risk_memory.py`
//! `risk_memory_spans`, `risk_bootstrap_horizon_minutes`,
//! `normalize_memory_ema_span_minutes`, `unstuck_memory_required`.
//!
//! The caller owns fill coverage and readiness: when fills are unconfirmed,
//! pending, degraded or not covered from the origin, it exposes no memory
//! (`AccountState::realized_pnl_drawdown = None`) instead of calling
//! [`RealizedMemory::evaluate`].

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use super::bot_params::ConfigV9;

const PSIDES: [&str; 2] = ["long", "short"];

fn get_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| v.get(*k))
}

fn finite(v: Option<&Value>, field: &str) -> Result<f64> {
    v.and_then(Value::as_f64)
        .filter(|x| x.is_finite())
        .ok_or_else(|| anyhow!("{field} must be a finite number"))
}

fn flag(v: Option<&Value>, field: &str) -> Result<bool> {
    v.and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("{field} must be a boolean"))
}

/// `normalize_memory_ema_span_minutes`: at least one minute and small enough
/// that the engine's f32 decay still moves.
pub fn normalize_memory_span(span: f64, field: &str) -> Result<f64> {
    if !span.is_finite() {
        bail!("{field} must be a finite number");
    }
    if span < 1.0 {
        bail!("{field} must be >= 1.0 minutes");
    }
    let rounded = span as f32;
    let denominator = rounded + 1.0;
    let alpha = 2.0f32 / denominator;
    let beta = 1.0f32 - alpha;
    if alpha <= 0.0 || beta >= 1.0 {
        bail!("{field} is too large for the shared f32 decay contract");
    }
    Ok(span)
}

/// `require_loss_realization_policy`: (memory span, gate enabled).
pub fn loss_realization_policy(cfg: &ConfigV9) -> Result<(f64, bool)> {
    const PATH: &str = "bot.portfolio.risk.loss_realization";
    let policy = get_path(cfg.portfolio(), &["risk", "loss_realization"])
        .ok_or_else(|| anyhow!("{PATH} missing"))?;
    let span = normalize_memory_span(
        finite(
            policy.get("memory_ema_span_minutes"),
            &format!("{PATH}.memory_ema_span_minutes"),
        )?,
        &format!("{PATH}.memory_ema_span_minutes"),
    )?;
    let enabled = flag(
        get_path(policy, &["loss_gate", "enabled"]),
        &format!("{PATH}.loss_gate.enabled"),
    )?;
    Ok((span, enabled))
}

fn side_twel(cfg: &ConfigV9, pside: &str) -> Result<f64> {
    finite(
        get_path(
            cfg.side(pside)?,
            &["risk", "total_wallet_exposure_limit_ratio"],
        ),
        &format!("bot.{pside}.risk.total_wallet_exposure_limit_ratio"),
    )
}

/// `unstuck_memory_required`: a side with exposure whose base policy or any
/// configured coin override enables unstuck.
pub fn unstuck_memory_required(cfg: &ConfigV9) -> Result<bool> {
    let overrides = cfg
        .config()
        .get("coin_overrides")
        .and_then(Value::as_object);
    for pside in PSIDES {
        if side_twel(cfg, pside)? <= 0.0 {
            continue;
        }
        let base = flag(
            get_path(cfg.side(pside)?, &["risk", "unstuck", "enabled"]),
            &format!("bot.{pside}.risk.unstuck.enabled"),
        )?;
        let by_override = overrides.into_iter().flatten().any(|(_, patch)| {
            get_path(patch, &["bot", pside, "risk", "unstuck", "enabled"])
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        if base || by_override {
            return Ok(true);
        }
    }
    Ok(false)
}

fn bp_f64(cfg: &ConfigV9, pside: &str, key: &str, symbol: Option<&str>) -> Result<f64> {
    match cfg.bp(pside, key, symbol)? {
        Value::Null => Ok(0.0),
        Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
        v => finite(Some(&v), key),
    }
}

/// `Passivbot._unstuck_uses_realized_pnl`, over the base policy and every
/// resolved coin override.
pub fn unstuck_uses_realized_pnl(cfg: &ConfigV9) -> Result<bool> {
    let mut symbols: Vec<Option<&str>> = vec![None];
    symbols.extend(cfg.override_symbols().map(Some));
    for pside in PSIDES {
        if bp_f64(cfg, pside, "total_wallet_exposure_limit_ratio", None)? <= 0.0 {
            continue;
        }
        for &symbol in &symbols {
            if bp_f64(cfg, pside, "unstuck_enabled", symbol)? != 0.0
                && bp_f64(cfg, pside, "unstuck_loss_allowance_fraction", symbol)? > 0.0
                && bp_f64(cfg, pside, "unstuck_exposure_trigger_ratio", symbol)? > 0.0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `Passivbot._orchestrator_uses_realized_pnl`.
pub fn uses_realized_pnl(cfg: &ConfigV9) -> Result<bool> {
    Ok(loss_realization_policy(cfg)?.1 || unstuck_uses_realized_pnl(cfg)?)
}

fn hsl_enabled_span(policy: &Value, field: &str) -> Result<Option<f64>> {
    if !flag(policy.get("enabled"), &format!("{field}.enabled"))? {
        return Ok(None);
    }
    finite(
        policy.get("memory_ema_span_minutes"),
        &format!("{field}.memory_ema_span_minutes"),
    )
    .map(Some)
}

/// `risk_memory_spans`: the enabled HSL memory spans and, when the loss gate
/// or unstuck needs it, the realized-loss span; sorted and deduplicated.
pub fn risk_memory_spans(cfg: &ConfigV9) -> Result<Vec<f64>> {
    let hsl = get_path(cfg.portfolio(), &["risk", "hsl"])
        .ok_or_else(|| anyhow!("bot.portfolio.risk.hsl missing"))?;
    let scope = hsl
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("bot.portfolio.risk.hsl.scope must be a string"))?;
    let mut spans = Vec::new();
    if scope == "portfolio" {
        spans.extend(hsl_enabled_span(hsl, "bot.portfolio.risk.hsl")?);
    } else {
        for pside in PSIDES {
            let policy = get_path(cfg.side(pside)?, &["risk", "hsl"])
                .ok_or_else(|| anyhow!("bot.{pside}.risk.hsl missing"))?;
            spans.extend(hsl_enabled_span(policy, &format!("bot.{pside}.risk.hsl"))?);
        }
    }
    if scope == "coin" {
        let overrides = cfg
            .config()
            .get("coin_overrides")
            .and_then(Value::as_object);
        for (coin, patch) in overrides.into_iter().flatten() {
            for pside in PSIDES {
                let mut policy = get_path(cfg.side(pside)?, &["risk", "hsl"])
                    .cloned()
                    .unwrap_or(Value::Null);
                if let (Some(base), Some(o)) = (
                    policy.as_object_mut(),
                    get_path(patch, &["bot", pside, "risk", "hsl"]).and_then(Value::as_object),
                ) {
                    for (k, v) in o {
                        base.insert(k.clone(), v.clone());
                    }
                }
                spans.extend(hsl_enabled_span(
                    &policy,
                    &format!("coin_overrides.{coin}.bot.{pside}.risk.hsl"),
                )?);
            }
        }
    }
    let (span, gate_enabled) = loss_realization_policy(cfg)?;
    if gate_enabled || unstuck_memory_required(cfg)? {
        spans.push(span);
    }
    spans.sort_by(f64::total_cmp);
    spans.dedup();
    Ok(spans)
}

/// `risk_bootstrap_horizon_minutes`: (effective horizon, truncated by the cap).
pub fn bootstrap_horizon_minutes(cfg: &ConfigV9) -> Result<(f64, bool)> {
    const FIELD: &str = "live.startup.risk_bootstrap_max_lookback_minutes";
    let span = risk_memory_spans(cfg)?.into_iter().fold(1.0f64, f64::max);
    let cap = finite(
        Some(cfg.live_value("risk_bootstrap_max_lookback_minutes")?),
        FIELD,
    )?;
    if !(1.0..=129_600.0).contains(&cap) {
        bail!("{FIELD} must be in [1.0, 129600.0] minutes");
    }
    let requested = 5.0 * span;
    Ok((requested.min(cap), requested > cap))
}

/// Position side of a realized fact; `Unknown` is an income row with no
/// position evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FactSide {
    Long,
    Short,
    Unknown,
}

impl FactSide {
    fn as_str(self) -> &'static str {
        match self {
            FactSide::Long => "long",
            FactSide::Short => "short",
            FactSide::Unknown => "unknown",
        }
    }
}

/// One realized fill as the fill ledger records it. `fee_paid` is the signed
/// quote-currency fee impact (a paid fee is negative).
#[derive(Debug, Clone, PartialEq)]
pub struct RealizedFill {
    pub symbol: String,
    pub position_side: FactSide,
    pub id: String,
    pub timestamp_ms: i64,
    pub pnl: f64,
    pub fee_paid: f64,
    /// `buy` / `sell`; `None` when the ledger has no side (always for income).
    pub side: Option<String>,
    pub qty: Option<f64>,
    pub price: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
struct Fact {
    timestamp: i64,
    net: f64,
    pnl: f64,
    fee: f64,
    side: String,
    qty: Option<f64>,
    price: Option<f64>,
}

/// `canonical_realized_facts` output: engine payload rows plus diagnostics;
/// `reasons` is sorted, as Python sorts it.
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalFacts {
    pub fills: Vec<Value>,
    pub reasons: Vec<&'static str>,
    pub duplicate_count: usize,
    pub ambiguous_cohort_count: usize,
}

fn canonical_text(value: &str, field: &str) -> Result<()> {
    if value.is_empty() || value.trim() != value {
        bail!("realized fill {field} must be a nonempty canonical string");
    }
    Ok(())
}

fn finite_fact(value: f64, field: &str) -> Result<f64> {
    if !value.is_finite() {
        bail!("realized fill {field} must be finite");
    }
    Ok(value)
}

/// `canonical_realized_facts` for an exchange without position-chain proofs
/// (Bybit): order by (timestamp, symbol, position side, id). Same-time rows of
/// different pairs, or several rows of one pair, are an unknown order and are
/// counted as an ambiguous cohort. Exact duplicates collapse; conflicting copies
/// of one identity are refused.
pub fn canonical_facts(fills: &[RealizedFill]) -> Result<CanonicalFacts> {
    let mut unique: BTreeMap<(i64, String, FactSide, String), Fact> = BTreeMap::new();
    let mut by_key: BTreeMap<(String, FactSide, String), i64> = BTreeMap::new();
    let mut duplicate_count = 0;
    for fill in fills {
        canonical_text(&fill.symbol, "symbol")?;
        canonical_text(&fill.id, "id")?;
        if fill.timestamp_ms < 0 {
            bail!("realized fill timestamp must be an integer in the clock domain");
        }
        let pnl = finite_fact(fill.pnl, "pnl")?;
        let fee = finite_fact(fill.fee_paid, "fee_paid")?;
        let net = pnl + fee;
        if !net.is_finite() {
            bail!("realized fill net PnL is outside the finite domain");
        }
        let qty = fill.qty.map(|q| finite_fact(q, "qty")).transpose()?;
        let price = fill.price.map(|p| finite_fact(p, "price")).transpose()?;
        let side = fill.side.clone().unwrap_or_default();
        if fill.position_side == FactSide::Unknown {
            if !side.is_empty() || qty != Some(0.0) || price != Some(0.0) {
                bail!("unattributed realized income requires empty side and zero qty and price");
            }
        } else if fill.side.is_some() && side != "buy" && side != "sell" {
            bail!("realized fill side must be buy or sell");
        }
        let fact = Fact {
            timestamp: fill.timestamp_ms,
            net,
            pnl,
            fee,
            side,
            qty,
            price,
        };
        let key = (fill.symbol.clone(), fill.position_side, fill.id.clone());
        if let Some(&ts) = by_key.get(&key) {
            let prior = &unique[&(ts, key.0.clone(), key.1, key.2.clone())];
            if *prior != fact {
                bail!("conflicting realized fill identity");
            }
            duplicate_count += 1;
            continue;
        }
        by_key.insert(key.clone(), fill.timestamp_ms);
        unique.insert((fill.timestamp_ms, key.0, key.1, key.2), fact);
    }

    let mut out = Vec::with_capacity(unique.len());
    let mut ambiguous_cohort_count = 0;
    let mut cohort_ts = None;
    let mut cohort_len = 0usize;
    for ((ts, symbol, pside, id), fact) in &unique {
        if cohort_ts != Some(*ts) {
            if cohort_len > 1 {
                ambiguous_cohort_count += 1;
            }
            cohort_ts = Some(*ts);
            cohort_len = 0;
        }
        cohort_len += 1;
        let identity = serde_json::to_string(&[symbol.as_str(), pside.as_str(), id.as_str()])?;
        out.push(json!({"identity": identity, "timestamp": ts, "net": fact.net}));
    }
    if cohort_len > 1 {
        ambiguous_cohort_count += 1;
    }
    let mut reasons = Vec::new();
    if ambiguous_cohort_count > 0 {
        reasons.push("ambiguous_same_time_realized_order");
    }
    if duplicate_count > 0 {
        reasons.push("duplicate_realized_fill_collapsed");
    }
    Ok(CanonicalFacts {
        fills: out,
        reasons,
        duplicate_count,
        ambiguous_cohort_count,
    })
}

/// The engine's realized-memory output after the envelope check.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryOutput {
    pub drawdown: f64,
    pub start_ms: i64,
    pub now_ms: i64,
    pub span_minutes: f64,
    pub fills: usize,
    pub unknown_prefix: bool,
    pub prefix_attenuation: f64,
    /// `CanonicalFacts::reasons`, Python's `ordering_reasons`.
    pub ordering_reasons: Vec<&'static str>,
    pub ambiguous_cohort_count: usize,
    pub duplicate_count: usize,
    /// The engine output with `ordering_reasons` and
    /// `ambiguous_cohort_count` merged in, as Python exposes it.
    pub raw: Value,
}

/// Realized-loss memory of one process: the replay origin is fixed at the
/// first query and kept until restart.
#[derive(Debug, Clone, Default)]
pub struct RealizedMemory {
    origin_ms: Option<i64>,
}

impl RealizedMemory {
    pub fn new() -> Self {
        Self::default()
    }

    /// `_realized_memory_start_ms`: now minus the bootstrap horizon, fixed at
    /// the first call for the rest of the run.
    pub fn start_ms(&mut self, cfg: &ConfigV9, now_ms: i64) -> Result<i64> {
        if let Some(origin) = self.origin_ms {
            return Ok(origin);
        }
        let (minutes, _) = bootstrap_horizon_minutes(cfg)?;
        let horizon_ms = (minutes * 60_000.0 + 0.5).floor() as i64;
        let origin = (now_ms - horizon_ms).max(0);
        self.origin_ms = Some(origin);
        Ok(origin)
    }

    pub fn origin_ms(&self) -> Option<i64> {
        self.origin_ms
    }

    /// `_get_realized_loss_memory` once fills are confirmed and covered from
    /// the origin: replay `fills` (the ledger's rows in `[origin, now]`) and
    /// check the engine's envelope. An envelope mismatch is fatal, as in
    /// Python.
    pub fn evaluate(
        &mut self,
        cfg: &ConfigV9,
        now_ms: i64,
        fills: &[RealizedFill],
    ) -> Result<MemoryOutput> {
        let (span, _) = loss_realization_policy(cfg)?;
        let origin = self.start_ms(cfg, now_ms)?;
        let facts = canonical_facts(fills)?;
        let known_origin = origin == 0;
        let initialization = if known_origin {
            "known_zero_origin"
        } else {
            "unknown_prefix_zero"
        };
        let n = facts.fills.len();
        let payload = json!({
            "start": origin,
            "now": now_ms,
            "known_origin": known_origin,
            "memory_ema_span_minutes": span,
            "fills": &facts.fills,
        });
        let text = passivbot_rust::hsl_v9_live::realized_memory_json(&payload.to_string())
            .map_err(|e| anyhow!("v9 realized-loss memory refused its input: {e}"))?;
        let raw: Value = crate::jsonexact::parse_exact(&text)
            .context("invalid v9 realized-loss memory output")?;
        let mut out = check_envelope(&raw, origin, now_ms, span, n, known_origin, initialization)
            .context("invalid v9 realized-loss memory producer output")?;
        if let Some(obj) = out.raw.as_object_mut() {
            obj.insert("ordering_reasons".into(), json!(facts.reasons));
            obj.insert(
                "ambiguous_cohort_count".into(),
                json!(facts.ambiguous_cohort_count),
            );
        }
        out.ordering_reasons = facts.reasons;
        out.ambiguous_cohort_count = facts.ambiguous_cohort_count;
        out.duplicate_count = facts.duplicate_count;
        Ok(out)
    }
}

fn check_envelope(
    raw: &Value,
    origin: i64,
    now_ms: i64,
    span: f64,
    n: usize,
    known_origin: bool,
    initialization: &str,
) -> Result<MemoryOutput> {
    let int = |k: &str| raw.get(k).filter(|v| v.is_i64() || v.is_u64());
    let num = |k: &str| raw.get(k).filter(|v| v.is_number()).and_then(Value::as_f64);
    let start = int("start").and_then(Value::as_i64);
    let now = int("now").and_then(Value::as_i64);
    let fills = int("fills").and_then(Value::as_u64);
    let drawdown = num("drawdown");
    let unknown_prefix = raw.get("unknown_prefix").and_then(Value::as_bool);
    let initial = num("initial_drawdown");
    let attenuation = num("prefix_attenuation");
    let span_out = num("span_minutes");
    let ok = start == Some(origin)
        && now == Some(now_ms)
        && drawdown.is_some_and(|d| d.is_finite() && d >= 0.0)
        && fills == Some(n as u64)
        && unknown_prefix == Some(!known_origin)
        && raw.get("initialization").and_then(Value::as_str) == Some(initialization)
        && initial == Some(0.0)
        && attenuation.is_some_and(|a| (0.0..=1.0).contains(&a))
        && span_out == Some(span);
    if !ok {
        bail!("envelope mismatch: {raw}");
    }
    Ok(MemoryOutput {
        drawdown: drawdown.unwrap_or_default(),
        start_ms: origin,
        now_ms,
        span_minutes: span,
        fills: n,
        unknown_prefix: !known_origin,
        prefix_attenuation: attenuation.unwrap_or_default(),
        ordering_reasons: Vec::new(),
        ambiguous_cohort_count: 0,
        duplicate_count: 0,
        raw: raw.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(symbol: &str, id: &str, ts: i64, pnl: f64, fee: f64) -> RealizedFill {
        RealizedFill {
            symbol: symbol.into(),
            position_side: FactSide::Long,
            id: id.into(),
            timestamp_ms: ts,
            pnl,
            fee_paid: fee,
            side: Some("buy".into()),
            qty: Some(1.0),
            price: Some(1.0),
        }
    }

    #[test]
    fn canonical_order_dedup_and_conflict() {
        let a = fill("B/USDT:USDT", "2", 10, 0.0, -1.0);
        let b = fill("A/USDT:USDT", "9", 10, 0.0, -2.0);
        let c = fill("A/USDT:USDT", "1", 5, 1.0, -0.5);
        let facts = canonical_facts(&[a.clone(), b, c, a.clone()]).unwrap();
        let ids: Vec<_> = facts.fills.iter().map(|f| f["identity"].clone()).collect();
        assert_eq!(
            ids,
            vec![
                json!(r#"["A/USDT:USDT","long","1"]"#),
                json!(r#"["A/USDT:USDT","long","9"]"#),
                json!(r#"["B/USDT:USDT","long","2"]"#),
            ]
        );
        assert_eq!(facts.fills[0]["net"], json!(0.5));
        assert_eq!(facts.duplicate_count, 1);
        assert_eq!(facts.ambiguous_cohort_count, 1);
        assert_eq!(
            facts.reasons,
            vec![
                "ambiguous_same_time_realized_order",
                "duplicate_realized_fill_collapsed"
            ]
        );
        let mut conflict = a.clone();
        conflict.pnl = 3.0;
        assert!(canonical_facts(&[a.clone(), conflict.clone()]).is_err());
        conflict.pnl = a.pnl;
        conflict.timestamp_ms = 11;
        assert!(canonical_facts(&[a, conflict]).is_err());
    }

    #[test]
    fn canonical_refuses_bad_rows() {
        let good = fill("A/USDT:USDT", "1", 1, 0.0, 0.0);
        let mut bad = good.clone();
        bad.fee_paid = f64::NAN;
        assert!(canonical_facts(&[bad]).is_err());
        let mut bad = good.clone();
        bad.id = " 1".into();
        assert!(canonical_facts(&[bad]).is_err());
        let mut bad = good.clone();
        bad.side = Some("long".into());
        assert!(canonical_facts(&[bad]).is_err());
        let mut income = good.clone();
        income.position_side = FactSide::Unknown;
        assert!(canonical_facts(&[income.clone()]).is_err());
        income.side = None;
        income.qty = Some(0.0);
        income.price = Some(0.0);
        assert!(canonical_facts(&[income]).is_ok());
    }

    #[test]
    fn span_normalization() {
        assert!(normalize_memory_span(0.5, "x").is_err());
        assert!(normalize_memory_span(f64::INFINITY, "x").is_err());
        assert!(normalize_memory_span(1e12, "x").is_err());
        assert_eq!(normalize_memory_span(43_200.0, "x").unwrap(), 43_200.0);
    }

    fn fixture(rel: &str) -> Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(rel);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn tm() -> ConfigV9 {
        let mut cfg = ConfigV9::new(fixture("configs/fake_v9/tm.json")).unwrap();
        cfg.resolve_coin_overrides(|c| Some(format!("{c}/USDT:USDT")))
            .unwrap();
        cfg
    }

    #[test]
    fn tm_policy() {
        let cfg = tm();
        assert!(uses_realized_pnl(&cfg).unwrap());
        assert_eq!(risk_memory_spans(&cfg).unwrap(), vec![85_511.137]);
        assert_eq!(bootstrap_horizon_minutes(&cfg).unwrap(), (129_600.0, true));
    }

    /// Every fake_v9/tm cycle that exposed a memory reproduces its recorded
    /// `realized_pnl_drawdown` bit for bit, from the origin the run logged. The
    /// fake exchange reports a fill from the following cycle on, so a cycle
    /// sees the fills stamped before its own timestamp.
    #[test]
    fn tm_recordings_drawdown() {
        let cfg = tm();
        let tape = fixture("recordings/fake_v9/tm_fills.json");
        let fills: Vec<RealizedFill> = tape["fills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| RealizedFill {
                symbol: r["symbol"].as_str().unwrap().into(),
                position_side: FactSide::Long,
                id: r["id"].as_str().unwrap().into(),
                timestamp_ms: r["timestamp"].as_i64().unwrap(),
                pnl: r["pnl"].as_f64().unwrap(),
                fee_paid: r["fee_paid"].as_f64().unwrap(),
                side: Some(r["side"].as_str().unwrap().into()),
                qty: r["qty"].as_f64(),
                price: r["price"].as_f64(),
            })
            .collect();
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/recordings/fake_v9/tm");
        let mut inputs: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(".in.json"))
            .collect();
        inputs.sort();
        let mut memory = RealizedMemory::new();
        let mut checked = 0;
        for path in inputs {
            let rec =
                crate::jsonexact::parse_exact(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if rec["global"]["auto_unstuck_allowed"] != json!(true) {
                continue;
            }
            let now = rec["timestamp_ms"].as_i64().unwrap();
            let seen: Vec<_> = fills
                .iter()
                .filter(|f| f.timestamp_ms < now)
                .cloned()
                .collect();
            let out = memory.evaluate(&cfg, now, &seen).unwrap();
            assert_eq!(memory.origin_ms(), tape["origin_ms"].as_i64());
            assert_eq!(
                out.drawdown.to_bits(),
                rec["global"]["realized_pnl_drawdown"]
                    .as_f64()
                    .unwrap()
                    .to_bits(),
                "{}",
                path.display()
            );
            assert!(out.ordering_reasons.is_empty());
            assert_eq!(out.raw["ambiguous_cohort_count"], json!(0));
            checked += 1;
        }
        assert_eq!(checked, 25);
    }
}
