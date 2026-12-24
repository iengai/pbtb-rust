use crate::domain::error::DomainError;
use async_trait::async_trait;

/// Observed runtime state of a bot's ECS task (separate from Bot.enabled which is desired state).
///
/// `Starting` is the transient lock state the telebot stamps the instant it
/// claims the right to launch a task and before the ECS RUNNING event arrives.
/// It exists so a concurrent launch can be rejected and so a stop issued during
/// startup can locate the task. `Stopping` is the mirror transient state the
/// telebot stamps the instant it issues StopTask, before the ECS STOPPED event
/// arrives, so the UI shows the wind-down and a racing Run sees `stopping`
/// instead of a stale `running`. The Lambda only ever writes `Running`/`Stopped`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimePhase {
    Starting,
    Running,
    Stopping,
    Stopped,
}

impl RuntimePhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            RuntimePhase::Starting => "starting",
            RuntimePhase::Running => "running",
            RuntimePhase::Stopping => "stopping",
            RuntimePhase::Stopped => "stopped",
        }
    }
    // Deliberate inherent parser: returns Option, so it is not std::str::FromStr (which returns Result).
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "starting" => Some(Self::Starting),
            "running" => Some(Self::Running),
            "stopping" => Some(Self::Stopping),
            "stopped" => Some(Self::Stopped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BotRuntime {
    pub user_id: String,
    pub bot_id: String,
    pub task_id: Option<String>,
    pub phase: RuntimePhase,
    pub version: i64, // restart counter / task generation
    pub observed_at: i64,
    /// On a `starting` claim, the tasks whose RUNNING reached it before a
    /// task id was attached (`BotRuntimeRepository::note_running_on_claim`).
    /// Empty on every other row.
    pub pending_task_ids: Vec<String>,
}

impl BotRuntime {
    pub fn running(
        user_id: String,
        bot_id: String,
        task_id: String,
        version: i64,
        now: i64,
    ) -> Self {
        Self {
            user_id,
            bot_id,
            task_id: Some(task_id),
            phase: RuntimePhase::Running,
            version,
            observed_at: now,
            pending_task_ids: Vec::new(),
        }
    }
    pub fn stopped(user_id: String, bot_id: String, version: i64, now: i64) -> Self {
        Self {
            user_id,
            bot_id,
            task_id: None,
            phase: RuntimePhase::Stopped,
            version,
            observed_at: now,
            pending_task_ids: Vec::new(),
        }
    }
    /// Observed `Stopping`: a task that has been asked to stop but whose terminal
    /// STOPPED event has not yet landed. Keeps the `task_id` so the winding-down
    /// task can still be located (and its liveness verified before any reclaim).
    pub fn stopping(
        user_id: String,
        bot_id: String,
        task_id: String,
        version: i64,
        now: i64,
    ) -> Self {
        Self {
            user_id,
            bot_id,
            task_id: Some(task_id),
            phase: RuntimePhase::Stopping,
            version,
            observed_at: now,
            pending_task_ids: Vec::new(),
        }
    }
    /// Whether a RUNNING for `task_id`, at ECS event time `observed_at`, may
    /// record over this row. A `starting` row's stamp is the launcher's wall
    /// clock, not an ECS event time, so it orders nothing: the claim admits only
    /// the RUNNING of the task attached to it, whatever either stamp says. A
    /// launcher clock running behind would otherwise let a late RUNNING of the
    /// task the claim replaced take the row. Any other row is time-ordered: a
    /// strictly newer event wins, and at an equal second a `stopped` or
    /// `stopping` row wins, since RUNNING precedes STOPPED for a task and a
    /// same-second RUNNING is the reordered one.
    ///
    /// The DynamoDB repository can still refuse the RUNNING of the attached
    /// task when the claim kept that task's STOPPED (`settle_stopped`), which
    /// this row does not carry.
    pub fn admits_running_of(&self, task_id: &str, observed_at: i64) -> bool {
        if self.phase == RuntimePhase::Starting {
            return !task_id.is_empty() && self.task_id.as_deref() == Some(task_id);
        }
        self.observed_at < observed_at
            || (self.observed_at == observed_at
                && !matches!(self.phase, RuntimePhase::Stopped | RuntimePhase::Stopping))
    }

    /// Every task this row may stand for: the attached id, then on a claim
    /// the ids of RUNNINGs kept on it. A stale claim is reclaimed only once
    /// all of them are gone, since a launcher that died before its attach
    /// leaves its live task only among the kept ones.
    pub fn tracked_task_ids(&self) -> impl Iterator<Item = &str> {
        self.task_id
            .as_deref()
            .into_iter()
            .chain(self.pending_task_ids.iter().map(String::as_str))
    }

    /// Whether a RUNNING this row does not admit is kept on it as a pending
    /// observation: the row is a claim whose launched task id is not attached
    /// yet, and the RUNNING may be that launch's, arriving before the launcher
    /// attached the id. Only the attach, which knows the launched id, can tell.
    pub fn holds_unattached_claim(&self) -> bool {
        self.phase == RuntimePhase::Starting && self.task_id.is_none()
    }

    /// Whether a STOPPED for `task_id` may settle this row to `stopped`: the row
    /// tracks that task, or already reads `stopped`. Any other row has moved past
    /// the task (a launch claim with no id yet, a later task), and settling it
    /// would let a Run pass the start lock's `stopped` clause beside that launch
    /// or task. An empty `task_id` names no task.
    pub fn admits_stopped_of(&self, task_id: &str) -> bool {
        self.phase == RuntimePhase::Stopped
            || (!task_id.is_empty() && self.task_id.as_deref() == Some(task_id))
    }
}

#[async_trait]
pub trait BotRuntimeRepository: Send + Sync {
    async fn find(&self, user_id: &str, bot_id: &str) -> Result<Option<BotRuntime>, DomainError>;
    /// Strongly-consistent read for decisions that must not act on a stale
    /// replica — stopping a task needs the freshest `task_id`. Defaults to
    /// `find`; the DynamoDB implementation overrides it with a consistent read.
    async fn find_consistent(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<BotRuntime>, DomainError> {
        self.find(user_id, bot_id).await
    }
    async fn record(&self, runtime: &BotRuntime) -> Result<(), DomainError>;
    /// Keep a RUNNING of `task_id` on a claim that has no task id attached
    /// yet, for `StartLockRepository::attach_started_task` to settle: the row
    /// goes `running` once the launcher attaches that same id, unless a STOPPED
    /// of it reached the claim first. If the id is already attached when this
    /// lands, a match settles the row to `running` here instead; a row that is
    /// no longer a claim is left alone.
    async fn note_running_on_claim(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
    ) -> Result<ClaimNote, DomainError>;
    /// Settle a stale claim with no task id attached to `running(task_id)`,
    /// where `task_id` is a RUNNING kept on it (`pending_task_ids`) that ECS
    /// reports alive: the launcher died between its RunTask and its attach,
    /// and the live task is the one it launched or one the bot still runs.
    /// Only while the row is still the claim stamped `claimed_at` with no id
    /// attached and no STOPPED of `task_id` kept on it; returns whether it
    /// settled.
    async fn adopt_pending_task(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
        claimed_at: i64,
    ) -> Result<bool, DomainError>;
    /// Settle the row to `stopped` on `task_id`'s STOPPED: an absent row, or one
    /// that `BotRuntime::admits_stopped_of` the task; a row already `stopped`
    /// moves only forward in time. The default checks that with a read before
    /// the write, which a concurrent writer can slip between; the DynamoDB
    /// implementation makes the write conditional instead, and also keeps the
    /// stop on a claim with no task id attached, so a RUNNING of the same task
    /// kept on it cannot settle the claim to `running` once the id is attached.
    async fn settle_stopped(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
        version: i64,
        observed_at: i64,
    ) -> Result<(), DomainError> {
        if let Some(rt) = self.find_consistent(user_id, bot_id).await?
            && (!rt.admits_stopped_of(task_id)
                || (rt.phase == RuntimePhase::Stopped && rt.observed_at > observed_at))
        {
            return Ok(());
        }
        self.record(&BotRuntime::stopped(
            user_id.to_string(),
            bot_id.to_string(),
            version,
            observed_at,
        ))
        .await
    }
}

/// What `BotRuntimeRepository::note_running_on_claim` did with a RUNNING.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimNote {
    /// Kept on the id-less claim for the attach to settle.
    Kept,
    /// The id was attached meanwhile and matched: the row reads `running`.
    Settled,
    /// The row is no longer a claim this RUNNING can belong to.
    Untouched,
}

/// Outcome of attempting to claim the exclusive right to launch a bot's task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartClaim {
    /// The caller won the lock: it launches exactly one task, or changes the
    /// stopped bot without launching and releases the lock.
    Acquired,
    /// The task is already running; nothing to launch.
    AlreadyRunning,
    /// Another launch is already in flight (a fresh `starting` lock is held).
    AlreadyStarting,
    /// The task is still winding down (a fresh `stopping` state is held); the
    /// caller must wait for it to finish before a new launch can be claimed.
    AlreadyStopping,
}

/// The exclusive-start lock that prevents a bot from ever getting two
/// live-trading tasks. The money-critical guarantee lives in
/// `try_acquire_start`'s atomic conditional write — a strongly-consistent read
/// alone cannot prevent two concurrent claimers from both launching.
#[async_trait]
pub trait StartLockRepository: Send + Sync {
    /// Atomically transition the runtime row to `starting`, succeeding only when
    /// it is safe to launch: the row is absent/stopped, or holds a `starting`
    /// lock older than `stale_after` seconds (an abandoned launch). `now` is
    /// wall-clock seconds. Concurrent callers are serialized per row, so at most
    /// one receives `Acquired`.
    async fn try_acquire_start(
        &self,
        user_id: &str,
        bot_id: &str,
        now: i64,
        stale_after: i64,
    ) -> Result<StartClaim, DomainError>;
    /// Atomically claim the right to restart after `stopped_task_id` stopped:
    /// transition the row to `starting` ONLY while that task is still the bot's
    /// current task (the row's `task_id` still matches, in `running`, `starting`
    /// or the `stopping` a restart's own StopTask stamped), bumping the restart
    /// counter. This is the idempotency gate for the Lambda's auto-restart —
    /// duplicate STOPPED events for the same task find the id already cleared and
    /// are rejected, so a stopped task can be replaced at most once. `Acquired`
    /// means the caller must launch; any other variant means the stopped task is
    /// no longer current and there is nothing to restart.
    async fn try_acquire_restart(
        &self,
        user_id: &str,
        bot_id: &str,
        stopped_task_id: &str,
        now: i64,
    ) -> Result<StartClaim, DomainError>;
    /// Record the launched `task_id` on the held `starting` lock so a stop issued
    /// before the RUNNING event can still find the task. A RUNNING of that task
    /// already kept on the claim (`BotRuntimeRepository::note_running_on_claim`)
    /// settles the row to `running`, unless a STOPPED of it was refused by the
    /// id-less claim (`settle_stopped`), which leaves `starting(task_id)` for
    /// the liveness-gated reclaim. A no-op if the row has already advanced
    /// past `starting` (a real observation won the row).
    async fn attach_started_task(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
    ) -> Result<(), DomainError>;
    /// Release a held `starting` lock back to `stopped`, after a failed launch
    /// or by a holder that launches nothing. A no-op if the row has already advanced past `starting`.
    async fn release_start(&self, user_id: &str, bot_id: &str, now: i64)
    -> Result<(), DomainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_phase_round_trip() {
        assert_eq!(RuntimePhase::Running.as_str(), "running");
        assert_eq!(RuntimePhase::Stopping.as_str(), "stopping");
        assert_eq!(RuntimePhase::Stopped.as_str(), "stopped");
        assert_eq!(
            RuntimePhase::from_str("running"),
            Some(RuntimePhase::Running)
        );
        assert_eq!(
            RuntimePhase::from_str("STOPPING"),
            Some(RuntimePhase::Stopping)
        );
        assert_eq!(
            RuntimePhase::from_str("STOPPED"),
            Some(RuntimePhase::Stopped)
        );
        assert_eq!(RuntimePhase::from_str("bogus"), None);
    }

    #[test]
    fn stopping_constructor_keeps_task_id() {
        let r = BotRuntime::stopping("u".into(), "b".into(), "task-9".into(), 5, 300);
        assert_eq!(r.task_id.as_deref(), Some("task-9"));
        assert_eq!(r.phase, RuntimePhase::Stopping);
        assert_eq!(r.version, 5);
        assert_eq!(r.observed_at, 300);
    }

    #[test]
    fn running_constructor_sets_fields() {
        let r = BotRuntime::running("u".into(), "b".into(), "task-1".into(), 3, 100);
        assert_eq!(r.user_id, "u");
        assert_eq!(r.bot_id, "b");
        assert_eq!(r.task_id.as_deref(), Some("task-1"));
        assert_eq!(r.phase, RuntimePhase::Running);
        assert_eq!(r.version, 3);
        assert_eq!(r.observed_at, 100);
    }

    #[test]
    fn stopped_constructor_clears_task() {
        let r = BotRuntime::stopped("u".into(), "b".into(), 4, 200);
        assert_eq!(r.task_id, None);
        assert_eq!(r.phase, RuntimePhase::Stopped);
        assert_eq!(r.version, 4);
        assert_eq!(r.observed_at, 200);
    }

    /// A one-row store that takes every write, so only the default's own check
    /// stands between a superseded STOPPED and the row.
    #[derive(Default)]
    struct OneRow(std::sync::Mutex<Option<BotRuntime>>);
    #[async_trait]
    impl BotRuntimeRepository for OneRow {
        async fn find(&self, _u: &str, _b: &str) -> Result<Option<BotRuntime>, DomainError> {
            Ok(self.0.lock().unwrap().clone())
        }
        async fn record(&self, runtime: &BotRuntime) -> Result<(), DomainError> {
            *self.0.lock().unwrap() = Some(runtime.clone());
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
        ) -> Result<ClaimNote, DomainError> {
            Ok(ClaimNote::Untouched)
        }
    }

    #[tokio::test]
    async fn default_settle_stopped_leaves_another_tasks_stopping_row() {
        let repo = OneRow::default();
        repo.record(&BotRuntime::stopping(
            "u".into(),
            "b".into(),
            "task-y".into(),
            2,
            100,
        ))
        .await
        .unwrap();

        repo.settle_stopped("u", "b", "task-x", 2, 200)
            .await
            .unwrap();
        let rt = repo.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopping);
        assert_eq!(rt.task_id.as_deref(), Some("task-y"));

        repo.settle_stopped("u", "b", "task-y", 2, 50)
            .await
            .unwrap();
        let rt = repo.find("u", "b").await.unwrap().unwrap();
        assert_eq!(rt.phase, RuntimePhase::Stopped);
    }
}
