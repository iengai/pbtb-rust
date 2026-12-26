use crate::domain::bot::BotRepository;
use crate::domain::error::DomainError;
use crate::domain::identity::{IdentityRepository, PROVIDER_TELEGRAM};
use crate::domain::messenger::UserMessenger;
use crate::usecase::reconcile_stopped_task::StopInfo;
use std::sync::Arc;

/// Tells the account behind a bot that its task stopped and nothing will
/// relaunch it, or that it was relaunched after ending itself over a planning
/// stall.
/// It also tells an operator account when a task of an ECS service stops.
///
/// The task-state lambda relaunches only an OOM, a plan-stall exit or a
/// restart's own stop; every other stop of an enabled bot (pb-runner's restart
/// limit, a crash, a hand-run `stop-task`) leaves the bot down until someone
/// runs it again, and the owner would otherwise learn of it only by looking.
pub struct NotifyBotStoppedUseCase {
    bots: Arc<dyn BotRepository>,
    identities: Arc<dyn IdentityRepository>,
    messenger: Arc<dyn UserMessenger>,
}

impl NotifyBotStoppedUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        identities: Arc<dyn IdentityRepository>,
        messenger: Arc<dyn UserMessenger>,
    ) -> Self {
        Self {
            bots,
            identities,
            messenger,
        }
    }

    /// Message every Telegram identity `user_id` holds. Returns how many
    /// messages were delivered; a failed send to one chat does not stop the
    /// others, and only fails the call when nothing was delivered.
    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
        stop: &StopInfo,
    ) -> Result<usize, DomainError> {
        self.deliver(user_id, bot_id, |name| stopped_text(name, stop))
            .await
    }

    /// The same delivery for a bot the lambda relaunched after it ended itself
    /// over a planning stall: it trades again, but the owner should know.
    pub async fn execute_stall_restarted(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
    ) -> Result<usize, DomainError> {
        self.deliver(user_id, bot_id, |name| stall_restarted_text(name, task_id))
            .await
    }

    /// Tells the operator account `user_id` that a task of the ECS service
    /// `service` (the market recorder) stopped; the service starts a new one.
    pub async fn execute_service_stopped(
        &self,
        user_id: &str,
        service: &str,
        stop: &StopInfo,
    ) -> Result<usize, DomainError> {
        self.send_to(user_id, &service_stopped_text(service, stop))
            .await
    }

    async fn deliver(
        &self,
        user_id: &str,
        bot_id: &str,
        text_for: impl FnOnce(&str) -> String,
    ) -> Result<usize, DomainError> {
        // The name is what the user sees in the bot list; a failed read still
        // sends, naming the bot by id.
        let name = match self.bots.find(user_id, bot_id).await {
            Ok(Some(bot)) => bot.name,
            _ => bot_id.to_string(),
        };
        self.send_to(user_id, &text_for(&name)).await
    }

    /// Sends `text` to every Telegram identity of `user_id`.
    async fn send_to(&self, user_id: &str, text: &str) -> Result<usize, DomainError> {
        let chats: Vec<i64> = self
            .identities
            .links_of(user_id)
            .await?
            .into_iter()
            .filter(|(provider, _)| provider == PROVIDER_TELEGRAM)
            .filter_map(|(_, subject)| subject.parse().ok())
            .collect();

        let mut delivered = 0;
        let mut last_err = None;
        for chat_id in chats {
            match self.messenger.send(chat_id, text).await {
                Ok(()) => delivered += 1,
                Err(e) => {
                    tracing::warn!(user_id, error = %e, "stop notification not delivered");
                    last_err = Some(e);
                }
            }
        }
        match (delivered, last_err) {
            (0, Some(e)) => Err(e),
            _ => Ok(delivered),
        }
    }
}

fn service_stopped_text(service: &str, stop: &StopInfo) -> String {
    let mut text = format!(
        "⚠️ Service \"{service}\" stopped a task.\nExit code: {} ({})",
        stop.exit_code, stop.stop_code
    );
    if let Some(reason) = stop.stopped_reason.as_deref().filter(|r| !r.is_empty()) {
        text.push_str(&format!("\nReason: {reason}"));
    }
    text.push_str("\nECS starts a new task; if this repeats, check the service's logs.");
    text
}

fn stall_restarted_text(name: &str, task_id: &str) -> String {
    format!(
        "⚠️ Bot \"{name}\" accepted no new order plan for too long and ended itself; it was restarted (task {task_id}).\nIf this repeats, check its logs for \"ordinary planning\"."
    )
}

fn stopped_text(name: &str, stop: &StopInfo) -> String {
    let mut text = format!(
        "⚠️ Bot \"{name}\" stopped and was not restarted.\nExit code: {} ({})",
        stop.exit_code, stop.stop_code
    );
    if stop.hit_restart_limit() {
        text.push_str("\nThe runner hit its daily restart limit (live.max_n_restarts_per_day), usually after repeated order or planning errors; check its logs.");
    }
    if stop.is_paper_liquidated() {
        text.push_str("\nIts paper account was liquidated (爆仓): the losses reached its maintenance margin and the balance is 0.");
    }
    if let Some(reason) = stop.stopped_reason.as_deref().filter(|r| !r.is_empty()) {
        text.push_str(&format!("\nReason: {reason}"));
    }
    text.push_str("\nIt stays stopped until you run it again.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::bot::Bot;
    use crate::domain::identity::{LinkOutcome, LinkedIdentity, PROVIDER_WORKOS};
    use async_trait::async_trait;
    use std::sync::Mutex;

    struct Links(Vec<(String, String)>);

    #[async_trait]
    impl IdentityRepository for Links {
        async fn find_link(&self, _: &str, _: &str) -> Result<Option<LinkedIdentity>, DomainError> {
            Ok(None)
        }
        async fn link(
            &self,
            _: &str,
            _: &str,
            _: &LinkedIdentity,
        ) -> Result<LinkOutcome, DomainError> {
            Ok(LinkOutcome::Linked)
        }
        async fn links_of(&self, _: &str) -> Result<Vec<(String, String)>, DomainError> {
            Ok(self.0.clone())
        }
        async fn unlink(&self, _: &str, _: &str, _: &str) -> Result<bool, DomainError> {
            Ok(false)
        }
    }

    struct NoBots;

    #[async_trait]
    impl BotRepository for NoBots {
        async fn find(&self, _: &str, _: &str) -> Result<Option<Bot>, DomainError> {
            Ok(None)
        }
        async fn save(&self, _: &Bot) -> Result<(), DomainError> {
            Ok(())
        }
        async fn find_by_user_id(&self, _: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(vec![])
        }
        async fn delete(&self, _: &str, _: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    /// Records every send; chats in `fail` are refused.
    #[derive(Default)]
    struct Outbox {
        sent: Mutex<Vec<(i64, String)>>,
        fail: Vec<i64>,
    }

    #[async_trait]
    impl UserMessenger for Outbox {
        async fn send(&self, chat_id: i64, text: &str) -> Result<(), DomainError> {
            if self.fail.contains(&chat_id) {
                return Err(DomainError::InvalidConfig("refused".into()));
            }
            self.sent.lock().unwrap().push((chat_id, text.to_string()));
            Ok(())
        }
    }

    fn stop(exit_code: i32) -> StopInfo {
        StopInfo {
            exit_code,
            stop_code: "EssentialContainerExited".into(),
            stopped_reason: Some("Essential container in task exited".into()),
        }
    }

    fn usecase(links: Vec<(&str, &str)>, outbox: Arc<Outbox>) -> NotifyBotStoppedUseCase {
        let links = links
            .into_iter()
            .map(|(p, s)| (p.to_string(), s.to_string()))
            .collect();
        NotifyBotStoppedUseCase::new(Arc::new(NoBots), Arc::new(Links(links)), outbox)
    }

    #[tokio::test]
    async fn only_telegram_identities_are_messaged() {
        let outbox = Arc::new(Outbox::default());
        let uc = usecase(
            vec![
                (PROVIDER_WORKOS, "user_01"),
                (PROVIDER_TELEGRAM, "5351347639"),
            ],
            outbox.clone(),
        );
        assert_eq!(uc.execute("u", "b", &stop(30)).await.unwrap(), 1);
        let sent = outbox.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, 5351347639);
    }

    #[tokio::test]
    async fn no_telegram_identity_sends_nothing() {
        let outbox = Arc::new(Outbox::default());
        let uc = usecase(vec![(PROVIDER_WORKOS, "user_01")], outbox.clone());
        assert_eq!(uc.execute("u", "b", &stop(30)).await.unwrap(), 0);
        assert!(outbox.sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_refused_chat_does_not_stop_the_others() {
        let outbox = Arc::new(Outbox {
            fail: vec![1],
            ..Default::default()
        });
        let uc = usecase(
            vec![(PROVIDER_TELEGRAM, "1"), (PROVIDER_TELEGRAM, "2")],
            outbox.clone(),
        );
        assert_eq!(uc.execute("u", "b", &stop(1)).await.unwrap(), 1);
        assert_eq!(outbox.sent.lock().unwrap()[0].0, 2);
    }

    #[tokio::test]
    async fn nothing_delivered_is_an_error() {
        let outbox = Arc::new(Outbox {
            fail: vec![1],
            ..Default::default()
        });
        let uc = usecase(vec![(PROVIDER_TELEGRAM, "1")], outbox);
        assert!(uc.execute("u", "b", &stop(1)).await.is_err());
    }

    #[tokio::test]
    async fn a_stall_restart_names_the_bot_and_the_new_task() {
        let outbox = Arc::new(Outbox::default());
        let uc = usecase(vec![(PROVIDER_TELEGRAM, "5351347639")], outbox.clone());
        assert_eq!(
            uc.execute_stall_restarted("u", "b", "task-new")
                .await
                .unwrap(),
            1
        );
        let sent = outbox.sent.lock().unwrap();
        assert!(sent[0].1.contains("\"b\""));
        assert!(sent[0].1.contains("task-new"));
        assert!(sent[0].1.contains("restarted"));
    }

    #[tokio::test]
    async fn a_service_stop_names_the_service_and_its_exit() {
        let outbox = Arc::new(Outbox::default());
        let uc = usecase(vec![(PROVIDER_TELEGRAM, "5351347639")], outbox.clone());
        assert_eq!(
            uc.execute_service_stopped("op", "scalable-cluster-dev-market-recorder", &stop(1))
                .await
                .unwrap(),
            1
        );
        let sent = outbox.sent.lock().unwrap();
        assert!(
            sent[0]
                .1
                .contains("\"scalable-cluster-dev-market-recorder\"")
        );
        assert!(
            sent[0]
                .1
                .contains("Exit code: 1 (EssentialContainerExited)")
        );
        assert!(sent[0].1.contains("ECS starts a new task"));
    }

    #[test]
    fn the_restart_limit_exit_is_explained() {
        let text = stopped_text("paper2", &stop(30));
        assert!(text.contains("\"paper2\""));
        assert!(text.contains("Exit code: 30 (EssentialContainerExited)"));
        assert!(text.contains("max_n_restarts_per_day"));
        assert!(text.contains("Reason: Essential container in task exited"));
    }

    #[test]
    fn a_paper_liquidation_is_explained() {
        let text = stopped_text("ena", &stop(32));
        assert!(text.contains("liquidated"));
        assert!(!text.contains("restart limit"));
    }

    #[test]
    fn other_exits_carry_no_restart_limit_hint() {
        let text = stopped_text("abot", &stop(1));
        assert!(!text.contains("max_n_restarts_per_day"));
    }
}
