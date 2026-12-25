//! What every bot holds against its account right now, for the console's bot
//! list. Runs every few minutes: a real bot's balance and positions are read
//! from its exchange, a paper bot's from its simulated account and priced at
//! Bybit's mark. The API cannot read Bybit accounts itself: those keys
//! answer only to the address this function goes out from.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::stream::{self, StreamExt};
use lambda_runtime::tracing;
use tokio::sync::OnceCell;

use pbtb_rust::domain::Bot;
use pbtb_rust::domain::exchange::Exchange;
use pbtb_rust::domain::exposure::{Exposure, ExposureRepository};
use pbtb_rust::domain::paperfill::{PaperAccount, PaperFillRepository};

use crate::AppState;
use crate::{bybit, hyperliquid};

/// The `detail.job` of the rule's event.
pub const JOB: &str = "exposure";

const BOTS_AT_ONCE: usize = 4;
/// One slow account must not hold up the others' figures past the next run.
const BOT_TIMEOUT: Duration = Duration::from_secs(20);

type Marks = HashMap<String, f64>;

/// An account's balance without unrealized PnL, and the value of what it holds.
#[derive(Debug, Default, PartialEq)]
pub struct Holdings {
    pub balance: f64,
    pub long_value: f64,
    pub short_value: f64,
}

pub fn is_exposure_event(detail: &serde_json::Value) -> bool {
    detail.get("job").and_then(|j| j.as_str()) == Some(JOB)
}

/// Read every bot and replace each tenant's figures. A bot that cannot be read
/// is left out, so the console shows it as unknown rather than at an old value.
pub async fn run(state: &AppState) -> Result<()> {
    let bots = state.bots.find_all().await.context("list bots")?;
    let marks = &OnceCell::new();
    let read: Vec<(&Bot, Result<Option<Exposure>>)> = stream::iter(&bots)
        .map(|bot| async move {
            let read = tokio::time::timeout(BOT_TIMEOUT, read_bot(state, bot, marks))
                .await
                .unwrap_or_else(|_| Err(anyhow!("timed out")));
            (bot, read)
        })
        .buffer_unordered(BOTS_AT_ONCE)
        .collect()
        .await;

    let mut tenants: HashMap<&str, HashMap<String, Exposure>> = HashMap::new();
    let (mut ok, mut unknown, mut failed) = (0u32, 0u32, 0u32);
    for (bot, read) in read {
        let tenant = tenants.entry(&bot.user_id).or_default();
        match read {
            Ok(Some(exposure)) => {
                ok += 1;
                tenant.insert(bot.id.clone(), exposure);
            }
            Ok(None) => unknown += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(bot_id = %bot.id, "failed to read the bot's exposure: {e:#}");
            }
        }
    }
    let mut unwritten = 0u32;
    for (user_id, exposures) in &tenants {
        if let Err(e) = state.exposures.put(user_id, exposures).await {
            unwritten += 1;
            tracing::warn!(user_id, "failed to write the tenant's exposures: {e:#}");
        }
    }
    tracing::info!(ok, unknown, failed, "exposure collection finished");
    if unwritten > 0 {
        bail!("{unwritten} of {} tenants not written", tenants.len());
    }
    Ok(())
}

/// `None` where there is nothing to tell: no keys stored, a paper bot that has
/// not run yet, or positions against no balance.
async fn read_bot(
    state: &AppState,
    bot: &Bot,
    marks: &OnceCell<Marks>,
) -> Result<Option<Exposure>> {
    let holdings = if bot.is_paper() {
        let account = state
            .paper_fills
            .account(&bot.user_id, &bot.id)
            .await
            .context("read paper account")?;
        let Some(account) = account else {
            return Ok(None);
        };
        if account.positions.is_empty() {
            Holdings::default()
        } else {
            let marks = marks
                .get_or_try_init(|| bybit::fetch_marks(&state.http, &state.configs.bybit))
                .await
                .context("fetch mark prices")?;
            paper_holdings(&account, marks)?
        }
    } else {
        let Some(creds) = state
            .api_keys
            .get(&bot.user_id, &bot.id)
            .await
            .context("read api keys")?
        else {
            return Ok(None);
        };
        match bot.exchange {
            Exchange::Bybit => {
                bybit::fetch_holdings(&state.http, &state.configs.bybit, &creds.key, &creds.secret)
                    .await?
            }
            Exchange::Hyperliquid => {
                hyperliquid::fetch_holdings(&state.http, &state.configs.hyperliquid, &creds.key)
                    .await?
            }
        }
    };
    Ok(Exposure::new(
        crate::wall_ms() / 1000,
        holdings.balance,
        holdings.long_value,
        holdings.short_value,
    ))
}

/// Bybit's symbol for either runtime's spelling: `SOL/USDT:USDT` and `SOLUSDT`
/// are both `SOLUSDT`.
fn bybit_symbol(symbol: &str) -> String {
    symbol
        .split(':')
        .next()
        .unwrap_or_default()
        .replace('/', "")
}

fn paper_holdings(account: &PaperAccount, marks: &Marks) -> Result<Holdings> {
    let mut held = Holdings {
        balance: account.balance,
        ..Holdings::default()
    };
    for p in &account.positions {
        let mark = marks
            .get(&bybit_symbol(&p.symbol))
            .ok_or_else(|| anyhow!("no mark price for {}", p.symbol))?;
        let value = mark * p.qty;
        if p.position_side == "short" {
            held.short_value += value;
        } else {
            held.long_value += value;
        }
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pbtb_rust::domain::paperfill::PaperPosition;
    use serde_json::json;

    fn account(positions: &[(&str, &str, f64)]) -> PaperAccount {
        PaperAccount {
            saved_ms: 1,
            balance: 1000.0,
            positions: positions
                .iter()
                .map(|(symbol, side, qty)| PaperPosition {
                    symbol: symbol.to_string(),
                    position_side: side.to_string(),
                    qty: *qty,
                    entry_price: 1.0,
                })
                .collect(),
            source: "rs",
        }
    }

    #[test]
    fn only_the_exposure_job_is_this_ones() {
        assert!(is_exposure_event(&json!({"job": "exposure"})));
        assert!(!is_exposure_event(&json!({"job": "raw-archive"})));
        assert!(!is_exposure_event(&json!({})));
    }

    #[test]
    fn a_paper_account_is_valued_at_the_mark_per_side() {
        let marks = Marks::from([("SOLUSDT".into(), 100.0), ("HYPEUSDT".into(), 50.0)]);
        let held = paper_holdings(
            &account(&[
                ("SOL/USDT:USDT", "long", 3.0),
                ("SOLUSDT", "long", 1.0),
                ("HYPEUSDT", "short", 10.0),
            ]),
            &marks,
        )
        .unwrap();
        assert_eq!(
            held,
            Holdings {
                balance: 1000.0,
                long_value: 400.0,
                short_value: 500.0,
            }
        );
    }

    #[test]
    fn a_position_without_a_price_is_a_fault_not_a_smaller_exposure() {
        assert!(paper_holdings(&account(&[("GONEUSDT", "long", 1.0)]), &Marks::new()).is_err());
    }
}
