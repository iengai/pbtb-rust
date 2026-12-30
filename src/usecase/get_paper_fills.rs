use crate::domain::bot::BotRepository;
use crate::domain::error::DomainError;
use crate::domain::paperfill::{PaperAccount, PaperFill, PaperFillRepository};
use std::sync::Arc;

pub enum PaperAccountOutcome {
    /// The running account; `None` before the bot's first run saves one.
    Account(Option<PaperAccount>),
    /// The bot trades a real exchange account.
    NotPaper,
    NotFound,
}

pub enum PaperFillsOutcome {
    /// Every recorded fill, oldest first.
    Fills(Vec<PaperFill>),
    /// The bot trades a real exchange account, where its trades are kept.
    NotPaper,
    NotFound,
}

/// A paper bot's simulated trades and account for its owner. The bot is looked
/// up under the caller's own `user_id` and its records are read under the same tenant,
/// so another account's bot of the same name is simply not there.
pub struct GetPaperFillsUseCase {
    bots: Arc<dyn BotRepository>,
    fills: Arc<dyn PaperFillRepository>,
}

impl GetPaperFillsUseCase {
    pub fn new(bots: Arc<dyn BotRepository>, fills: Arc<dyn PaperFillRepository>) -> Self {
        Self { bots, fills }
    }

    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<PaperFillsOutcome, DomainError> {
        let Some(bot) = self.bots.find(user_id, bot_id).await? else {
            return Ok(PaperFillsOutcome::NotFound);
        };
        if !bot.is_paper() {
            return Ok(PaperFillsOutcome::NotPaper);
        }
        Ok(PaperFillsOutcome::Fills(
            self.fills.list(user_id, &bot.id).await?,
        ))
    }

    /// The simulated account's balance, open positions and waiting orders.
    pub async fn account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<PaperAccountOutcome, DomainError> {
        let Some(bot) = self.bots.find(user_id, bot_id).await? else {
            return Ok(PaperAccountOutcome::NotFound);
        };
        if !bot.is_paper() {
            return Ok(PaperAccountOutcome::NotPaper);
        }
        Ok(PaperAccountOutcome::Account(
            self.fills.account(user_id, &bot.id).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::bot::Bot;
    use crate::domain::exchange::Exchange;
    use crate::domain::paperfill::ClosedPaperAccount;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct InMemoryBots {
        rows: Mutex<HashMap<(String, String), Bot>>,
    }
    #[async_trait]
    impl BotRepository for InMemoryBots {
        async fn find(&self, user_id: &str, bot_id: &str) -> Result<Option<Bot>, DomainError> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(&(user_id.to_string(), bot_id.to_string()))
                .cloned())
        }
        async fn save(&self, bot: &Bot) -> Result<(), DomainError> {
            self.rows
                .lock()
                .unwrap()
                .insert((bot.user_id.clone(), bot.id.clone()), bot.clone());
            Ok(())
        }
        async fn find_by_user_id(&self, _u: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(self.rows.lock().unwrap().values().cloned().collect())
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    /// Records which tenant it was asked for and answers one fill.
    #[derive(Default)]
    struct OneFill {
        asked: Mutex<Vec<(String, String)>>,
    }
    #[async_trait]
    impl PaperFillRepository for OneFill {
        async fn list(&self, user_id: &str, bot_id: &str) -> Result<Vec<PaperFill>, DomainError> {
            self.asked
                .lock()
                .unwrap()
                .push((user_id.to_string(), bot_id.to_string()));
            Ok(vec![PaperFill {
                ts_ms: 1,
                symbol: "BTC/USDT:USDT".into(),
                side: "buy".into(),
                position_side: "long".into(),
                qty: 1.0,
                price: 1.0,
                fee: 0.0,
                pnl: Some(0.0),
                funding_rate: None,
                reason: "entry_initial_normal_long".into(),
                maker: Some(true),
                source: "rs",
            }])
        }

        async fn account(
            &self,
            _user_id: &str,
            _bot_id: &str,
        ) -> Result<Option<PaperAccount>, DomainError> {
            Ok(Some(PaperAccount {
                saved_ms: 1,
                balance: 1000.0,
                starting_balance: None,
                positions: Vec::new(),
                orders: None,
                source: "rs",
            }))
        }

        async fn list_closed(
            &self,
            _user_id: &str,
            _bot_id: &str,
        ) -> Result<Vec<ClosedPaperAccount>, DomainError> {
            Ok(Vec::new())
        }
    }

    async fn setup() -> (GetPaperFillsUseCase, Arc<OneFill>) {
        let bots = Arc::new(InMemoryBots::default());
        for (user, name, key) in [
            ("u", "pp", "paper"),
            ("u", "real", "ak"),
            ("v", "other", "paper"),
        ] {
            bots.save(&Bot::create(
                user.into(),
                Exchange::Bybit,
                name.into(),
                key.into(),
                "1000".into(),
                1,
            ))
            .await
            .unwrap();
        }
        let fills = Arc::new(OneFill::default());
        (GetPaperFillsUseCase::new(bots, fills.clone()), fills)
    }

    #[tokio::test]
    async fn a_paper_bot_reads_its_fills_under_its_owner() {
        let (uc, fills) = setup().await;
        let PaperFillsOutcome::Fills(list) = uc.execute("u", "pp").await.unwrap() else {
            panic!("expected fills");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(
            *fills.asked.lock().unwrap(),
            vec![("u".into(), "pp".into())]
        );
    }

    #[tokio::test]
    async fn a_real_key_bot_is_not_paper_and_reads_nothing() {
        let (uc, fills) = setup().await;
        assert!(matches!(
            uc.execute("u", "real").await.unwrap(),
            PaperFillsOutcome::NotPaper
        ));
        assert!(fills.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_tenants_bot_is_not_found() {
        let (uc, fills) = setup().await;
        assert!(matches!(
            uc.execute("u", "other").await.unwrap(),
            PaperFillsOutcome::NotFound
        ));
        assert!(fills.asked.lock().unwrap().is_empty());
    }
}
