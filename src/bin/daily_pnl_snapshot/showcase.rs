//! A bot's showcase artifact from what is stored of it. A real Bybit bot's is
//! on the money put in, by the rule its owner's console draws it by
//! ([`Capital::curve`]); any other's stays on the time-weighted index.

use anyhow::{Context, Result};

use pbtb_rust::domain::Bot;
use pbtb_rust::domain::configswitch::{ConfigSwitchEvent, ConfigSwitchRepository, TotalsStart};
use pbtb_rust::domain::exchange::Exchange;
use pbtb_rust::domain::returncurve::{Capital, Close, Holding, last_days};
use pbtb_rust::domain::showcase::{
    LOOK_BACKS, PublicBotSeries, PublicPoint, PublicRun, PublicRunPoint, PublicWindow,
};
use pbtb_rust::infra::livefillstore::S3LiveFillStore;

use crate::model::{ReturnSeries, compute_points, public_series, round_cap, round4};
use crate::{AppState, s3_writer};

const DAY_S: i64 = 86_400;

/// Build a bot's showcase artifact and keep it where the showcase switch
/// publishes it from. A hidden bot's is kept too, so showing it on the console
/// needs no run. `None`, and nothing written, before the bot has a curve.
pub async fn collect(
    state: &AppState,
    store: &S3LiveFillStore,
    bot: &Bot,
    now_ms: i64,
) -> Result<Option<PublicBotSeries>> {
    let (user_id, bot_id) = (&bot.user_id, &bot.id);
    let ledger = s3_writer::read_state(&state.s3, &state.configs.chart, user_id, bot_id)
        .await
        .context("read state")?
        .unwrap_or_default();
    if ledger.days.is_empty() {
        return Ok(None);
    }
    let switches = ConfigSwitchRepository::list_for_bot(&*state.bots, user_id, bot_id)
        .await
        .context("read config switches")?;
    let returns = compute_points(&ledger.days, ledger.first_pre_balance);
    let mut series = public_series(bot, &returns, &switches, &ledger.days, now_ms / 1000);

    if bot.exchange == Exchange::Bybit {
        let refunded_at = returns.capital_resets.last().copied();
        let start = TotalsStart::of(refunded_at, &switches, bot.created_at);
        let stretches = stretches(&switches, &returns.capital_resets);
        let since: Vec<i64> = std::iter::once(start.since_ms)
            .chain(stretches.iter().map(|s| s.start * 1000))
            .collect();
        let nets = store
            .realized_since(user_id, bot_id, &since)
            .await
            .context("read the realized totals")?;
        let now = store
            .live_account(user_id, bot_id)
            .await
            .context("read the account")?
            .map(|a| Holding {
                read_ms: a.read_ms,
                balance: a.balance,
                open: a.open_pnl(),
            });
        if let Some(nets) = nets {
            put_on_paid_in(&mut series, &returns, start, &stretches, &nets, now);
        }
    }

    state
        .showcase
        .put_shadow(&series)
        .await
        .with_context(|| format!("write showcase artifact {}", series.id))?;
    Ok(Some(series))
}

/// One config on one stake, in Unix seconds.
#[derive(Debug, Clone, PartialEq)]
struct Stretch {
    template_name: String,
    start: i64,
    end: Option<i64>,
}

/// Every stretch a bot ran one config for, oldest first. Applying the config
/// it has starts none; a re-funding does, on the day the money came. One that
/// began and ended on one day has no close of its own.
fn stretches(switches: &[ConfigSwitchEvent], resets: &[i64]) -> Vec<Stretch> {
    let day = |ts: i64| ts.div_euclid(DAY_S);
    let chosen: Vec<&ConfigSwitchEvent> = switches
        .chunk_by(|a, b| a.template_name == b.template_name)
        .map(|run| &run[0])
        .collect();
    let mut out = Vec::new();
    for (i, sw) in chosen.iter().enumerate() {
        let until = chosen.get(i + 1).map(|next| next.applied_at);
        // On the day of a re-funding a config counts from it, as the totals do.
        let first = resets.iter().find(|&&r| day(r) == day(sw.applied_at));
        let inner = resets
            .iter()
            .filter(|&&r| r > sw.applied_at && until.is_none_or(|u| r < u));
        let starts: Vec<i64> = std::iter::once(first.unwrap_or(&sw.applied_at))
            .chain(inner)
            .copied()
            .collect();
        for (k, &start) in starts.iter().enumerate() {
            let end = starts.get(k + 1).copied().or(until);
            if end.is_none_or(|end| day(end) > day(start)) {
                out.push(Stretch {
                    template_name: sw.template_name.clone(),
                    start,
                    end,
                });
            }
        }
    }
    out
}

/// Put a series on the money put in: the whole of it from `start`, and each
/// stretch from its own. `nets` is what was realized since each of them, that
/// since `start` first. Left as it is where the money is not on record.
fn put_on_paid_in(
    series: &mut PublicBotSeries,
    returns: &ReturnSeries,
    start: TotalsStart,
    stretches: &[Stretch],
    nets: &[Option<f64>],
    now: Option<Holding>,
) {
    let capital = Capital {
        refunded_at: returns.capital_resets.last().copied(),
        paid_in: returns.paid_in.iter().map(|p| (p.ts, p.usdt)).collect(),
        realized: returns.points.last().map_or(0.0, |p| p.cum_realized_usdt),
    };
    let closes: Vec<Close> = returns
        .points
        .iter()
        .map(|p| Close {
            ts: p.ts,
            realized: p.cum_realized_usdt,
            open: p.open_usdt,
        })
        .collect();
    let Some((&Some(net), stretch_nets)) = nets.split_first() else {
        return;
    };
    let Some(curve) = capital.curve(&closes, start.since_ms, net, None, now) else {
        return;
    };

    series.points = curve
        .iter()
        .map(|p| PublicPoint {
            ts: p.ts,
            index: round4(100.0 + p.return_pct),
            return_pct: round4(p.return_pct),
            day_pct: p.day_pct.map(round4),
        })
        .collect();
    series.windows = LOOK_BACKS
        .iter()
        .filter_map(|&days| {
            let points = last_days(&curve, start.since_ms, days)?
                .into_iter()
                .map(|(ts, pct)| PublicRunPoint {
                    ts,
                    return_pct: round4(pct),
                })
                .collect();
            Some(PublicWindow { days, points })
        })
        .collect();
    series.current_return_pct = series.points.last().map_or(0.0, |p| p.return_pct);
    series.paid_since = Some(start.since_ms.div_euclid(1000 * DAY_S) * DAY_S);
    if let Some(now) = now {
        series.generated_at = now.read_ms / 1000;
    }
    series.runs = stretches
        .iter()
        .zip(stretch_nets)
        .rev()
        .filter_map(|(s, net)| {
            let net = (*net)?;
            let since_ms = s.start * 1000;
            let ongoing = now.filter(|_| s.end.is_none());
            let curve = capital.curve(&closes, since_ms, net, s.end, ongoing)?;
            if curve.is_empty() {
                return None;
            }
            Some(PublicRun {
                template_name: s.template_name.clone(),
                cap_usdt: round_cap(capital.held_at(since_ms, net)?),
                start: s.start,
                end: s.end,
                points: curve
                    .iter()
                    .map(|p| PublicRunPoint {
                        ts: p.ts,
                        return_pct: round4(p.return_pct),
                    })
                    .collect(),
            })
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DailyPoint, PaidInStep};
    use pbtb_rust::domain::configswitch::StartKind;

    fn switch(day: i64, template: &str) -> ConfigSwitchEvent {
        let at = day * DAY_S + 3600;
        ConfigSwitchEvent::template("u-1".into(), "b".into(), template.into(), None, at)
    }

    fn told(stretches: &[Stretch]) -> Vec<(&str, i64, Option<i64>)> {
        stretches
            .iter()
            .map(|s| (&*s.template_name, s.start / DAY_S, s.end.map(|e| e / DAY_S)))
            .collect()
    }

    #[test]
    fn a_stretch_ends_with_the_config_or_the_stake() {
        let switches = [
            switch(1, "a"),
            switch(3, "a"),
            switch(10, "b"),
            switch(10, "c"),
        ];
        assert_eq!(
            told(&stretches(&switches, &[6 * DAY_S])),
            [("a", 1, Some(6)), ("a", 6, Some(10)), ("c", 10, None)]
        );
        // Funded and configured on one day: the hours before belong to it.
        let funded = stretches(&switches, &[10 * DAY_S]);
        assert_eq!(told(&funded), [("a", 1, Some(10)), ("c", 10, None)]);
        assert_eq!(funded[1].start, 10 * DAY_S);
        assert!(stretches(&[], &[DAY_S]).is_empty());
    }

    #[test]
    fn each_figure_counts_on_its_own_stake() {
        // 100 lost to 10 under "a", 1000 put in on day 4 and 50 made since.
        let point = |day: i64, cum: f64| DailyPoint {
            ts: day * DAY_S,
            index: 100.0,
            return_pct: 0.0,
            realized_usdt: 0.0,
            cum_realized_usdt: cum,
            open_usdt: Some(0.0),
        };
        let step = |day: i64, usdt: f64| PaidInStep {
            ts: day * DAY_S,
            usdt,
        };
        let returns = ReturnSeries {
            points: vec![point(2, -40.0), point(3, -90.0), point(4, -70.0)],
            capital_resets: vec![4 * DAY_S],
            paid_in: vec![step(0, 100.0), step(4, 1100.0)],
        };
        let mut series = PublicBotSeries {
            id: "x".into(),
            name: "x".into(),
            exchange: "bybit".into(),
            public_url: None,
            generated_at: 9 * DAY_S,
            current_return_pct: 0.0,
            paid_since: None,
            points: vec![],
            windows: vec![],
            config_switches: vec![],
            capital_resets: vec![],
            runs: vec![],
        };
        let start = TotalsStart {
            since_ms: 4 * DAY_S * 1000,
            kind: StartKind::Refunding,
        };
        let stretches = stretches(&[switch(1, "a")], &returns.capital_resets);
        let now = Holding {
            read_ms: (5 * DAY_S + 60) * 1000,
            balance: 1030.0,
            open: Some(20.0),
        };
        let nets = [Some(20.0), Some(-70.0), Some(20.0)];
        put_on_paid_in(&mut series, &returns, start, &stretches, &nets, Some(now));

        assert_eq!(series.paid_since, Some(4 * DAY_S));
        assert_eq!(series.generated_at, 5 * DAY_S + 60);
        assert_eq!(series.points.len(), 2);
        assert_eq!(series.current_return_pct, round4(40.0 / 1010.0 * 100.0));
        let runs: Vec<_> = series
            .runs
            .iter()
            .map(|r| (r.start / DAY_S, r.cap_usdt, r.points.last().unwrap()))
            .map(|(start, cap, last)| (start, cap, last.ts / DAY_S, last.return_pct))
            .collect();
        assert_eq!(
            runs,
            [
                (4, 1000.0, 5, series.current_return_pct),
                // The loss, and nothing of the money that replaced it.
                (1, 100.0, 3, -90.0),
            ]
        );
    }
}
