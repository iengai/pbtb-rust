use crate::domain::runtime::{BotRuntime, RuntimePhase};
use crate::usecase::stop_task::{TaskController, TaskImage};
use anyhow::Result;
use std::sync::Arc;

/// What a bot's current task runs, for display. The runtime row is the caller's
/// own (read under its tenant), so the task id it carries is never one the
/// client named.
pub struct GetTaskImageUseCase {
    controller: Arc<dyn TaskController>,
    cluster_arn: String,
}

impl GetTaskImageUseCase {
    pub fn new(controller: Arc<dyn TaskController>, cluster_arn: String) -> Self {
        Self {
            controller,
            cluster_arn,
        }
    }

    /// `None` for a stopped bot or one with no task attached yet.
    pub async fn execute(&self, runtime: &BotRuntime) -> Result<Option<TaskImage>> {
        if runtime.phase == RuntimePhase::Stopped {
            return Ok(None);
        }
        let Some(task_id) = runtime.task_id.as_deref() else {
            return Ok(None);
        };
        self.controller.image(&self.cluster_arn, task_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usecase::stop_task::TaskLiveness;
    use async_trait::async_trait;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        asked: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl TaskController for Recorder {
        async fn stop(&self, _: &str, _: &str, _: &str) -> Result<()> {
            unreachable!("display never stops a task")
        }
        async fn liveness(&self, _: &str, _: &str) -> Result<TaskLiveness> {
            unreachable!("display never checks liveness")
        }
        async fn image(&self, cluster: &str, task_id: &str) -> Result<Option<TaskImage>> {
            self.asked
                .lock()
                .unwrap()
                .push((cluster.to_string(), task_id.to_string()));
            Ok(Some(TaskImage {
                task_definition: "td:1".into(),
                image: "repo:pbtb1".into(),
                digest: Some("sha256:ab".into()),
            }))
        }
    }

    fn runtime(phase: RuntimePhase, task_id: Option<&str>) -> BotRuntime {
        BotRuntime {
            user_id: "u".into(),
            bot_id: "b".into(),
            task_id: task_id.map(str::to_string),
            phase,
            version: 1,
            observed_at: 0,
            pending_task_ids: vec![],
        }
    }

    #[tokio::test]
    async fn a_live_task_is_described_on_the_configured_cluster() {
        let rec = Arc::new(Recorder::default());
        let uc = GetTaskImageUseCase::new(rec.clone(), "cluster".into());
        let got = uc
            .execute(&runtime(RuntimePhase::Running, Some("t1")))
            .await
            .unwrap();
        assert_eq!(got.unwrap().image, "repo:pbtb1");
        assert_eq!(
            *rec.asked.lock().unwrap(),
            vec![("cluster".to_string(), "t1".to_string())]
        );
    }

    #[tokio::test]
    async fn a_stopped_bot_or_one_without_a_task_asks_nothing() {
        let rec = Arc::new(Recorder::default());
        let uc = GetTaskImageUseCase::new(rec.clone(), "cluster".into());
        assert!(
            uc.execute(&runtime(RuntimePhase::Stopped, Some("t1")))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            uc.execute(&runtime(RuntimePhase::Starting, None))
                .await
                .unwrap()
                .is_none()
        );
        assert!(rec.asked.lock().unwrap().is_empty());
    }
}
