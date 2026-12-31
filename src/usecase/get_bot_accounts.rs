use crate::domain::bot::{Bot, BotRepository};
use crate::domain::configswitch::{ConfigSwitchRepository, TotalsStart};
use crate::domain::error::DomainError;
use crate::domain::livefill::LiveFillRepository;
use crate::domain::paperfill::{PaperAccount, PaperFillRepository};
use crate::domain::returncurve::{Capital, ReturnCurveRepository};
use futures_util::stream::{self, StreamExt};
use std::sync::Arc;

const READS_AT_ONCE: usize = 8;

/// What a bot's account holds and has made.
#[derive(Debug, Clone, PartialEq)]
pub struct BotAccount {
    pub bot_id: String,
    /// `None` where none was recorded yet, no store of real accounts is
    /// configured, or the read failed.
    pub account: Option<PaperAccount>,
    /// Realized PnL after fees and funding: of a real account since `start`,
    /// of a paper one since it was opened. `None` where it cannot be told.
    pub realized_net: Option<f64>,
    /// `None` on a paper bot, and where the read failed.
    pub start: Option<TotalsStart>,
    /// The money behind a real account's figures; `None` like `realized_net`
    /// or `start`, or until the collector has recorded the money paid in.
    pub stake: Option<Stake>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stake {
    /// What the account held at `start` and every deposit since.
    pub put_in: f64,
    /// What its return series counts as realized before `start`.
    pub realized_before: f64,
}

/// The accounts of all of a tenant's bots at once, for a listing. Everything
/// is read under the caller's own `user_id`.
pub struct GetBotAccountsUseCase {
    bots: Arc<dyn BotRepository>,
    paper: Arc<dyn PaperFillRepository>,
    /// `None` where no chart bucket is configured; a real bot then has no
    /// account to show.
    live: Option<Arc<dyn LiveFillRepository>>,
    switches: Arc<dyn ConfigSwitchRepository>,
    /// `None` like `live`.
    curves: Option<Arc<dyn ReturnCurveRepository>>,
}

impl GetBotAccountsUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        paper: Arc<dyn PaperFillRepository>,
        live: Option<Arc<dyn LiveFillRepository>>,
        switches: Arc<dyn ConfigSwitchRepository>,
        curves: Option<Arc<dyn ReturnCurveRepository>>,
    ) -> Self {
        Self {
            bots,
            paper,
            live,
            switches,
            curves,
        }
    }

    /// A bot whose account cannot be read keeps its place without figures: it
    /// must not cost the caller the others'.
    pub async fn execute(&self, user_id: &str) -> Result<Vec<BotAccount>, DomainError> {
        let bots = self.bots.find_by_user_id(user_id).await?;
        Ok(stream::iter(bots)
            .map(|bot| async move {
                let read = if bot.is_paper() {
                    self.paper_account(&bot).await
                } else {
                    self.live_account(&bot).await
                };
                read.unwrap_or_else(|e| {
                    tracing::warn!(bot_id = %bot.id, error = %e, "account read failed for the listing");
                    BotAccount {
                        bot_id: bot.id,
                        account: None,
                        realized_net: None,
                        start: None,
                        stake: None,
                    }
                })
            })
            .buffered(READS_AT_ONCE)
            .collect()
            .await)
    }

    async fn paper_account(&self, bot: &Bot) -> Result<BotAccount, DomainError> {
        let account = self.paper.account(&bot.user_id, &bot.id).await?;
        let realized_net = account
            .as_ref()
            .and_then(|a| a.net_since_opening(bot.paper_balance()));
        Ok(BotAccount {
            bot_id: bot.id.clone(),
            account,
            realized_net,
            start: None,
            stake: None,
        })
    }

    async fn live_account(&self, bot: &Bot) -> Result<BotAccount, DomainError> {
        let capital = async {
            match &self.curves {
                Some(curves) => curves.capital(&bot.user_id, &bot.id).await,
                None => Ok(Capital::default()),
            }
        };
        let (switches, capital) =
            tokio::try_join!(self.switches.list_for_bot(&bot.user_id, &bot.id), capital,)?;
        let start = TotalsStart::of(capital.refunded_at, &switches, bot.created_at);
        let (account, period) = match &self.live {
            Some(live) => tokio::try_join!(
                live.account(&bot.user_id, &bot.id),
                live.period(&bot.user_id, &bot.id, start.since_ms),
            )?,
            None => (None, None),
        };
        let realized_net = period.and_then(|p| p.totals.net());
        Ok(BotAccount {
            bot_id: bot.id.clone(),
            account,
            realized_net,
            start: Some(start),
            stake: realized_net.and_then(|net| {
                Some(Stake {
                    put_in: capital.put_in(start.since_ms, net)?,
                    realized_before: capital.realized_before(net),
                })
            }),
        })
    }
}
