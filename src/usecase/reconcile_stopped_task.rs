use crate::domain::bot::BotRepository;
use crate::domain::runtime::{BotRuntimeRepository, RuntimePhase, StartClaim, StartLockRepository};
use crate::usecase::engine_routing::LaunchTargetResolver;
use crate::usecase::run_task::TaskRunner;
use crate::usecase::stop_task::{RESTART_REASON, TaskController};
use anyhow::Result;
use std::sync::Arc;

/// Why a task stopped (parsed from the ECS event by the Lambda).
#[derive(Debug, Clone)]
pub struct StopInfo {
    pub exit_code: i32,
    pub stop_code: String,
    /// The event's `stoppedReason`: the text a `StopTask` caller gave, or ECS's
    /// own for a stop it initiated. Absent when the event carries none.
    pub stopped_reason: Option<String>,
}
/// pb-runner's exit once `live.max_n_restarts_per_day` is exceeded
/// (pb-runner docs/CONTRACT.md, "Restarts").
const EXIT_RESTART_LIMIT: i32 = 30;
/// A line 9 bot's exit when no ordinary plan was accepted for
/// `PASSIVBOT_PLAN_STALL_EXIT_S`: the Python image's
/// (iengai/passivbot `live/plan_watchdog.py`) and pb-runner's
/// (`runner/crates/runner/src/watchdog.rs`).
const EXIT_PLAN_STALLED: i32 = 31;
/// A paper account was liquidated: pb-runner's exit (`runner/docs/CONTRACT.md`)
/// and the self-built engine's (`engine/crates/engine-live`).
const EXIT_PAPER_LIQUIDATED: i32 = 32;

impl StopInfo {
    /// The runner gave up after its daily restart limit.
    pub fn hit_restart_limit(&self) -> bool {
        self.exit_code == EXIT_RESTART_LIMIT
    }
    /// The bot's simulated account was liquidated.
    pub fn is_paper_liquidated(&self) -> bool {
        self.exit_code == EXIT_PAPER_LIQUIDATED
    }
    /// The bot ended itself after planning stalled; the reconcile relaunches it.
    pub fn is_plan_stalled(&self) -> bool {
        self.exit_code == EXIT_PLAN_STALLED && !self.stop_code.contains("UserInitiated")
    }
    pub fn is_memory_related(&self) -> bool {
        self.exit_code == 137 && !self.stop_code.contains("UserInitiated")
    }
    /// A `StopTask` sent by `RestartBotUseCase`: the one user-initiated stop
    /// the bot is relaunched after.
    pub fn is_restart_requested(&self) -> bool {
        self.stop_code.contains("UserInitiated")
            && self
                .stopped_reason
                .as_deref()
                .is_some_and(|r| r.starts_with(RESTART_REASON))
    }
    /// Whether this stop is one the reconcile relaunches, desired state permitting.
    pub fn is_restartable(&self) -> bool {
        self.is_memory_related() || self.is_plan_stalled() || self.is_restart_requested()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Restarted {
        task_id: String,
    },
    SkippedNotEnabled, // user intent is OFF -> do NOT restart
    /// Not an OOM, a plan stall or a restart's own stop: the bot stays down.
    /// `newly_stopped` is false when the row already read stopped, i.e. a
    /// redelivered STOPPED for a stop that was already handled.
    SkippedNotRestartable {
        newly_stopped: bool,
    },
    SkippedSuperseded, // the stopped task is no longer current (e.g. duplicate STOPPED)
    BotNotFound,
}

pub struct ReconcileStoppedTaskUseCase {
    bots: Arc<dyn BotRepository>,
    runtimes: Arc<dyn BotRuntimeRepository>,
    locks: Arc<dyn StartLockRepository>,
    run_task: Arc<dyn TaskRunner>,
    stopper: Arc<dyn TaskController>,
    targets: Arc<dyn LaunchTargetResolver>,
}

impl ReconcileStoppedTaskUseCase {
    pub fn new(
        bots: Arc<dyn BotRepository>,
        runtimes: Arc<dyn BotRuntimeRepository>,
        locks: Arc<dyn StartLockRepository>,
        run_task: Arc<dyn TaskRunner>,
        stopper: Arc<dyn TaskController>,
        targets: Arc<dyn LaunchTargetResolver>,
    ) -> Self {
        Self {
            bots,
            runtimes,
            locks,
            run_task,
            stopper,
            targets,
        }
    }

    /// `observed_at` is the EventBridge event time (may lag wall-clock when the
    /// event is delivered late); it stamps observed-state writes so the
    /// repository's monotonic conditional write orders events consistently. `now`
    /// is fresh wall-clock seconds and stamps the start lock, so a just-claimed
    /// restart lock can never already look stale to a concurrent telebot start.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute(
        &self,
        user_id: &str,
        bot_id: &str,
        stopped_task_id: &str,
        cluster_arn: &str,
        container_name: &str,
        stop: StopInfo,
        observed_at: i64,
        now: i64,
    ) -> Result<ReconcileOutcome> {
        // Read the row up front, strongly consistent: its version goes into every
        // stopped write, and its task decides whether this event may write at all.
        let current = self.runtimes.find_consistent(user_id, bot_id).await?;
        let prev_version = current.as_ref().map(|r| r.version).unwrap_or(0);
        // A row that does not admit this task's STOPPED has moved past it (a later
        // task, or a launch claim whose id is not attached yet): the event is a
        // duplicate, late, or about a task the row never recorded, and settling
        // that row would let a Run launch beside the task or the launch.
        let superseded = current
            .as_ref()
            .is_some_and(|r| !r.admits_stopped_of(stopped_task_id));

        let bot = match self.bots.find(user_id, bot_id).await? {
            Some(b) => b,
            None => {
                // A genuinely absent bot must not be left showing Running. A read
                // *failure* (vs absence) was already propagated as Err above, so the
                // Lambda retries rather than recording stopped on a transient blip.
                if !superseded
                    && let Err(e) = self
                        .runtimes
                        .settle_stopped(user_id, bot_id, stopped_task_id, prev_version, observed_at)
                        .await
                {
                    tracing::warn!(
                        "failed to record stopped runtime for missing bot {bot_id}: {e}"
                    );
                }
                return Ok(ReconcileOutcome::BotNotFound);
            }
        };

        // The restart claim below is keyed on the row's task and would refuse this
        // event too; returning here only keeps the early exits from writing.
        if superseded {
            return Ok(ReconcileOutcome::SkippedSuperseded);
        }
        // Desired state OFF (the user stopped it) -> reflect stopped, never restart.
        if !bot.enabled {
            self.runtimes
                .settle_stopped(user_id, bot_id, stopped_task_id, prev_version, observed_at)
                .await?;
            return Ok(ReconcileOutcome::SkippedNotEnabled);
        }
        if !stop.is_restartable() {
            let newly_stopped = current
                .as_ref()
                .is_none_or(|r| r.phase != RuntimePhase::Stopped);
            self.runtimes
                .settle_stopped(user_id, bot_id, stopped_task_id, prev_version, observed_at)
                .await?;
            return Ok(ReconcileOutcome::SkippedNotRestartable { newly_stopped });
        }

        // The engine line the bot's CURRENT config targets, and its task
        // definition. Resolved before the lock is claimed: a config that cannot
        // launch is an error to surface, not a lock to churn.
        let target = self.targets.resolve(&bot).await?;

        // Claim the restart through the same exclusive lock the telebot uses,
        // keyed on the stopped task. Only the claim that finds this task still
        // current launches, so a duplicate STOPPED event (EventBridge is
        // at-least-once) cannot spawn a second live-trading task; the row may
        // read `stopping` here, the stamp a restart's own StopTask left. The lock is
        // stamped with wall-clock `now`, not the (possibly stale) event time, so
        // a concurrent telebot start cannot mistake this fresh lock for an
        // abandoned one and reclaim it.
        match self
            .locks
            .try_acquire_restart(user_id, bot_id, stopped_task_id, now)
            .await?
        {
            StartClaim::Acquired => {}
            // The stopped task was already replaced or claimed by another launcher:
            // do not relaunch, and write nothing over the row that launcher holds.
            _ => return Ok(ReconcileOutcome::SkippedSuperseded),
        }

        // Re-validate desired state inside the held lock: the user may have
        // disabled (or deleted) the bot between the read above and the claim. A
        // read *failure* rolls the lock back and propagates Err so the restart is
        // retried, never silently downgraded to "disabled".
        let still_enabled = match self.bots.find_consistent(user_id, bot_id).await {
            Ok(Some(b)) => b.enabled,
            Ok(None) => false,
            Err(e) => {
                if let Err(re) = self.locks.release_start(user_id, bot_id, now).await {
                    tracing::warn!("failed to release start lock for bot {bot_id}: {re}");
                }
                return Err(e.into());
            }
        };
        if !still_enabled {
            if let Err(e) = self.locks.release_start(user_id, bot_id, now).await {
                tracing::warn!("failed to release start lock for bot {bot_id}: {e}");
            }
            return Ok(ReconcileOutcome::SkippedNotEnabled);
        }

        // Lock held (row is `starting`): launch, then attach. On failure release
        // the lock back to stopped so the bot can be started again.
        let task_id = match self
            .run_task
            .run(user_id, bot_id, cluster_arn, &target.td_arn, container_name)
            .await
        {
            Ok(id) => id,
            Err(e) => {
                // Best-effort rollback after a failed launch: a failed release is
                // recorded, not propagated over the launch error that caused it.
                if let Err(re) = self.locks.release_start(user_id, bot_id, now).await {
                    tracing::warn!(
                        user_id,
                        bot_id,
                        error = %re,
                        "failed to release start lock after a failed restart launch"
                    );
                }
                return Err(e);
            }
        };
        self.locks
            .attach_started_task(user_id, bot_id, &task_id)
            .await?;

        // Post-launch re-check: a disable that landed during the launch window —
        // after the gate above but before the task id was attached — is invisible
        // to StopBot (it saw no task id and returned without stopping). Now that the
        // id is attached, stop the task ourselves so it never trades against an OFF
        // intent. The StopTask makes ECS stamp the next STOPPED as UserInitiated, so
        // it is not auto-restarted.
        let still_enabled = match self.bots.find_consistent(user_id, bot_id).await {
            Ok(Some(b)) => b.enabled,
            Ok(None) => false,
            Err(e) => {
                // A read failure here leaves a task running against an unknown
                // intent. Stop it (fail safe toward not-trading) and propagate Err
                // so the STOPPED event redelivers and re-reconciles.
                if let Err(se) = self
                    .stopper
                    .stop(
                        cluster_arn,
                        &task_id,
                        "stopped: desired-state re-check failed",
                    )
                    .await
                {
                    tracing::warn!(
                        "failed to stop replacement task {task_id} for bot {bot_id}: {se}"
                    );
                }
                return Err(e.into());
            }
        };
        if !still_enabled {
            if let Err(e) = self
                .stopper
                .stop(
                    cluster_arn,
                    &task_id,
                    "stopped: bot disabled during restart",
                )
                .await
            {
                tracing::warn!("failed to stop replacement task {task_id} for bot {bot_id}: {e}");
            }
            return Ok(ReconcileOutcome::SkippedNotEnabled);
        }
        Ok(ReconcileOutcome::Restarted { task_id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::engine::{EngineLine, EngineVersion, Runtime};
    use crate::domain::runtime::BotRuntime;
    use crate::usecase::engine_routing::LaunchTarget;
    use crate::usecase::run_task::RunTaskUseCase;

    /// Resolver that always routes to one fixed task definition.
    struct FixedTarget;
    #[async_trait]
    impl LaunchTargetResolver for FixedTarget {
        async fn resolve(&self, bot: &Bot) -> Result<LaunchTarget, DomainError> {
            Ok(LaunchTarget {
                engine: EngineLine::Passivbot(EngineVersion::new(7)),
                runtime: bot.runtime,
                td_arn: "td".to_string(),
            })
        }
    }

    // Fixed event time used by the behaviour tests below.
    const EVENT_AT: i64 = 1_700_000_000;

    #[test]
    fn memory_related_when_137_and_not_user_initiated() {
        let stop = StopInfo {
            exit_code: 137,
            stop_code: "TaskFailedToStart".to_string(),
            stopped_reason: None,
        };
        assert!(stop.is_memory_related());
    }

    #[test]
    fn not_memory_related_when_137_but_user_initiated() {
        let stop = StopInfo {
            exit_code: 137,
            stop_code: "UserInitiated".to_string(),
            stopped_reason: None,
        };
        assert!(!stop.is_memory_related());
    }

    #[test]
    fn not_memory_related_when_other_exit_code() {
        let stop = StopInfo {
            exit_code: 0,
            stop_code: "TaskFailedToStart".to_string(),
            stopped_reason: None,
        };
        assert!(!stop.is_memory_related());
    }

    #[test]
    fn plan_stalled_exit_is_restartable_unless_user_initiated() {
        let stalled = StopInfo {
            exit_code: 31,
            stop_code: "EssentialContainerExited".to_string(),
            stopped_reason: None,
        };
        assert!(stalled.is_plan_stalled());
        assert!(stalled.is_restartable());
        assert!(!stalled.is_memory_related());
        let stopped_by_user = StopInfo {
            stop_code: "UserInitiated".to_string(),
            ..stalled
        };
        assert!(!stopped_by_user.is_plan_stalled());
        assert!(!stopped_by_user.is_restartable());
    }

    #[test]
    fn restart_requested_when_user_initiated_with_the_restart_reason() {
        let stop = StopInfo {
            exit_code: 137,
            stop_code: "UserInitiated".to_string(),
            stopped_reason: Some(RESTART_REASON.to_string()),
        };
        assert!(stop.is_restart_requested());
        assert!(stop.is_restartable());
    }

    #[test]
    fn not_restart_requested_without_the_reason_or_the_user_initiated_code() {
        let other_reason = StopInfo {
            exit_code: 137,
            stop_code: "UserInitiated".to_string(),
            stopped_reason: Some("stopped by user via telebot".to_string()),
        };
        assert!(!other_reason.is_restart_requested());
        assert!(!other_reason.is_restartable());
        // The reason alone is not enough: ECS's own stops (`ServiceSchedulerInitiated`,
        // `TaskFailedToStart`) never carry a caller's reason, and a spoofed one must not count.
        let not_user = StopInfo {
            exit_code: 1,
            stop_code: "TaskFailedToStart".to_string(),
            stopped_reason: Some(RESTART_REASON.to_string()),
        };
        assert!(!not_user.is_restart_requested());
    }

    // --- Use-case behaviour tests with in-memory mock repositories ---

    use crate::domain::bot::Bot;
    use crate::domain::error::DomainError;
    use crate::domain::exchange::Exchange;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory BotRepository keyed by (user_id, bot_id).
    #[derive(Default)]
    struct InMemoryBots {
        bots: Mutex<HashMap<(String, String), Bot>>,
    }
    impl InMemoryBots {
        fn with(bot: Bot) -> Self {
            let mut map = HashMap::new();
            map.insert((bot.user_id.clone(), bot.id.clone()), bot);
            Self {
                bots: Mutex::new(map),
            }
        }
    }
    #[async_trait]
    impl BotRepository for InMemoryBots {
        async fn find(&self, user_id: &str, bot_id: &str) -> Result<Option<Bot>, DomainError> {
            Ok(self
                .bots
                .lock()
                .unwrap()
                .get(&(user_id.to_string(), bot_id.to_string()))
                .cloned())
        }
        async fn save(&self, bot: &Bot) -> Result<(), DomainError> {
            self.bots
                .lock()
                .unwrap()
                .insert((bot.user_id.clone(), bot.id.clone()), bot.clone());
            Ok(())
        }
        async fn find_by_user_id(&self, user_id: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(self
                .bots
                .lock()
                .unwrap()
                .values()
                .filter(|b| b.user_id == user_id)
                .cloned()
                .collect())
        }
        async fn delete(&self, user_id: &str, bot_id: &str) -> Result<(), DomainError> {
            self.bots
                .lock()
                .unwrap()
                .remove(&(user_id.to_string(), bot_id.to_string()));
            Ok(())
        }
    }

    /// In-memory BotRuntimeRepository that records the last runtime written.
    #[derive(Default)]
    struct InMemoryRuntimes {
        runtimes: Mutex<HashMap<(String, String), BotRuntime>>,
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
            _task_id: &str,
        ) -> Result<crate::domain::runtime::ClaimNote, DomainError> {
            Ok(crate::domain::runtime::ClaimNote::Untouched)
        }
    }

    /// In-memory StartLockRepository for the restart path: returns a preset
    /// restart claim and records lifecycle calls. The real CAS is integration-tested.
    struct MockLock {
        restart_claim: StartClaim,
        restart_calls: Mutex<usize>,
        attached: Mutex<Option<String>>,
        released: Mutex<usize>,
    }
    impl MockLock {
        fn new(restart_claim: StartClaim) -> Self {
            Self {
                restart_claim,
                restart_calls: Mutex::new(0),
                attached: Mutex::new(None),
                released: Mutex::new(0),
            }
        }
    }
    #[async_trait]
    impl StartLockRepository for MockLock {
        async fn try_acquire_start(
            &self,
            _u: &str,
            _b: &str,
            _now: i64,
            _stale: i64,
        ) -> Result<StartClaim, DomainError> {
            Ok(StartClaim::Acquired)
        }
        async fn try_acquire_restart(
            &self,
            _u: &str,
            _b: &str,
            _stopped: &str,
            _now: i64,
        ) -> Result<StartClaim, DomainError> {
            *self.restart_calls.lock().unwrap() += 1;
            Ok(self.restart_claim.clone())
        }
        async fn attach_started_task(
            &self,
            _u: &str,
            _b: &str,
            task_id: &str,
        ) -> Result<(), DomainError> {
            *self.attached.lock().unwrap() = Some(task_id.to_string());
            Ok(())
        }
        async fn release_start(&self, _u: &str, _b: &str, _now: i64) -> Result<(), DomainError> {
            *self.released.lock().unwrap() += 1;
            Ok(())
        }
    }

    /// In-memory TaskController recording StopTask calls; liveness is unused here.
    #[derive(Default)]
    struct MockStopper {
        stops: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl TaskController for MockStopper {
        async fn stop(&self, _cluster_arn: &str, task_id: &str, _reason: &str) -> Result<()> {
            self.stops.lock().unwrap().push(task_id.to_string());
            Ok(())
        }
        async fn liveness(
            &self,
            _cluster_arn: &str,
            _task_id: &str,
        ) -> Result<crate::usecase::stop_task::TaskLiveness> {
            Ok(crate::usecase::stop_task::TaskLiveness::Gone)
        }
    }

    /// Build a dummy ECS client that is never actually invoked on the skip paths.
    fn dummy_ecs_client() -> aws_sdk_ecs::Client {
        let creds = aws_sdk_ecs::config::Credentials::new("test", "test", None, None, "pbtb-tests");
        let conf = aws_sdk_ecs::config::Builder::new()
            .behavior_version(aws_sdk_ecs::config::BehaviorVersion::latest())
            .region(aws_sdk_ecs::config::Region::new("us-east-1"))
            .credentials_provider(creds)
            .build();
        aws_sdk_ecs::Client::from_conf(conf)
    }

    fn enabled_bot(enabled: bool) -> Bot {
        Bot::new(
            "bot-1".to_string(),
            "user-1".to_string(),
            Exchange::Bybit,
            "bot-1".to_string(),
            "ak".to_string(),
            "sk".to_string(),
            enabled,
            Runtime::Py,
            1,
            1,
        )
    }

    #[tokio::test]
    async fn disabled_bot_oom_skips_and_records_stopped_without_restart() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(false)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let run_task = Arc::new(RunTaskUseCase::new(dummy_ecs_client()));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots.clone(),
            runtimes.clone(),
            locks,
            run_task,
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(outcome, ReconcileOutcome::SkippedNotEnabled);
        // A stopped runtime was recorded (run_task never reached, so phase is Stopped).
        let rt = runtimes.find("user-1", "bot-1").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
        assert_eq!(rt.task_id, None);
        assert_eq!(rt.observed_at, EVENT_AT);
    }

    #[tokio::test]
    async fn enabled_bot_user_initiated_stop_with_the_restart_reason_relaunches() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let runner = Arc::new(CountingRunner::default());
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "UserInitiated".to_string(),
                    stopped_reason: Some(RESTART_REASON.to_string()),
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            ReconcileOutcome::Restarted {
                task_id: "task-new".to_string()
            }
        );
        assert_eq!(*locks.restart_calls.lock().unwrap(), 1);
        assert_eq!(*runner.calls.lock().unwrap(), 1);
        assert_eq!(
            locks.attached.lock().unwrap().as_deref(),
            Some("task-new"),
            "the replacement is attached to the held lock"
        );
    }

    #[tokio::test]
    async fn enabled_bot_plan_stalled_exit_relaunches_through_the_lock() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let runner = Arc::new(CountingRunner::default());
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 31,
                    stop_code: "EssentialContainerExited".to_string(),
                    stopped_reason: Some("Essential container in task exited".to_string()),
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            ReconcileOutcome::Restarted {
                task_id: "task-new".to_string()
            }
        );
        assert_eq!(*locks.restart_calls.lock().unwrap(), 1);
        assert_eq!(*runner.calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn enabled_bot_user_initiated_stop_without_the_reason_stays_stopped() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let runner = Arc::new(CountingRunner::default());
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes.clone(),
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        // The Lambda's own fail-safe stop: a UserInitiated stop of an enabled bot
        // that must not become a launch loop.
        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "UserInitiated".to_string(),
                    stopped_reason: Some("stopped: desired-state re-check failed".to_string()),
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert!(matches!(
            outcome,
            ReconcileOutcome::SkippedNotRestartable { .. }
        ));
        assert_eq!(*locks.restart_calls.lock().unwrap(), 0);
        assert_eq!(*runner.calls.lock().unwrap(), 0);
        let rt = runtimes.find("user-1", "bot-1").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
    }

    /// A TaskRunner that launches `task-new` and counts calls.
    #[derive(Default)]
    struct CountingRunner {
        calls: Mutex<usize>,
    }
    #[async_trait]
    impl TaskRunner for CountingRunner {
        async fn run(&self, _u: &str, _b: &str, _c: &str, _t: &str, _n: &str) -> Result<String> {
            *self.calls.lock().unwrap() += 1;
            Ok("task-new".to_string())
        }
    }

    #[tokio::test]
    async fn enabled_bot_non_memory_stop_skips_without_restart() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let run_task = Arc::new(RunTaskUseCase::new(dummy_ecs_client()));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes.clone(),
            locks,
            run_task,
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        // exit 0 => not memory related.
        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 0,
                    stop_code: "EssentialContainerExited".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();
        assert_eq!(
            outcome,
            ReconcileOutcome::SkippedNotRestartable {
                newly_stopped: true
            }
        );

        // 137 but UserInitiated => also not memory related.
        let outcome2 = uc
            .execute(
                "user-1",
                "bot-1",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "UserInitiated".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();
        // The row already reads stopped: a repeat, not a new stop.
        assert_eq!(
            outcome2,
            ReconcileOutcome::SkippedNotRestartable {
                newly_stopped: false
            }
        );

        let rt = runtimes.find("user-1", "bot-1").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
    }

    /// A late STOPPED for task X (an EventBridge duplicate, or the Lambda's retry)
    /// can arrive while the row is `stopping(Y)` for a later task. Settling the
    /// row to `stopped` there would let a Run launch beside the still-live Y, so
    /// no early exit may record for a task the row no longer tracks.
    #[tokio::test]
    async fn a_late_stopped_for_a_superseded_task_does_not_settle_a_later_tasks_stopping_row() {
        let not_restartable = || StopInfo {
            exit_code: 0,
            stop_code: "EssentialContainerExited".to_string(),
            stopped_reason: None,
        };
        let cases = [
            (
                "disabled",
                Some(enabled_bot(false)),
                ReconcileOutcome::SkippedSuperseded,
            ),
            (
                "enabled, not restartable",
                Some(enabled_bot(true)),
                ReconcileOutcome::SkippedSuperseded,
            ),
            ("missing bot", None, ReconcileOutcome::BotNotFound),
        ];
        for (case, bot, expected) in cases {
            let bots = Arc::new(match bot {
                Some(b) => InMemoryBots::with(b),
                None => InMemoryBots::default(),
            });
            let runtimes = Arc::new(InMemoryRuntimes::default());
            runtimes
                .record(&BotRuntime::stopping(
                    "user-1".into(),
                    "bot-1".into(),
                    "task-y".into(),
                    2,
                    EVENT_AT + 60,
                ))
                .await
                .unwrap();
            let runner = Arc::new(MockTaskRunner::new("task-z"));
            let uc = ReconcileStoppedTaskUseCase::new(
                bots,
                runtimes.clone(),
                Arc::new(MockLock::new(StartClaim::AlreadyRunning)),
                runner.clone(),
                Arc::new(MockStopper::default()),
                Arc::new(FixedTarget),
            );

            let outcome = uc
                .execute(
                    "user-1",
                    "bot-1",
                    "task-x",
                    "cluster",
                    "container",
                    not_restartable(),
                    EVENT_AT,
                    EVENT_AT,
                )
                .await
                .unwrap();
            assert_eq!(outcome, expected, "{case}");

            let rt = runtimes.find("user-1", "bot-1").await.unwrap().unwrap();
            assert_eq!(rt.phase, RuntimePhase::Stopping, "{case}");
            assert_eq!(rt.task_id.as_deref(), Some("task-y"), "{case}");
            assert_eq!(runner.call_count(), 0, "{case}");
        }
    }

    #[tokio::test]
    async fn missing_bot_returns_bot_not_found() {
        let bots = Arc::new(InMemoryBots::default());
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let run_task = Arc::new(RunTaskUseCase::new(dummy_ecs_client()));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes.clone(),
            locks,
            run_task,
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "ghost",
                "stopped-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();
        assert_eq!(outcome, ReconcileOutcome::BotNotFound);

        // A bot that no longer exists must be recorded as stopped, not left Running.
        let rt = runtimes.find("user-1", "ghost").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
    }

    /// Mock TaskRunner that returns a fixed task id and counts invocations.
    struct MockTaskRunner {
        task_id: String,
        calls: Mutex<usize>,
    }
    impl MockTaskRunner {
        fn new(task_id: &str) -> Self {
            Self {
                task_id: task_id.to_string(),
                calls: Mutex::new(0),
            }
        }
        fn call_count(&self) -> usize {
            *self.calls.lock().unwrap()
        }
    }
    #[async_trait]
    impl crate::usecase::run_task::TaskRunner for MockTaskRunner {
        async fn run(
            &self,
            _user_id: &str,
            _bot_id: &str,
            _cluster_arn: &str,
            _td_arn: &str,
            _container_name: &str,
        ) -> Result<String> {
            *self.calls.lock().unwrap() += 1;
            Ok(self.task_id.clone())
        }
    }

    #[tokio::test]
    async fn enabled_bot_oom_claims_lock_launches_and_attaches() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes.clone(),
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        // OOM stop: exit 137, not UserInitiated.
        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            ReconcileOutcome::Restarted {
                task_id: "task-xyz".to_string()
            }
        );
        assert_eq!(
            *locks.restart_calls.lock().unwrap(),
            1,
            "restart claimed through the lock"
        );
        assert_eq!(runner.call_count(), 1, "task runner invoked exactly once");
        assert_eq!(
            *locks.attached.lock().unwrap(),
            Some("task-xyz".to_string()),
            "new task id attached to the lock"
        );
    }

    #[tokio::test]
    async fn duplicate_stopped_event_does_not_relaunch() {
        let bots = Arc::new(InMemoryBots::with(enabled_bot(true)));
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        // The stopped task is no longer current -> the lock refuses the claim.
        let locks = Arc::new(MockLock::new(StartClaim::AlreadyRunning));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes.clone(),
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(outcome, ReconcileOutcome::SkippedSuperseded);
        assert_eq!(
            runner.call_count(),
            0,
            "a superseded stop must not launch a replacement"
        );
        assert_eq!(*locks.attached.lock().unwrap(), None);
    }

    /// Reports enabled on the first read but disabled on the strongly-consistent
    /// re-read, simulating the user disabling the bot inside the restart window.
    struct DisableDuringClaimBots;
    #[async_trait]
    impl BotRepository for DisableDuringClaimBots {
        async fn find(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Ok(Some(enabled_bot(true)))
        }
        async fn find_consistent(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Ok(Some(enabled_bot(false)))
        }
        async fn save(&self, _bot: &Bot) -> Result<(), DomainError> {
            Ok(())
        }
        async fn find_by_user_id(&self, _u: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(vec![])
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn disable_during_restart_claim_releases_without_launching() {
        let bots = Arc::new(DisableDuringClaimBots);
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            ReconcileOutcome::SkippedNotEnabled,
            "a bot disabled mid-claim must not be relaunched"
        );
        assert_eq!(
            runner.call_count(),
            0,
            "no launch after the bot was disabled"
        );
        assert_eq!(
            *locks.released.lock().unwrap(),
            1,
            "the lock was rolled back"
        );
    }

    /// Reports enabled on the first strongly-consistent read (the pre-launch gate
    /// passes) and disabled on the second (the post-launch re-check), simulating a
    /// disable that lands during the launch window, after the id is unknowable to StopBot.
    #[derive(Default)]
    struct DisableAfterLaunchBots {
        consistent_reads: Mutex<usize>,
    }
    #[async_trait]
    impl BotRepository for DisableAfterLaunchBots {
        async fn find(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Ok(Some(enabled_bot(true)))
        }
        async fn find_consistent(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            let mut n = self.consistent_reads.lock().unwrap();
            *n += 1;
            Ok(Some(enabled_bot(*n < 2)))
        }
        async fn save(&self, _bot: &Bot) -> Result<(), DomainError> {
            Ok(())
        }
        async fn find_by_user_id(&self, _u: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(vec![])
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn disable_after_launch_stops_the_replacement() {
        let bots = Arc::new(DisableAfterLaunchBots::default());
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let stopper = Arc::new(MockStopper::default());
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks.clone(),
            runner.clone(),
            stopper.clone(),
            Arc::new(FixedTarget),
        );

        let outcome = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await
            .unwrap();

        assert_eq!(outcome, ReconcileOutcome::SkippedNotEnabled);
        assert_eq!(
            runner.call_count(),
            1,
            "the replacement was launched before the disable was visible"
        );
        assert_eq!(
            *stopper.stops.lock().unwrap(),
            vec!["task-xyz".to_string()],
            "and is stopped once the disable is seen"
        );
    }

    /// `find` fails with a repository error (a transient DynamoDB read failure),
    /// proving a read fault propagates as Err instead of masquerading as
    /// BotNotFound and silently abandoning the OOM restart.
    struct FindErrorBots;
    #[async_trait]
    impl BotRepository for FindErrorBots {
        async fn find(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Err(DomainError::repository(
                "dynamodb get_item failed",
                std::io::Error::other("simulated dynamodb read failure"),
            ))
        }
        async fn save(&self, _bot: &Bot) -> Result<(), DomainError> {
            Ok(())
        }
        async fn find_by_user_id(&self, _u: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(vec![])
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn read_error_on_find_returns_err_not_bot_not_found() {
        let bots = Arc::new(FindErrorBots);
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks,
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let result = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await;

        assert!(
            result.is_err(),
            "a read failure must surface as Err, not Ok(BotNotFound)"
        );
        assert_eq!(
            runner.call_count(),
            0,
            "must not launch when the bot read failed"
        );
    }

    /// `find` returns an enabled bot, but the strongly-consistent re-read inside
    /// the restart lock fails — proving the pre-launch gate rolls the lock back
    /// and propagates Err rather than treating the read failure as "disabled".
    struct PrelaunchReadErrorBots;
    #[async_trait]
    impl BotRepository for PrelaunchReadErrorBots {
        async fn find(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Ok(Some(enabled_bot(true)))
        }
        async fn find_consistent(&self, _u: &str, _b: &str) -> Result<Option<Bot>, DomainError> {
            Err(DomainError::repository(
                "dynamodb get_item failed",
                std::io::Error::other("simulated dynamodb read failure"),
            ))
        }
        async fn save(&self, _bot: &Bot) -> Result<(), DomainError> {
            Ok(())
        }
        async fn find_by_user_id(&self, _u: &str) -> Result<Vec<Bot>, DomainError> {
            Ok(vec![])
        }
        async fn delete(&self, _u: &str, _b: &str) -> Result<(), DomainError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn read_error_in_prelaunch_gate_releases_lock_and_returns_err() {
        let bots = Arc::new(PrelaunchReadErrorBots);
        let runtimes = Arc::new(InMemoryRuntimes::default());
        let runner = Arc::new(MockTaskRunner::new("task-xyz"));
        let locks = Arc::new(MockLock::new(StartClaim::Acquired));
        let uc = ReconcileStoppedTaskUseCase::new(
            bots,
            runtimes,
            locks.clone(),
            runner.clone(),
            Arc::new(MockStopper::default()),
            Arc::new(FixedTarget),
        );

        let result = uc
            .execute(
                "user-1",
                "bot-1",
                "old-task",
                "cluster",
                "container",
                StopInfo {
                    exit_code: 137,
                    stop_code: "TaskFailedToStart".to_string(),
                    stopped_reason: None,
                },
                EVENT_AT,
                EVENT_AT,
            )
            .await;

        assert!(
            result.is_err(),
            "a consistent-read failure in the gate must surface as Err"
        );
        assert_eq!(
            runner.call_count(),
            0,
            "must not launch when the re-validation read failed"
        );
        assert_eq!(
            *locks.released.lock().unwrap(),
            1,
            "the lock is rolled back on the read failure"
        );
    }
}
