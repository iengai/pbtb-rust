//! How a bot, a template and a config are rendered to a caller.
//!
//! Shared by the REST and the MCP adapters, so a client that reads a bot over
//! one surface and over the other meets one shape — and so the rule these
//! functions carry cannot hold on one surface while lapsing on the other: a
//! config is *described*, never dumped. The strategy's own parameters are what
//! make it worth running, and a caller who can read them can run it anywhere.
//! [`spike_rules`] and a template's `changes` are the exception, both for the
//! operator's account alone: the REST adapter adds the first to the operator's
//! own bots, [`listing`] carries both on a template, and [`lineage`] the second.

use serde_json::{Value, json};

use crate::domain::alert::Alert;
use crate::domain::bot::Bot;
use crate::domain::botconfig::{BotConfig, ExposureCap, ExposureLimit};
use crate::domain::configlineage::Change;
use crate::domain::configswitch::{StartKind, TotalsStart};
use crate::domain::configtemplate::{Audience, TemplateTexts};
use crate::domain::livefill::LiveHistory;
use crate::domain::markettrend::DAY_SECS;
use crate::domain::paperfill::{PaperAccount, PaperFill, PaperTotals};
use crate::usecase::{
    BotAccount, TaskImage, TemplateInternal, TemplateLineage, TemplateListing, TemplatePreview,
};

/// An alert: `kind`, the `id` to confirm it with, and what the console words it
/// from. Every time is in Unix seconds; a day is its first second, UTC.
pub(crate) fn alert(alert: &Alert) -> Value {
    let mut body = match alert {
        Alert::AboveAverage {
            spell,
            close,
            average,
        } => json!({
            "kind": "btc_above_average",
            "review": spell.calls_for_review(),
            "since": spell.first_day * DAY_SECS,
            "days": spell.days,
            "ended": spell.ended,
            "close": close,
            "average": average,
        }),
        Alert::CheckMissing { last_day } => json!({
            "kind": "check_missing",
            "last_day": last_day.map(|day| day * DAY_SECS),
        }),
        Alert::BotDown {
            bot_id,
            name,
            paper,
            since,
        } => json!({
            "kind": "bot_down",
            "bot_id": bot_id,
            "name": name,
            "paper": paper,
            "since": since,
        }),
    };
    body["id"] = json!(alert.id());
    body
}

/// A bot as every listing shows it. No `api_key` or `secret_key`: they are
/// never part of a response.
pub(crate) fn bot(bot: &Bot, phase: Option<String>) -> Value {
    json!({
        "bot_id": bot.id,
        "name": bot.name,
        "exchange": bot.exchange.as_str(),
        "enabled": bot.enabled,
        "runtime": bot.runtime.as_str(),
        "paper": bot.is_paper(),
        "leader_url": bot.leader_url,
        "phase": phase,
        "created_at": bot.created_at,
        "updated_at": bot.updated_at,
    })
}

/// What a bot's task runs. The image is named by repository and tag alone: the
/// registry host carries the AWS account id, which is no member's business.
pub(crate) fn task_image(image: &TaskImage) -> Value {
    let reference = image
        .image
        .rsplit_once('/')
        .map_or(image.image.as_str(), |(_, r)| r);
    json!({
        "task_definition": image.task_definition,
        "image": reference,
        "digest": image.digest,
    })
}

/// A bot as the operator's showcase switchboard lists it: the link the page
/// would carry and whether the bot is on the page.
pub(crate) fn showcase_candidate(bot: &Bot) -> Value {
    json!({
        "bot_id": bot.id,
        "name": bot.name,
        "exchange": bot.exchange.as_str(),
        "public_url": bot.public_url,
        "public": bot.on_showcase(),
    })
}

/// The operational view of a bot's config: risk, exposure caps, leverage and
/// coins, never the strategy's own parameters. `funds` as
/// [`BotConfig::exposure_caps`] takes it.
pub(crate) fn config(config: &BotConfig, funds: Option<f64>) -> Value {
    json!({
        "template_name": config.strategy_name().unwrap_or(&config.template_name),
        "title": config.title(),
        "title_zh": config.title_zh(),
        "style": config.style(),
        "generation": config.generation(),
        "template_version": config.template_version,
        "description": config.description(),
        "tuned_on": config.data_exchange(),
        "config_version": config.config_data.get("config_version"),
        "engine": config.engine_line().ok().map(|e| e.to_string()),
        "strategies": config
            .strategies()
            .iter()
            .map(|s| json!({ "name": s.name, "side": s.side }))
            .collect::<Vec<_>>(),
        "sides": {
            "long": config.side_enabled("long"),
            "short": config.side_enabled("short"),
        },
        "risk": config
            .risk_level()
            .ok()
            .map(|r| json!({ "long": r.long, "short": r.short })),
        "exposure_caps": config.exposure_caps(funds).ok().map(|caps| caps.iter().map(exposure_cap).collect::<Vec<_>>()),
        "leverage": config.leverage().ok().map(|l| l.long),
        "coins": config
            .coins()
            .ok()
            .map(|c| json!({ "long": c.long, "short": c.short })),
        "updated_at": config.updated_at,
    })
}

/// What decides when a spike strategy ([`BotConfig::spike_strategy`]) opens, how
/// much and when it closes: the config's own blocks, whole, so a field one of
/// them gains is in it. They are strategy parameters: for the operator alone.
pub(crate) fn spike_rules(strategy: &Value) -> Value {
    json!({
        "side": strategy["side"],
        "spike": strategy["entry"]["spike"],
        "market_gates": strategy["entry"]["market_gates"],
        "universe": strategy["universe"],
        "ladder": strategy["ladder"],
        "symbols": strategy["symbols"],
        "exit": strategy["exit"],
        "risk": strategy["risk"],
    })
}

fn exposure_cap(cap: &ExposureCap) -> Value {
    let (limit, usdt, implied) = match cap.limit {
        ExposureLimit::Set(times) => (Some(times), None, false),
        ExposureLimit::Implied(times) => (Some(times), None, true),
        ExposureLimit::ImpliedUsdt(usdt) => (None, Some(usdt), true),
        ExposureLimit::Unknown => (None, None, false),
    };
    json!({ "side": cap.side, "limit": limit, "usdt": usdt, "implied": implied })
}

/// A template as the chooser lists it: its id, its titles, its engine line,
/// the level it asks for and whom it is offered to. On the operator's listing
/// each carries `internal` too, its strategy parameters (`changes`, `rules`)
/// only where the caller may read `parameters`.
pub(crate) fn listing(listing: &TemplateListing, parameters: bool) -> Value {
    let mut body = json!({
        "name": listing.name,
        "title": listing.title,
        "title_zh": listing.title_zh,
        "engine": listing.engine.map(|e| e.to_string()),
        "exchange": listing.exchange.as_str(),
        "min_vip_level": listing.min_vip_level,
        "audience": Audience::of(listing.operator_only).as_str(),
    });
    if let Some(internal) = &listing.internal {
        body["internal"] = self::internal(internal, parameters);
    }
    body
}

fn internal(internal: &TemplateInternal, parameters: bool) -> Value {
    let mut body = json!({
        "label": internal.label,
        "notes": internal.notes,
        "fork": internal.fork,
        "fingerprint": internal.fingerprint,
        "parent_moved": internal.parent_moved,
        "parent_missing": internal.parent_missing,
    });
    if parameters {
        body["changes"] = internal
            .changes
            .as_ref()
            .map(|changes| changes.iter().map(change).collect::<Vec<_>>())
            .into();
        body["rules"] = internal.spike_strategy.as_ref().map(spike_rules).into();
    }
    body
}

/// What a write to a template's record answers: where the template stands now.
/// What it changes of its parent is strategy parameters, and so only counted
/// for a caller who may not read `parameters`.
pub(crate) fn lineage(lineage: &TemplateLineage, parameters: bool) -> Value {
    let mut body = json!({
        "name": lineage.name,
        "fork": lineage.fork,
        "fingerprint": lineage.fingerprint,
        "change_count": lineage.changes.len(),
    });
    if parameters {
        body["changes"] = lineage.changes.iter().map(change).collect();
    }
    body
}

/// What a template is called, on the operator's surfaces.
pub(crate) fn texts(texts: &TemplateTexts) -> Value {
    json!({
        "label": texts.label,
        "notes": texts.notes,
        "title": texts.title,
        "title_zh": texts.title_zh,
    })
}

/// A side of a change that is not there has no key, so that a value of `null`
/// is told from none.
fn change(change: &Change) -> Value {
    let mut body = json!({ "path": change.path.join(".") });
    for (key, value) in [("from", &change.from), ("to", &change.to)] {
        if let Some(value) = value {
            body[key] = value.clone();
        }
    }
    body
}

/// A template described through the same accessors a bot's config is, since a
/// template is a config before any bot has claimed it. Risk, exposure caps and
/// leverage are left out: they are shown for a bot alone.
pub(crate) fn template(preview: &TemplatePreview) -> Value {
    let mut body = json!({
        "name": preview.template.name,
        "version": preview.template.version,
        "description": preview.template.description,
        "min_vip_level": preview.template.min_vip_level(),
    });
    if let Value::Object(fields) = config(&preview.config, None) {
        for (key, value) in fields {
            let per_bot = ["updated_at", "risk", "exposure_caps", "leverage"];
            if !per_bot.contains(&key.as_str()) {
                body[key] = value;
            }
        }
    }
    body
}

/// The most fills a REST answer carries: the newest ones. Keeps a
/// long-running grid bot's history inside one Lambda response (6 MB).
pub(crate) const API_PAPER_FILLS: usize = 10_000;
/// The most fills an MCP tool result carries, the newest ones; smaller
/// because a tool result lands in a model's context.
pub(crate) const MCP_PAPER_FILLS: usize = 1_000;

/// A paper bot's simulated trades and funding settlements, the newest `cap`
/// oldest first, with the [`PaperTotals`] of every recorded one.
pub(crate) fn paper_fills(bot_id: &str, fills: &[PaperFill], cap: usize) -> Value {
    let totals = PaperTotals::of(fills);
    let shown = &fills[fills.len().saturating_sub(cap)..];
    json!({
        "bot_id": bot_id,
        "total": fills.len(),
        "truncated": shown.len() < fills.len(),
        "trades": totals.trades,
        "fees": totals.fees,
        "funding": totals.funding,
        "realized_pnl": totals.realized_pnl,
        "fills": shown,
    })
}

/// A real account's trades in the shape of [`paper_fills`], with
/// `through_ms`, when the exchange was last read: `null`, over an empty list,
/// before the first read. `current` totals the rows from `start` on alone.
pub(crate) fn live_fills(bot_id: &str, history: Option<&LiveHistory>, start: TotalsStart) -> Value {
    let Some(h) = history else {
        let mut empty = paper_fills(bot_id, &[], 0);
        empty["through_ms"] = Value::Null;
        empty["current"] = Value::Null;
        return empty;
    };
    json!({
        "bot_id": bot_id,
        "through_ms": h.through_ms,
        "total": h.total,
        "truncated": h.fills.len() < h.total,
        "trades": h.totals.trades,
        "fees": h.totals.fees,
        "funding": h.totals.funding,
        "realized_pnl": h.totals.realized_pnl,
        "current": {
            "since_ms": h.period.since_ms,
            "switched": start.kind == StartKind::ConfigSwitch,
            "refunded": start.kind == StartKind::Refunding,
            "total": h.period.total,
            "trades": h.period.totals.trades,
            "fees": h.period.totals.fees,
            "funding": h.period.totals.funding,
            "realized_pnl": h.period.totals.realized_pnl,
        },
        "fills": h.fills,
    })
}

/// A paper bot's simulated account: its balance, open positions and
/// waiting orders, without a market price. `account` is `null` before the first run saves one.
pub(crate) fn paper_account(bot_id: &str, account: Option<&PaperAccount>) -> Value {
    json!({ "bot_id": bot_id, "account": account })
}

/// A bot's account in a listing. `realized.since_ms` is `null` on a paper
/// bot, whose figure covers its whole account.
pub(crate) fn bot_account(a: &BotAccount) -> Value {
    json!({
        "bot_id": a.bot_id,
        "account": a.account,
        "realized": a.realized_net.map(|net| json!({
            "net": net,
            "since_ms": a.start.map(|s| s.since_ms),
            "switched": a.start.is_some_and(|s| s.kind == StartKind::ConfigSwitch),
            "refunded": a.start.is_some_and(|s| s.kind == StartKind::Refunding),
            "put_in": a.stake.map(|s| s.put_in),
            "before": a.stake.map(|s| s.realized_before),
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_image_drops_the_registry_host() {
        let out = task_image(&TaskImage {
            task_definition: "p-passivbot-pbtb1:1".into(),
            image: "123456789012.dkr.ecr.ap-northeast-1.amazonaws.com/pb-runner:pbtb1".into(),
            digest: Some("sha256:abc".into()),
        });
        assert_eq!(out["image"], "pb-runner:pbtb1");
        assert_eq!(out["task_definition"], "p-passivbot-pbtb1:1");
        assert_eq!(out["digest"], "sha256:abc");
        assert!(!out.to_string().contains("123456789012"));
    }

    fn fill(ts_ms: i64, pnl: Option<f64>) -> PaperFill {
        PaperFill {
            ts_ms,
            symbol: "SOLUSDT".into(),
            side: "buy".into(),
            position_side: "long".into(),
            qty: 1.0,
            price: 1.0,
            fee: 0.25,
            pnl,
            funding_rate: None,
            reason: "entry".into(),
            maker: None,
            source: "pbtb1",
        }
    }

    #[test]
    fn paper_fills_keep_the_newest_and_total_over_all() {
        let fills: Vec<PaperFill> = (1..=5).map(|t| fill(t, Some(1.0))).collect();
        let out = paper_fills("b", &fills, 2);
        assert_eq!(out["total"], json!(5));
        assert_eq!(out["truncated"], json!(true));
        assert_eq!(out["fees"], json!(1.25));
        assert_eq!(out["realized_pnl"], json!(5.0));
        let ts: Vec<i64> = out["fills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["ts_ms"].as_i64().unwrap())
            .collect();
        assert_eq!(ts, vec![4, 5]);
    }

    #[test]
    fn funding_is_totalled_apart_from_the_trades() {
        let paid = PaperFill {
            reason: "funding".into(),
            fee: 0.0,
            ..fill(2, Some(-0.5))
        };
        let out = paper_fills("b", &[fill(1, Some(1.0)), paid], 10);
        assert_eq!((&out["total"], &out["trades"]), (&json!(2), &json!(1)));
        assert_eq!(out["realized_pnl"], json!(1.0));
        assert_eq!(out["funding"], json!(-0.5));
    }

    #[test]
    fn paper_fills_without_pnl_report_none() {
        let out = paper_fills("b", &[fill(1, None)], 10);
        assert_eq!(out["realized_pnl"], Value::Null);
        assert_eq!(out["truncated"], json!(false));
    }
}
