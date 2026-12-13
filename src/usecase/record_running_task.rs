use crate::domain::runtime::{BotRuntime, BotRuntimeRepository, ClaimNote};
use anyhow::Result;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum RecordRunningOutcome {
    Recorded {
        version: i64,
    },
    /// Kept on a claim with no task id attached yet; the launcher's attach
    /// settles the row if the ids match.
    NotedOnClaim,
    SkippedStale,
}

/// Records observed-running state for a bot whose ECS task reached RUNNING,
/// driven by the ECS Task State Change Lambda.
///
/// This is an observation, not a restart: it sets phase + task_id, preserves the
/// version/restart counter, and never starts or stops a task. `observed_at` is the
/// EventBridge event time. `BotRuntime::admits_running_of` decides whether it may
/// record: a late/reordered RUNNING must not flip a stopped bot back to running,
/// and the RUNNING of the launch a `starting` claim made must land even when the
/// launcher's clock stamped the claim ahead of the event. A RUNNING that reaches
/// a claim before its task id is attached is kept on the claim for the attach to
/// settle. The repository enforces the same rule atomically.
pub struct RecordRunningTaskUseCase {
    runtimes: Arc<dyn BotRuntimeRepository>,
}

impl RecordRunningTaskUseCase {
    pub fn new(runtimes: Arc<dyn BotRuntimeRepository>) -> Self {
        Self { runtimes }
    }

    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
        observed_at: i64,
    ) -> Result<RecordRunningOutcome> {
        let existing = self.runtimes.find(user_id, bot_id).await?;

        if let Some(prev) = &existing
            && !prev.admits_running_of(task_id, observed_at)
        {
            if prev.holds_unattached_claim() {
                let note = self
                    .runtimes
                    .note_running_on_claim(user_id, bot_id, task_id)
                    .await?;
                return Ok(match note {
                    ClaimNote::Kept => RecordRunningOutcome::NotedOnClaim,
                    ClaimNote::Settled => RecordRunningOutcome::Recorded {
                        version: prev.version.max(1),
                    },
                    ClaimNote::Untouched => RecordRunningOutcome::SkippedStale,
                });
            }
            return Ok(RecordRunningOutcome::SkippedStale);
        }

        // Preserve the restart/generation counter; observing a running task is not a restart.
        let version = existing.map(|r| r.version).unwrap_or(0).max(1);

        self.runtimes
            .record(&BotRuntime::running(
                user_id.to_string(),
                bot_id.to_string(),
                task_id.to_string(),
                version,
                observed_at,
            ))
            .await?;

        Ok(RecordRunningOutcome::Recorded { version })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::DomainError;
    use crate::domain::runtime::RuntimePhase;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct InMemoryRuntimes {
        runtimes: Mutex<HashMap<(String, String), BotRuntime>>,
        noted: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl BotRuntimeRepository for InMemoryRuntimes {
        async fn find(
            &self,
            user_id: &str,
            bot_id: &str,
        ) -> Result<Option<BotRuntime>, DomainError> {
            Ok(self
                .runtimes
                .lock()
                .unwrap()
                .get(&(user_id.to_string(), bot_id.to_string()))
                .cloned())
        }
        async fn record(&self, runtime: &BotRuntime) -> Result<(), DomainError> {
            self.runtimes.lock().unwrap().insert(
                (runtime.user_id.clone(), runtime.bot_id.clone()),
                runtime.clone(),
            );
            Ok(())
        }
        async fn adopt_pending_task(
            &self,
            _u: &str,
            _b: &str,
            _task_id: &str,
            _claimed_at: i64,
        ) -> Result<bool, DomainError> {
            Ok(false)
        }
        async fn note_running_on_claim(
            &self,
            _user_id: &str,
            _bot_id: &str,
            task_id: &str,
        ) -> Result<ClaimNote, DomainError> {
            self.noted.lock().unwrap().push(task_id.to_string());
            Ok(ClaimNote::Kept)
        }
    }

    #[tokio::test]
    async fn records_running_for_new_bot_at_version_one() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc.execute("u", "b", "task-1", 1_700_000_000).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::Recorded { version: 1 });

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Running);
        assert_eq!(rt.task_id.as_deref(), Some("task-1"));
        assert_eq!(rt.version, 1);
        assert_eq!(rt.observed_at, 1_700_000_000);
    }

    #[tokio::test]
    async fn preserves_version_from_prior_runtime() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        runtimes
            .record(&BotRuntime::running(
                "u".into(),
                "b".into(),
                "task-old".into(),
                7,
                1_699_000_000,
            ))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc
            .execute("u", "b", "task-new", 1_700_000_000)
            .await
            .unwrap();
        assert_eq!(outcome, RecordRunningOutcome::Recorded { version: 7 });

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.task_id.as_deref(), Some("task-new"));
        assert_eq!(
            rt.version, 7,
            "observation must not bump the restart counter"
        );
    }

    #[tokio::test]
    async fn skips_stale_event_older_than_last_observation() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // We already observed a stop at t=2000.
        runtimes
            .record(&BotRuntime::stopped("u".into(), "b".into(), 3, 2000))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        // A reordered RUNNING event timestamped t=1000 must not resurrect it.
        let outcome = uc.execute("u", "b", "task-stale", 1000).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::SkippedStale);

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(
            rt.phase,
            RuntimePhase::Stopped,
            "stale running must not flip it back to running"
        );
    }

    #[tokio::test]
    async fn skips_running_at_same_second_as_recorded_stopping() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // A user Stop stamped Stopping at t=2000.
        runtimes
            .record(&BotRuntime::stopping(
                "u".into(),
                "b".into(),
                "task-down".into(),
                3,
                2000,
            ))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        // A reordered RUNNING on the same second must not flip a stopping task back.
        let outcome = uc.execute("u", "b", "task-tie", 2000).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::SkippedStale);

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopping);
    }

    #[tokio::test]
    async fn skips_running_at_same_second_as_recorded_stop() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // Stop observed at t=2000.
        runtimes
            .record(&BotRuntime::stopped("u".into(), "b".into(), 3, 2000))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        // A RUNNING event on the SAME second must not resurrect the stop (tie -> stopped wins).
        let outcome = uc.execute("u", "b", "task-tie", 2000).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::SkippedStale);

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
    }

    fn claim(task_id: Option<&str>, stamp: i64) -> BotRuntime {
        BotRuntime {
            user_id: "u".into(),
            bot_id: "b".into(),
            task_id: task_id.map(str::to_string),
            phase: RuntimePhase::Starting,
            version: 4,
            observed_at: stamp,
            pending_task_ids: Vec::new(),
        }
    }

    #[tokio::test]
    async fn records_running_of_the_claimed_task_older_than_the_claim() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // A launcher whose clock runs ahead stamped the claim at t=2010, then
        // attached task-new; ECS stamped its RUNNING at t=2001.
        runtimes
            .record(&claim(Some("task-new"), 2010))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc.execute("u", "b", "task-new", 2001).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::Recorded { version: 4 });

        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Running);
        assert_eq!(rt.task_id.as_deref(), Some("task-new"));
    }

    #[tokio::test]
    async fn keeps_running_older_than_an_unattached_claim_on_the_claim() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // The RUNNING beat attach_started_task, and the claim's stamp is ahead.
        runtimes.record(&claim(None, 2010)).await.unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc.execute("u", "b", "task-new", 2001).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::NotedOnClaim);
        assert_eq!(
            *runtimes.noted.lock().unwrap(),
            vec!["task-new".to_string()]
        );
        assert_eq!(
            runtimes.find("u", "b").await.unwrap().unwrap().phase,
            RuntimePhase::Starting,
            "only the attach, which knows the launched id, may settle the claim"
        );
    }

    #[tokio::test]
    async fn skips_running_of_another_task_older_than_the_claim() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        runtimes
            .record(&claim(Some("task-new"), 2010))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        // A late RUNNING of the task the claim replaced must not take the row.
        let outcome = uc.execute("u", "b", "task-old", 2001).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::SkippedStale);
        assert!(runtimes.noted.lock().unwrap().is_empty());
        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Starting);
        assert_eq!(rt.task_id.as_deref(), Some("task-new"));
    }

    #[tokio::test]
    async fn skips_running_of_another_task_newer_than_the_claim() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        // A launcher whose clock runs behind stamped the claim at t=2000; a
        // redelivered RUNNING of the task it replaced carries t=2010.
        runtimes
            .record(&claim(Some("task-new"), 2000))
            .await
            .unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc.execute("u", "b", "task-old", 2010).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::SkippedStale);
        let rt = runtimes.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Starting);
        assert_eq!(rt.task_id.as_deref(), Some("task-new"));
    }

    #[tokio::test]
    async fn keeps_running_newer_than_an_unattached_claim_on_the_claim() {
        let runtimes = Arc::new(InMemoryRuntimes::default());
        runtimes.record(&claim(None, 2000)).await.unwrap();
        let uc = RecordRunningTaskUseCase::new(runtimes.clone());

        let outcome = uc.execute("u", "b", "task-old", 2010).await.unwrap();
        assert_eq!(outcome, RecordRunningOutcome::NotedOnClaim);
        assert_eq!(
            runtimes.find("u", "b").await.unwrap().unwrap().phase,
            RuntimePhase::Starting,
            "a claim's stamp orders nothing; only the attach may settle it"
        );
    }
}
