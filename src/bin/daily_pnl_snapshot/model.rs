//! Exchange-neutral output types + the transaction-log → daily-return transform,
//! split so the return index can be recomputed incrementally from accumulated
//! state without re-fetching history.
//!
//! The private output, the owner's alone, carries readings of the same
//! ledger ([`BotReturnSeries`]): a time-weighted return index (cumulative return %,
//! deposit-neutral), the realized PnL in the settlement coin, per day and
//! accumulated, the net money paid in, from which with the PnL the balance
//! follows, and the open PnL at past closes. It is keyed by the bot's immutable id, so a rename never orphans it; the
//! readable name rides inside as mutable data. The public output, for a bot
//! the operator put on the showcase page, carries the index alone plus one
//! rounded capital figure per config switch and reset. Nothing here is
//! exchange-specific: each exchange's adapter turns its own history into
//! [`LedgerEntry`] rows, and the settlement coin is the exchange's quote
//! (USDT on Bybit, USDC on Hyperliquid) wherever a field says `usdt`.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use pbtb_rust::domain::Bot;
use pbtb_rust::domain::configswitch::ConfigSwitchEvent;
use pbtb_rust::domain::showcase::{
    PublicBotSeries, PublicPoint, PublicReset, PublicSwitch, public_id,
};

const DAY_S: i64 = 86_400;
const DAY_MS: i64 = 86_400_000;

/// A deposit at least this many times the balance it lands on is not a top-up:
/// whatever survived is a rounding error beside the new capital. Calibrated on
/// the live accounts — the largest genuine top-up is ~14x the balance it joins,
/// the smallest post-wipeout re-funding ~42x.
const REVIVE_RATIO: f64 = 20.0;

/// Money moved in or out over a day, as a share of the balance the day opened
/// with, below which dividing the day's PnL by that opening balance is close
/// enough: the day's return is then off by about the same small share of itself.
const FLOW_MATTERS: f64 = 0.01;

/// One day's realized aggregate — the minimal state to (re)compute the return
/// index. Persisted privately so each run fetches only new data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayAgg {
    /// Days since epoch (UTC).
    pub day: i64,
    /// Realized PnL that day (net of fees/funding; excludes deposits).
    pub realized: f64,
    /// Wallet balance at day close.
    pub end_balance: f64,
    /// The day's growth factor, each stretch between two capital flows measured
    /// against the balance it traded with. `None` on a day stored without its
    /// entries' timing; its return is then read off the opening balance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub growth: Option<f64>,
    /// What the positions open at the day's close were worth over their entry
    /// prices, as [`crate::open_pnl`] works it out; `None` where it cannot be
    /// told or has not been looked at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<f64>,
    /// Whether `open` has been looked at.
    #[serde(default)]
    pub open_read: bool,
}

impl DayAgg {
    /// The day's growth with its whole PnL set against the balance it opened
    /// with: exact when no money moved in or out that day.
    fn growth_on_opening(&self, start: f64) -> f64 {
        growth(self.realized, start)
    }

    /// Money that arrived (positive) or left over the day. `aggregate` keeps
    /// capital flows out of `realized`, so it is whatever else moved the balance.
    fn flow(&self, start: f64) -> f64 {
        self.end_balance - start - self.realized
    }

    /// Whether the day's deposit replaced what was left of the account rather
    /// than adding to it.
    fn refunded(&self, start: f64) -> bool {
        let flow = self.flow(start);
        flow > 0.0 && self.end_balance > 0.0 && (start <= 0.0 || flow >= REVIVE_RATIO * start)
    }
}

/// The factor `realized` moves a stake of `base` by. No stake gives no return,
/// and a loss past the whole stake stops at zero: a negative factor would flip
/// the sign of everything compounded after it.
fn growth(realized: f64, base: f64) -> f64 {
    if base > 0.0 {
        (1.0 + realized / base).max(0.0)
    } else {
        1.0
    }
}

/// Accumulated per-bot collector state, stored privately (never published).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BotState {
    /// Balance just before the earliest day's first entry — seeds the index.
    #[serde(default)]
    pub first_pre_balance: f64,
    /// Daily aggregates, ascending by `day`.
    #[serde(default)]
    pub days: Vec<DayAgg>,
}

impl BotState {
    /// Merge freshly-aggregated days into the state, overwriting any overlapping
    /// day (a re-fetched partial day is authoritative) and extending with new
    /// ones. Seeds `first_pre_balance` from the new data only when empty.
    pub fn merge(&mut self, new_days: Vec<DayAgg>, new_first_pre: Option<f64>) {
        if self.days.is_empty()
            && let Some(fp) = new_first_pre
        {
            self.first_pre_balance = fp;
        }
        let mut map: BTreeMap<i64, DayAgg> = self.days.drain(..).map(|d| (d.day, d)).collect();
        for d in new_days {
            map.insert(d.day, d);
        }
        self.days = map.into_values().collect();
    }

    /// The stored days whose return needs their entries read again: money moved
    /// in or out while the bot was trading, and the day was stored without the
    /// balance each part of it traded with.
    pub fn days_to_reread(&self) -> Vec<i64> {
        self.with_openings()
            .filter(|(d, start)| {
                d.growth.is_none()
                    && d.realized != 0.0
                    && *start >= 0.0
                    && d.flow(*start).abs() > FLOW_MATTERS * start
            })
            .map(|(d, _)| d.day)
            .collect()
    }

    /// Give the days in `reread` that their exchange returned nothing for the
    /// return their opening balance yields, none on a re-funding day, so they
    /// are not asked for again.
    pub fn settle(&mut self, reread: &[i64]) {
        let settled: Vec<Option<f64>> = self
            .with_openings()
            .map(|(d, start)| {
                d.growth.or_else(|| {
                    reread.contains(&d.day).then(|| {
                        if d.refunded(start) {
                            1.0
                        } else {
                            d.growth_on_opening(start)
                        }
                    })
                })
            })
            .collect();
        for (d, g) in self.days.iter_mut().zip(settled) {
            d.growth = g;
        }
    }

    /// Each day with the balance it opened with.
    fn with_openings(&self) -> impl Iterator<Item = (&DayAgg, f64)> {
        let openings =
            std::iter::once(self.first_pre_balance).chain(self.days.iter().map(|d| d.end_balance));
        self.days.iter().zip(openings)
    }
}

/// One point per UTC day: where the return index stands, and the money the
/// day made. The two do not agree by construction — a capital reset restarts
/// the index but the realized figures keep counting, since the coins earned
/// on either side of a re-funding are equally real.
#[derive(Debug, Clone, Serialize)]
pub struct DailyPoint {
    pub ts: i64,
    pub index: f64,
    pub return_pct: f64,
    /// The day's realized PnL in the settlement coin (net of fees and
    /// funding, deposits excluded).
    pub realized_usdt: f64,
    /// Realized PnL summed from the first recorded day through this one.
    pub cum_realized_usdt: f64,
    /// The open PnL at the day's close; left out of a day it is not known for,
    /// the running one included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_usdt: Option<f64>,
}

/// The return index over a bot's history, plus the days on which it restarted.
#[derive(Debug, Clone, Default)]
pub struct ReturnSeries {
    pub points: Vec<DailyPoint>,
    /// Days on which the index restarts from 100. The capital before such a
    /// day bears no relation to the capital after it.
    pub capital_resets: Vec<i64>,
    /// The days the money paid in changed on, the first one included.
    pub paid_in: Vec<PaidInStep>,
}

/// The net money paid into an account from the end of `ts`'s day on: what it
/// held before its first recorded entry, plus every deposit and less every
/// withdrawal since.
#[derive(Debug, Clone, Serialize)]
pub struct PaidInStep {
    pub ts: i64,
    pub usdt: f64,
}

/// A marker the chart draws to show when the bot switched config.
#[derive(Debug, Clone, Serialize)]
pub struct SwitchMarker {
    pub ts: i64,
    pub template_name: String,
}

/// The per-bot artifact the console draws, served to the bot's owner by the
/// API. `id` is the bot's immutable id (also the S3 filename stem); `name` is
/// the current readable display name — mutable, refreshed every run, never
/// used as a key.
#[derive(Debug, Clone, Serialize)]
pub struct BotReturnSeries {
    pub id: String,
    pub name: String,
    pub exchange: String,
    pub generated_at: i64,
    pub current_return_pct: f64,
    /// Realized PnL over every recorded day, in the settlement coin.
    pub total_realized_usdt: f64,
    pub points: Vec<DailyPoint>,
    pub config_switches: Vec<SwitchMarker>,
    /// Days the index restarted; the chart never re-bases across one.
    pub capital_resets: Vec<i64>,
    /// See [`PaidInStep`]; oldest first.
    pub paid_in: Vec<PaidInStep>,
    /// The curves of the accounts a paper bot had before it was started over,
    /// oldest first, each with an index of its own from 100. The totals above
    /// leave them out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier_accounts: Vec<EarlierAccount>,
}

/// One closed paper account's curve.
#[derive(Debug, Clone, Serialize)]
pub struct EarlierAccount {
    pub points: Vec<DailyPoint>,
}

impl BotReturnSeries {
    pub fn new(
        id: &str,
        name: &str,
        exchange: &str,
        series: ReturnSeries,
        switches: &[ConfigSwitchEvent],
        generated_at: i64,
    ) -> Self {
        let ReturnSeries {
            points,
            capital_resets,
            paid_in,
        } = series;
        let current_return_pct = points.last().map(|p| p.return_pct).unwrap_or(0.0);
        let total_realized_usdt = points.last().map(|p| p.cum_realized_usdt).unwrap_or(0.0);
        let config_switches = switches
            .iter()
            .map(|s| SwitchMarker {
                ts: s.applied_at,
                template_name: s.template_name.clone(),
            })
            .collect();
        Self {
            id: id.to_string(),
            name: name.to_string(),
            exchange: exchange.to_string(),
            generated_at,
            current_return_pct,
            total_realized_usdt,
            points,
            config_switches,
            capital_resets,
            paid_in,
            earlier_accounts: Vec::new(),
        }
    }
}

/// One movement of the settlement coin in the account, as an adapter
/// normalises it: `change` is the net cash effect, `cash_balance` the balance
/// right after it. `flow` marks money moving into or out of the account
/// (deposits, withdrawals, transfers, gifts) rather than being earned or lost
/// by trading; the adapter decides it, since only it knows its exchange's
/// kinds of entry.
pub struct LedgerEntry {
    pub ts_ms: i64,
    pub change: f64,
    pub cash_balance: f64,
    pub flow: bool,
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Aggregate a ledger slice, oldest entry first, into per-day rows, plus the
/// pre-balance of the earliest day in the slice (used to seed the index on the
/// first run). Entries with a non-positive timestamp are dropped.
///
/// A capital flow splits its day: the PnL before it was made on the balance
/// before it, the PnL after it on the balance it left. A stretch traded on
/// dust that the flow then replaced has no return worth compounding, as
/// between days (see [`compute_points`]).
///
/// A jump in the balance that no entry explains is a flow too: the exchange
/// need not list every transfer under the filter the ledger was read with.
pub fn aggregate(ledger: &[LedgerEntry]) -> (Vec<DayAgg>, Option<f64>) {
    struct D {
        realized: f64,
        end_balance: f64,
        pre_balance: f64,
        /// Growth over the stretches a flow has closed.
        growth: f64,
        /// The running stretch: the balance it opened with and its PnL.
        base: f64,
        earned: f64,
    }

    impl D {
        /// Close the running stretch at a flow and open one on what it left.
        fn split(&mut self, flow: f64, left: f64) {
            if flow < REVIVE_RATIO * self.base {
                self.growth *= growth(self.earned, self.base);
            }
            self.base = left;
            self.earned = 0.0;
        }
    }

    let mut entries: Vec<&LedgerEntry> = ledger.iter().filter(|e| e.ts_ms > 0).collect();
    // Stable, so entries of one millisecond keep the exchange's order.
    entries.sort_by_key(|e| e.ts_ms);

    let mut days: BTreeMap<i64, D> = BTreeMap::new();
    for e in entries {
        let before = e.cash_balance - e.change;
        let d = days.entry(e.ts_ms / DAY_MS).or_insert(D {
            realized: 0.0,
            end_balance: before,
            pre_balance: before,
            growth: 1.0,
            base: before,
            earned: 0.0,
        });
        let unlisted = before - d.end_balance;
        if unlisted.abs() > FLOW_MATTERS * d.end_balance.abs() {
            d.split(unlisted, before);
        }
        if e.flow {
            d.split(e.change, e.cash_balance);
        } else {
            d.realized += e.change;
            d.earned += e.change;
        }
        d.end_balance = e.cash_balance;
    }

    let first_pre = days.values().next().map(|d| d.pre_balance);
    let aggs = days
        .into_iter()
        .map(|(day, d)| DayAgg {
            day,
            realized: d.realized,
            end_balance: d.end_balance,
            growth: Some(d.growth * growth(d.earned, d.base)),
            open: None,
            open_read: false,
        })
        .collect();
    (aggs, first_pre)
}

/// Compute the time-weighted return index over ordered daily aggregates: each
/// day's `growth`, compounded. A day stored without one is measured against
/// the balance at its start (the previous day's close, or `first_pre_balance`
/// on day 0); a non-positive start balance then yields a flat day.
///
/// A multiplicative chain cannot climb back out of zero, so an account that is
/// wiped out and then re-funded would read −100% for the rest of its life. A
/// re-funding therefore opens a new capital era: the index restarts at 100 and
/// the day is recorded in `capital_resets`. The stake before such a day and the
/// stake after it are different money; nothing may be compounded across one.
pub fn compute_points(days: &[DayAgg], first_pre_balance: f64) -> ReturnSeries {
    let mut prev_end: Option<f64> = None;
    let mut idx = 100.0_f64;
    let mut cum = 0.0_f64;
    let mut points = Vec::with_capacity(days.len());
    let mut capital_resets = Vec::new();
    let mut paid_in: Vec<PaidInStep> = Vec::new();

    for d in days {
        let start = prev_end.unwrap_or(first_pre_balance);
        let ts = d.day * DAY_S;
        prev_end = Some(d.end_balance);
        cum += d.realized;
        let realized_usdt = round4(d.realized);
        let cum_realized_usdt = round4(cum);

        // Measured from the last step, so that small moves add up to one.
        let paid = d.end_balance - cum;
        let moved =
            |p: &PaidInStep| (paid - p.usdt).abs() > FLOW_MATTERS * start.max(d.end_balance);
        if paid_in.last().is_none_or(moved) {
            paid_in.push(PaidInStep {
                ts,
                usdt: round4(paid),
            });
        }

        if d.refunded(start) {
            // What was earned on the dust the deposit replaced has no return;
            // `growth` holds the new capital's alone. Without it the day has
            // none, though the coins it made are still counted.
            idx = 100.0 * d.growth.unwrap_or(1.0);
            capital_resets.push(ts);
        } else {
            idx *= d.growth.unwrap_or_else(|| d.growth_on_opening(start));
        }
        points.push(DailyPoint {
            ts,
            index: round4(idx),
            return_pct: round4(idx - 100.0),
            realized_usdt,
            cum_realized_usdt,
            open_usdt: d.open.map(round4),
        });
    }

    ReturnSeries {
        points,
        capital_resets,
        paid_in,
    }
}

/// Round a balance to one significant digit (706 → 700, 1 234 → 1 000,
/// 1 500 → 2 000, 95 → 100); a tie goes up. Coarse on purpose: it is the one
/// balance-derived figure the public sees, and it reads as the round sum the
/// bot was funded with. Nothing positive rounds to 0. Below one dollar the
/// scale is applied as a division by an exact power of ten, so the result
/// serialises as `0.7`, not `0.7000000000000001`.
pub fn round_cap(balance: f64) -> f64 {
    if !balance.is_finite() || balance <= 0.0 {
        return 0.0;
    }
    let exp = balance.log10().floor() as i32;
    if exp < 0 {
        let scale = 10f64.powi(-exp);
        (balance * scale).round() / scale
    } else {
        let scale = 10f64.powi(exp);
        (balance / scale).round() * scale
    }
}

/// The close of the last day before the day `ts` falls in, or of the first
/// recorded day when the ledger starts later (a switch recorded before the
/// backfill window). 0 without any day.
fn close_before(days: &[DayAgg], ts: i64) -> f64 {
    let day = ts.div_euclid(DAY_S);
    days.iter()
        .rev()
        .find(|d| d.day < day)
        .or_else(|| days.first())
        .map(|d| d.end_balance)
        .unwrap_or(0.0)
}

/// The close of the day `ts` falls in; 0 when the ledger has no such day.
fn close_on(days: &[DayAgg], ts: i64) -> f64 {
    let day = ts.div_euclid(DAY_S);
    days.iter()
        .find(|d| d.day == day)
        .map(|d| d.end_balance)
        .unwrap_or(0.0)
}

/// The showcase artifact of one bot, built from its stored history.
pub fn public_series(
    bot: &Bot,
    series: &ReturnSeries,
    switches: &[ConfigSwitchEvent],
    days: &[DayAgg],
    generated_at: i64,
) -> PublicBotSeries {
    let points: Vec<PublicPoint> = series
        .points
        .iter()
        .map(|p| PublicPoint {
            ts: p.ts,
            index: p.index,
            return_pct: p.return_pct,
        })
        .collect();
    let current_return_pct = points.last().map(|p| p.return_pct).unwrap_or(0.0);
    let config_switches = switches
        .iter()
        .map(|s| PublicSwitch {
            ts: s.applied_at,
            template_name: s.template_name.clone(),
            cap_usdt: round_cap(close_before(days, s.applied_at)),
        })
        .collect();
    let capital_resets = series
        .capital_resets
        .iter()
        .map(|&ts| PublicReset {
            ts,
            cap_usdt: round_cap(close_on(days, ts)),
        })
        .collect();
    PublicBotSeries {
        id: public_id(&bot.user_id, &bot.id),
        name: bot.name.clone(),
        exchange: bot.exchange.as_str().to_string(),
        public_url: bot.public_url.clone(),
        generated_at,
        current_return_pct,
        points,
        config_switches,
        capital_resets,
    }
}

/// The showcase artifact a bot contributes: every bot on the operator's
/// account has one, shown or not, so the showcase switch can publish it
/// without waiting for a run. A bot on any other account has none.
pub fn showcase_artifact(
    bot: &Bot,
    operator: bool,
    series: &ReturnSeries,
    switches: &[ConfigSwitchEvent],
    days: &[DayAgg],
    generated_at: i64,
) -> Option<PublicBotSeries> {
    operator.then(|| public_series(bot, series, switches, days, generated_at))
}

/// What a run's final publish writes and removes, given `published`, the
/// public ids of the bots published on the rows as re-read after the build:
/// the artifacts built this run for those bots, and every listed artifact
/// whose bot is not published now. A bot published now whose build failed
/// keeps its file; one hidden since the build loses it.
pub fn publish_plan<'a>(
    built: &'a [PublicBotSeries],
    published: &HashSet<String>,
    listed: &[String],
) -> (Vec<&'a PublicBotSeries>, Vec<String>) {
    let writes = built.iter().filter(|s| published.contains(&s.id)).collect();
    let removes = listed
        .iter()
        .filter(|pid| !published.contains(*pid))
        .cloned()
        .collect();
    (writes, removes)
}

#[cfg(test)]
mod public_tests {
    use super::*;
    use pbtb_rust::domain::exchange::Exchange;
    use pbtb_rust::domain::showcase::PublicIndex;

    const LINK: &str = "https://www.bybit.com/copyTrade/x";

    fn day(day: i64, realized: f64, end_balance: f64) -> DayAgg {
        DayAgg {
            day,
            realized,
            end_balance,
            growth: None,
            open: None,
            open_read: false,
        }
    }

    fn a_public_bot() -> Bot {
        let mut bot = Bot::create(
            "u-1".into(),
            Exchange::Bybit,
            "shown".into(),
            "ak".into(),
            "sk".into(),
            1,
        );
        bot.set_public_url(Some(LINK.into()), 1).unwrap();
        bot
    }

    fn switch(ts: i64, template: &str) -> ConfigSwitchEvent {
        ConfigSwitchEvent::template("u-1".into(), "shown".into(), template.into(), None, ts)
    }

    fn keys(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    out.push(k.clone());
                    keys(v, out);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| keys(v, out)),
            _ => {}
        }
    }

    #[test]
    fn public_bot_series_has_no_money_key() {
        let days = [
            day(0, 10.0, 1010.0),
            day(1, -5.0, 1005.0),
            day(2, 20.0, 1025.0),
        ];
        let series = compute_points(&days, 1000.0);
        let public = public_series(
            &a_public_bot(),
            &series,
            &[switch(DAY_S + 100, "tpl-a")],
            &days,
            3 * DAY_S,
        );
        let mut found = Vec::new();
        keys(&serde_json::to_value(&public).unwrap(), &mut found);
        assert!(!found.is_empty());
        for key in &found {
            assert!(!key.contains("balance"), "{key}");
            assert!(!key.contains("usdt") || key == "cap_usdt", "{key}");
        }
        let index = PublicIndex::new(&[public], 3 * DAY_S);
        found.clear();
        keys(&serde_json::to_value(&index).unwrap(), &mut found);
        assert!(
            found
                .iter()
                .all(|k| !k.contains("balance") && !k.contains("usdt"))
        );
    }

    #[test]
    fn public_cap_rounds_to_one_significant_digit() {
        for (balance, cap) in [
            (705.91, 700.0),
            (1234.0, 1000.0),
            (1600.0, 2000.0),
            (4200.0, 4000.0),
            (1500.0, 2000.0),
            (95.0, 100.0),
            (7.0, 7.0),
            (0.7, 0.7),
            (0.25, 0.3),
            (0.95, 1.0),
            (99.999, 100.0),
            (0.0, 0.0),
            (-3.0, 0.0),
        ] {
            assert_eq!(round_cap(balance), cap, "{balance}");
        }
    }

    #[test]
    fn public_cap_is_the_close_before_a_switch_and_the_close_of_a_reset_day() {
        // Day 2 is a re-funding: 12 of dust, then 5000 arrives.
        let days = [
            day(0, 10.0, 1010.0),
            day(1, -998.0, 12.0),
            day(2, 1.0, 5013.0),
            day(3, 30.0, 5043.0),
        ];
        let series = compute_points(&days, 1000.0);
        assert_eq!(series.capital_resets, vec![2 * DAY_S]);
        let public = public_series(
            &a_public_bot(),
            &series,
            &[switch(DAY_S + 3600, "tpl-a"), switch(-DAY_S, "tpl-0")],
            &days,
            4 * DAY_S,
        );
        assert_eq!(public.config_switches[0].cap_usdt, 1000.0, "close of day 0");
        assert_eq!(
            public.config_switches[1].cap_usdt, 1000.0,
            "a switch before the ledger reads the first close"
        );
        assert_eq!(
            public.capital_resets[0].cap_usdt, 5000.0,
            "the reset day's own close"
        );
        assert_eq!(public.points.len(), 4);
        assert_eq!(public.current_return_pct, series.points[3].return_pct);
    }

    #[test]
    fn public_id_is_twelve_hex_of_user_and_bot() {
        let id = public_id("u-1", "shown");
        assert_eq!(id.len(), 12);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(id, public_id("u-1", "shown"), "stable");
        assert_ne!(id, public_id("u-2", "shown"), "per tenant");
        assert_eq!(a_public_bot().user_id, "u-1");
        assert_eq!(
            public_series(&a_public_bot(), &ReturnSeries::default(), &[], &[], 0).id,
            id
        );
    }

    #[test]
    fn showcase_artifact_for_every_operator_bot_shown_or_not() {
        let mut hidden = a_public_bot();
        hidden.set_showcase(false, 2);
        let series = showcase_artifact(&hidden, true, &ReturnSeries::default(), &[], &[], 0)
            .expect("an operator's hidden bot still yields its artifact");
        assert_eq!(series.id, public_id("u-1", "shown"));
        assert_eq!(series.public_url.as_deref(), Some(LINK));

        let mut unlinked = Bot::create(
            "u-1".into(),
            Exchange::Bybit,
            "bare".into(),
            "ak".into(),
            "sk".into(),
            1,
        );
        unlinked.set_showcase(true, 2);
        let bare =
            showcase_artifact(&unlinked, true, &ReturnSeries::default(), &[], &[], 0).unwrap();
        assert_eq!(
            serde_json::to_value(&bare).unwrap()["public_url"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn showcase_no_artifact_for_a_member_bot() {
        assert!(
            showcase_artifact(
                &a_public_bot(),
                false,
                &ReturnSeries::default(),
                &[],
                &[],
                0
            )
            .is_none()
        );
    }

    #[test]
    fn showcase_publish_follows_rows_reread_after_the_build() {
        let shown = public_series(&a_public_bot(), &ReturnSeries::default(), &[], &[], 0);
        let other = Bot::create(
            "u-1".into(),
            Exchange::Bybit,
            "other".into(),
            "ak".into(),
            "sk".into(),
            1,
        );
        let hidden_mid_run = public_series(&other, &ReturnSeries::default(), &[], &[], 0);
        let failed_but_shown = public_id("u-1", "failed");
        let published: HashSet<String> = [shown.id.clone(), failed_but_shown.clone()].into();
        let listed = vec![
            hidden_mid_run.id.clone(),
            failed_but_shown.clone(),
            "0000stale000".to_string(),
        ];
        let built = vec![shown.clone(), hidden_mid_run.clone()];

        let (writes, removes) = publish_plan(&built, &published, &listed);

        assert_eq!(
            writes.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
            vec![shown.id.clone()]
        );
        assert_eq!(
            removes,
            vec![hidden_mid_run.id.clone(), "0000stale000".to_string()],
            "a bot hidden since the build loses its file; one shown whose build failed keeps it"
        );
    }

    #[test]
    fn the_index_sparkline_is_the_last_thirty_days_oldest_first() {
        let days: Vec<DayAgg> = (0..40).map(|d| day(d, 1.0, 1000.0 + d as f64)).collect();
        let series = compute_points(&days, 1000.0);
        let public = public_series(&a_public_bot(), &series, &[], &days, 0);
        let index = PublicIndex::new(&[public], 0);
        let spark = &index.bots[0].spark;
        assert_eq!(spark.len(), 30);
        assert_eq!(spark[29], series.points[39].return_pct);
        assert_eq!(spark[0], series.points[10].return_pct);
        assert_eq!(index.bots[0].id, public_id("u-1", "shown"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Bybit-kinded entry, classified the way the Bybit adapter does.
    fn entry(ts_ms: i64, kind: &str, change: f64, bal: f64) -> LedgerEntry {
        LedgerEntry {
            ts_ms,
            change,
            cash_balance: bal,
            flow: crate::bybit::is_capital_flow(kind),
        }
    }

    #[test]
    fn twr_index_ignores_deposits_and_compounds_daily() {
        let d0 = 0;
        let d1 = DAY_MS;
        let ledger = vec![
            entry(d0 + 1000, "TRADE", 10.0, 1010.0),
            entry(d0 + 2000, "SETTLEMENT", -5.0, 1005.0),
            entry(d1 + 1000, "TRANSFER_IN", 500.0, 1505.0),
            entry(d1 + 2000, "TRADE", 20.0, 1525.0),
        ];
        let (aggs, first_pre) = aggregate(&ledger);
        assert_eq!(first_pre, Some(1000.0));
        let pts = compute_points(&aggs, first_pre.unwrap()).points;
        assert_eq!(pts.len(), 2);
        assert!((pts[0].return_pct - 0.5).abs() < 1e-6); // 5/1000
        // The 20 were made on the 1505 the transfer left, not on 1005.
        assert!((pts[1].index - 100.5 * (1.0 + 20.0 / 1505.0)).abs() < 1e-4);
    }

    #[test]
    fn a_deposit_splits_the_day_it_lands_in() {
        // 100 makes 4, 900 arrives, 1004 makes 20.08: 4% then 2%, not 24%.
        let ledger = vec![
            entry(1000, "TRADE", 4.0, 104.0),
            entry(2000, "TRANSFER_IN", 900.0, 1004.0),
            entry(3000, "TRADE", 20.08, 1024.08),
        ];
        let (aggs, pre) = aggregate(&ledger);
        let s = compute_points(&aggs, pre.unwrap());
        assert!(s.capital_resets.is_empty());
        assert!((s.points[0].index - 106.08).abs() < 1e-4);
        assert!((s.points[0].realized_usdt - 24.08).abs() < 1e-9);
    }

    #[test]
    fn a_deposit_the_ledger_does_not_list_splits_the_day_too() {
        // The balance goes from 104 to 1004 between two trades.
        let ledger = vec![
            entry(1000, "TRADE", 4.0, 104.0),
            entry(3000, "TRADE", 20.08, 1024.08),
        ];
        let (aggs, pre) = aggregate(&ledger);
        let s = compute_points(&aggs, pre.unwrap());
        assert!((s.points[0].index - 106.08).abs() < 1e-4);
        assert!((s.points[0].realized_usdt - 24.08).abs() < 1e-9);
    }

    #[test]
    fn a_withdrawal_splits_the_day_it_lands_in() {
        // 1000 makes 10, 910 leaves, 100 loses 5.
        let ledger = vec![
            entry(1000, "TRADE", 10.0, 1010.0),
            entry(2000, "TRANSFER_OUT", -910.0, 100.0),
            entry(3000, "TRADE", -5.0, 95.0),
        ];
        let (aggs, pre) = aggregate(&ledger);
        let s = compute_points(&aggs, pre.unwrap());
        assert!((s.points[0].index - 101.0 * 0.95).abs() < 1e-4);
    }

    #[test]
    fn an_emptied_account_refilled_the_same_day_keeps_its_return() {
        // 0.5 of dust loses 0.4 while the money is out: no −80% day.
        let ledger = vec![
            entry(1000, "TRANSFER_OUT", -999.5, 0.5),
            entry(2000, "SETTLEMENT", -0.4, 0.1),
            entry(3000, "TRANSFER_IN", 1000.0, 1000.1),
            entry(4000, "TRADE", 10.001, 1010.101),
        ];
        let (aggs, pre) = aggregate(&ledger);
        let s = compute_points(&aggs, pre.unwrap());
        assert!((s.points[0].index - 101.0).abs() < 1e-4);
    }

    #[test]
    fn a_refunding_day_counts_what_the_new_capital_made() {
        // 1 of dust loses 0.5, 99.5 arrives and makes 3.
        let ledger = vec![
            entry(1000, "TRADE", -0.5, 0.5),
            entry(2000, "TRANSFER_IN", 99.5, 100.0),
            entry(3000, "TRADE", 3.0, 103.0),
        ];
        let (aggs, pre) = aggregate(&ledger);
        let s = compute_points(&aggs, pre.unwrap());
        assert_eq!(s.capital_resets, vec![0]);
        assert!((s.points[0].return_pct - 3.0).abs() < 1e-4);
    }

    #[test]
    fn entries_of_one_millisecond_keep_their_order() {
        let ledger = vec![
            entry(1000, "TRADE", 1.0, 101.0),
            entry(1000, "TRADE", 2.0, 103.0),
        ];
        let (aggs, pre) = aggregate(&ledger);
        assert_eq!(pre, Some(100.0));
        assert_eq!(aggs[0].end_balance, 103.0);
    }

    #[test]
    fn only_stored_days_a_flow_distorts_are_read_again() {
        let mut state = BotState {
            first_pre_balance: 100.0,
            days: vec![
                agg(0, 4.0, 104.0),
                agg(1, 24.0, 1028.0),
                agg(2, 0.0, 1528.0),
                agg(3, 10.0, 1539.0),
            ],
        };
        // Day 2 did not trade; day 3's stray 1 is no share of its balance.
        assert_eq!(state.days_to_reread(), vec![1]);
        let old = compute_points(&state.days, 100.0).points;
        assert!((old[1].index - 104.0 * (1.0 + 24.0 / 104.0)).abs() < 1e-4);

        // The exchange answers for the day: its own figures replace the stored.
        let (days, pre) = aggregate(&[
            entry(DAY_MS + 1, "TRANSFER_IN", 900.0, 1004.0),
            entry(DAY_MS + 2, "TRADE", 24.0, 1028.0),
        ]);
        let mut answered = state.clone();
        answered.merge(days, pre);
        assert!(answered.days_to_reread().is_empty());
        let new = compute_points(&answered.days, 100.0).points;
        assert!((new[1].index - 104.0 * (1.0 + 24.0 / 1004.0)).abs() < 1e-4);

        // It has nothing for the day: the stored reading stands, for good.
        state.settle(&[1]);
        assert!(state.days_to_reread().is_empty());
        assert_eq!(
            compute_points(&state.days, 100.0).points[1].index,
            old[1].index
        );
    }

    #[test]
    fn a_state_stored_without_growth_still_reads() {
        let day: DayAgg =
            serde_json::from_str(r#"{"day":3,"realized":1.5,"end_balance":101.5}"#).unwrap();
        assert_eq!(day.growth, None);
    }

    #[test]
    fn incremental_merge_matches_one_shot() {
        // Full ledger over 3 days.
        let mk = |base: i64, r: f64, bal: f64| entry(base + 1000, "TRADE", r, bal);
        let full = vec![
            mk(0, 10.0, 1010.0),
            mk(DAY_MS, 20.0, 1030.0),
            mk(2 * DAY_MS, -15.0, 1015.0),
        ];
        let (full_aggs, full_pre) = aggregate(&full);
        let one_shot = compute_points(&full_aggs, full_pre.unwrap()).points;

        // Incremental: first two days, then merge day 2 + 3 (re-fetching day 1).
        let (a1, p1) = aggregate(&full[..2]);
        let mut state = BotState::default();
        state.merge(a1, p1);
        let (a2, p2) = aggregate(&full[1..]); // overlaps day 1
        state.merge(a2, p2);
        let incremental = compute_points(&state.days, state.first_pre_balance).points;

        assert_eq!(incremental.len(), one_shot.len());
        for (a, b) in incremental.iter().zip(one_shot.iter()) {
            assert_eq!(a.ts, b.ts);
            assert!((a.index - b.index).abs() < 1e-9, "index mismatch");
        }
    }

    fn agg(day: i64, realized: f64, end_balance: f64) -> DayAgg {
        DayAgg {
            day,
            realized,
            end_balance,
            growth: None,
            open: None,
            open_read: false,
        }
    }

    #[test]
    fn refunding_a_wiped_account_starts_a_new_era() {
        // 1000 traded to dust, then re-funded with 100 and up 10% on that stake.
        let days = vec![
            agg(0, 0.0, 1000.0),
            agg(1, -999.99, 0.01),
            agg(2, 0.0, 100.01),
            agg(3, 10.0, 110.01),
        ];
        let s = compute_points(&days, 1000.0);
        assert_eq!(s.capital_resets, vec![2 * DAY_S]);
        assert_eq!(s.points[2].index, 100.0);
        assert!((s.points[3].return_pct - 9.999).abs() < 0.01);
    }

    #[test]
    fn paid_in_moves_with_deposits_and_withdrawals_alone() {
        let days = vec![
            agg(0, 20.0, 1020.0),
            agg(1, -120.0, 900.0),
            agg(2, 10.0, 1410.0),
            agg(3, -300.0, 0.0),
        ];
        let paid: Vec<(i64, f64)> = compute_points(&days, 1000.0)
            .paid_in
            .iter()
            .map(|p| (p.ts / DAY_S, p.usdt))
            .collect();
        // 500 arrives on day 2; the 1110 left on day 3 is taken out.
        assert_eq!(paid, vec![(0, 1000.0), (2, 1500.0), (3, 390.0)]);
    }

    #[test]
    fn realized_money_keeps_counting_across_a_reset() {
        // The index forgets the wiped stake; the coins do not: −999.99 lost,
        // then +2 earned on the dust the same day the re-funding landed, then
        // +10 on the new stake.
        let days = vec![
            agg(0, 0.0, 1000.0),
            agg(1, -999.99, 0.01),
            agg(2, 2.0, 102.01),
            agg(3, 10.0, 112.01),
        ];
        let s = compute_points(&days, 1000.0);
        assert_eq!(s.capital_resets, vec![2 * DAY_S]);
        assert_eq!(s.points[2].return_pct, 0.0);
        assert!((s.points[2].realized_usdt - 2.0).abs() < 1e-9);
        assert!((s.points[3].cum_realized_usdt - (-999.99 + 2.0 + 10.0)).abs() < 1e-9);
        let series = BotReturnSeries::new("b", "b", "bybit", s, &[], 0);
        assert!((series.total_realized_usdt - (-987.99)).abs() < 1e-9);
    }

    #[test]
    fn money_arriving_or_leaving_is_not_realized() {
        let ledger = vec![
            entry(1000, "TRADE", 10.0, 1010.0),
            entry(2000, "DEPOSIT", 500.0, 1510.0),
            entry(3000, "BONUS", 5.0, 1515.0),
            entry(4000, "TRANSFER_IN_INS_LOAN", 100.0, 1615.0),
            entry(5000, "SPOT_REPAYMENT_SELL", -20.0, 1595.0),
            entry(6000, "WITHDRAW", -300.0, 1295.0),
            entry(7000, "FEE_REFUND", 0.5, 1295.5),
            entry(8000, "LIQUIDATION", -7.0, 1288.5),
        ];
        let (aggs, _) = aggregate(&ledger);
        assert_eq!(aggs.len(), 1);
        assert!((aggs[0].realized - 3.5).abs() < 1e-9);
        assert!((aggs[0].end_balance - 1288.5).abs() < 1e-9);
    }

    #[test]
    fn a_top_up_onto_a_live_balance_keeps_the_era() {
        // +9000 onto a working 1000 is a deposit, not a revival: TWR already
        // excludes it, and the day's 1% return must survive intact.
        let days = vec![agg(0, 0.0, 1000.0), agg(1, 10.0, 10_010.0)];
        let s = compute_points(&days, 1000.0);
        assert!(s.capital_resets.is_empty());
        assert!((s.points[1].return_pct - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_loss_past_the_starting_balance_stops_at_zero() {
        let days = vec![
            agg(0, 0.0, 100.0),
            agg(1, -150.0, -50.0),
            agg(2, 0.0, -50.0),
        ];
        let s = compute_points(&days, 100.0);
        assert_eq!(s.points[1].index, 0.0);
        assert_eq!(s.points[2].index, 0.0);
    }

    #[test]
    fn empty_and_nonpositive() {
        let (aggs, fp) = aggregate(&[]);
        assert!(aggs.is_empty());
        assert_eq!(fp, None);
        let (aggs, _) = aggregate(&[entry(0, "TRADE", 1.0, 1.0)]);
        assert!(aggs.is_empty());
    }
}
