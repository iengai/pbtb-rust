use aws_lambda_events::event::eventbridge::EventBridgeEvent;
use std::sync::Arc;

use crate::AppState;
use lambda_runtime::{Error, LambdaEvent, tracing};
use pbtb_rust::usecase::{ReconcileOutcome, RecordRunningOutcome, StopInfo};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct EcsTaskStateChangeDetail {
    #[serde(rename = "clusterArn")]
    cluster_arn: Option<String>,
    #[serde(rename = "taskArn")]
    task_arn: Option<String>,
    #[serde(rename = "lastStatus")]
    last_status: Option<String>,
    /// `service:<name>` for a task an ECS service started, `family:<name>`
    /// for one launched by RunTask.
    group: Option<String>,

    #[serde(rename = "stopCode")]
    stop_code: Option<String>,
    #[serde(rename = "stoppedReason")]
    stopped_reason: Option<String>,

    containers: Option<Vec<EcsContainer>>,

    overrides: Option<EcsOverrides>,
}

#[derive(Debug, Deserialize)]
struct EcsOverrides {
    #[serde(rename = "containerOverrides")]
    container_overrides: Option<Vec<EcsContainerOverride>>,
}

#[derive(Debug, Deserialize)]
struct EcsContainerOverride {
    environment: Option<Vec<EcsEnvVar>>,
}

#[derive(Debug, Deserialize)]
struct EcsEnvVar {
    name: Option<String>,
    value: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EcsContainer {
    name: Option<String>,
    #[serde(rename = "exitCode")]
    exit_code: Option<i32>,
}

/// Extract (user_id, bot_id) from the first container override's environment.
/// These are the overrides `RunTaskUseCase` injects, present for the whole task
/// lifecycle, so they are available on both RUNNING and STOPPED events.
fn extract_user_bot(detail: &EcsTaskStateChangeDetail) -> (Option<String>, Option<String>) {
    let mut user_id: Option<String> = None;
    let mut bot_id: Option<String> = None;

    // Scan every container override for the env-bearing one: a name-only sidecar
    // override (GuardDuty agent, Service Connect, etc.) can sort ahead of the
    // passivbot container, so USER_ID/BOT_ID may not be on the first.
    if let Some(container_overrides) = detail
        .overrides
        .as_ref()
        .and_then(|o| o.container_overrides.as_ref())
    {
        for co in container_overrides {
            if let Some(envs) = &co.environment {
                for e in envs {
                    let k = e.name.as_deref().unwrap_or("");
                    let v = e.value.as_deref().unwrap_or("").to_string();
                    match k {
                        "USER_ID" | "user_id" => user_id = Some(v),
                        "BOT_ID" | "bot_id" => bot_id = Some(v),
                        _ => {}
                    }
                }
            }
        }
    }

    tracing::info!(
        "Extracted from overrides: user_id={:?}, bot_id={:?}",
        user_id,
        bot_id
    );

    (user_id, bot_id)
}

fn stop_info(detail: &EcsTaskStateChangeDetail) -> StopInfo {
    let container = detail.containers.as_ref().and_then(|v| v.first());
    StopInfo {
        exit_code: container.and_then(|c| c.exit_code).unwrap_or(-1),
        stop_code: detail
            .stop_code
            .clone()
            .unwrap_or_else(|| "<unknown-stop-code>".to_string()),
        stopped_reason: detail.stopped_reason.clone(),
    }
}

/// Tells the configured operator that a service task stopped. Bounded by
/// `NOTIFY_BUDGET` and logged, never propagated: a failed or retried
/// invocation must not turn into a stream of messages.
async fn notify_service_stopped(
    state: &AppState,
    service: &str,
    detail: &EcsTaskStateChangeDetail,
) {
    let stop = stop_info(detail);
    tracing::warn!(
        service,
        exit_code = stop.exit_code,
        stop_code = %stop.stop_code,
        reason = ?stop.stopped_reason,
        "service task stopped"
    );
    let user_id = state.configs.notify.service_alert_user_id.trim();
    let (false, Some(notify)) = (user_id.is_empty(), &state.notify_stopped) else {
        return;
    };
    let send = notify.execute_service_stopped(user_id, service, &stop);
    match tokio::time::timeout(NOTIFY_BUDGET, send).await {
        Ok(Ok(n)) => tracing::info!("Service stop notification sent to {} chat(s)", n),
        Ok(Err(e)) => tracing::error!("Service stop notification failed: {e:#}"),
        Err(_) => tracing::error!("Service stop notification timed out"),
    }
}

/// How long a stop notification may take, against the function's 10 s timeout.
const NOTIFY_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

fn task_id_from_arn(task_arn: &str) -> &str {
    task_arn.rsplit('/').next().unwrap_or(task_arn)
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) async fn function_handler(
    event: LambdaEvent<EventBridgeEvent>,
    state: Arc<AppState>,
) -> Result<(), Error> {
    let payload = event.payload;

    // 1) only ECS Task State Change
    let source = payload.source.as_str();
    let detail_type = payload.detail_type.as_str();
    if source != "aws.ecs" || detail_type != "ECS Task State Change" {
        tracing::info!(
            "Ignore event: source={:?}, detail-type={:?}",
            payload.source,
            payload.detail_type
        );
        return Ok(());
    }

    // Use the event time (when the transition actually happened) as the observation
    // timestamp. This lets the RUNNING path drop stale/reordered events. Fall back
    // to wall-clock if EventBridge omits it.
    let observed_at = payload
        .time
        .map(|t| t.timestamp())
        .unwrap_or_else(now_epoch);

    // 2) parse detail
    let detail: EcsTaskStateChangeDetail = serde_json::from_value(payload.detail.clone())
        .map_err(|e| Error::from(format!("Failed to parse ECS detail: {e}")))?;

    let last_status = detail.last_status.as_deref().unwrap_or("");
    let task_arn = detail.task_arn.as_deref().unwrap_or("<unknown-task-arn>");
    let cluster_arn = detail
        .cluster_arn
        .as_deref()
        .unwrap_or("<unknown-cluster-arn>");

    // A service's tasks are not bots: ECS itself replaces a stopped one, so
    // the only action is telling the operator.
    if let Some(service) = detail
        .group
        .as_deref()
        .and_then(|g| g.strip_prefix("service:"))
    {
        if last_status == "STOPPED" {
            notify_service_stopped(&state, service, &detail).await;
        }
        return Ok(());
    }

    // user_id/bot_id identify the bot for every state we act on. Skip if absent.
    let (user_id, bot_id) = extract_user_bot(&detail);
    let (Some(user_id), Some(bot_id)) = (user_id.as_deref(), bot_id.as_deref()) else {
        tracing::warn!(
            "Missing USER_ID/BOT_ID in overrides; skip. taskArn={}, lastStatus={}",
            task_arn,
            last_status
        );
        return Ok(());
    };

    match last_status {
        // Task reached RUNNING -> record observed-running. This fills the runtime
        // row for any task, including ones started outside this Lambda.
        "RUNNING" => {
            let task_id = task_id_from_arn(task_arn);
            tracing::info!(
                "ECS task running: taskArn={}, clusterArn={}, user_id={}, bot_id={}",
                task_arn,
                cluster_arn,
                user_id,
                bot_id
            );

            let outcome = state
                .record_running
                .execute(user_id, bot_id, task_id, observed_at)
                .await
                .map_err(|e| Error::from(format!("Failed to record running task: {e:#}")))?;

            match outcome {
                RecordRunningOutcome::Recorded { version } => {
                    tracing::info!(
                        "Recorded observed-running: task_id={}, version={}",
                        task_id,
                        version
                    );
                }
                RecordRunningOutcome::NotedOnClaim => {
                    tracing::info!(
                        "RUNNING kept on the launch claim until its task id is attached. taskArn={}",
                        task_arn
                    );
                }
                RecordRunningOutcome::SkippedStale => {
                    tracing::warn!("Stale RUNNING event ignored. taskArn={}", task_arn);
                }
            }
            Ok(())
        }

        // Task STOPPED -> delegate the restart-or-skip decision to the reconcile
        // use case. It checks desired state (Bot.enabled), whether the stop was an
        // OOM, a plan stall or a restart's own StopTask, records observed runtime,
        // and (re)starts the task when appropriate.
        "STOPPED" => {
            tracing::info!(
                "ECS task stopped: taskArn={}, clusterArn={}, stopCode={:?}, stoppedReason={:?}",
                task_arn,
                cluster_arn,
                detail.stop_code,
                detail.stopped_reason
            );

            // A task stopped before its container existed (a stop during
            // PROVISIONING) carries no container: it still settles the row, and a
            // restart's stop of such a task still relaunches, so reconcile runs
            // with no exit code rather than returning early.
            let container = detail.containers.as_ref().and_then(|v| v.first());
            let name = container
                .and_then(|c| c.name.as_deref())
                .unwrap_or("<no-container>");
            let exit = container.and_then(|c| c.exit_code).unwrap_or(-1);
            let stop_code = detail.stop_code.as_deref().unwrap_or("<unknown-stop-code>");
            tracing::info!(
                "Container exit (single-container task): name={}, exitCode={}, reason={:?}",
                name,
                exit,
                stop_code
            );

            let cfg = &state.configs;
            let stop = StopInfo {
                exit_code: exit,
                stop_code: stop_code.to_string(),
                stopped_reason: detail.stopped_reason.clone(),
            };
            let stopped_task_id = task_id_from_arn(task_arn);
            let stop_for_notify = stop.clone();

            let outcome = state
                .reconcile
                .execute(
                    user_id,
                    bot_id,
                    stopped_task_id,
                    &cfg.ecs.cluster_arn,
                    &cfg.ecs.td_passivbot_container_name,
                    stop,
                    observed_at,
                    now_epoch(),
                )
                .await
                .map_err(|e| Error::from(format!("Failed to reconcile stopped task: {e:#}")))?;

            match outcome {
                ReconcileOutcome::Restarted { task_id } => {
                    tracing::info!("Started replacement task_id={}", task_id);
                    // An OOM relaunch stays silent; a bot that ended itself over a
                    // planning stall is reported, so a repeating stall is seen.
                    if let (true, Some(notify)) =
                        (stop_for_notify.is_plan_stalled(), &state.notify_stopped)
                    {
                        let send = notify.execute_stall_restarted(user_id, bot_id, &task_id);
                        match tokio::time::timeout(NOTIFY_BUDGET, send).await {
                            Ok(Ok(n)) => {
                                tracing::info!("Stall restart notification sent to {} chat(s)", n)
                            }
                            Ok(Err(e)) => {
                                tracing::error!("Stall restart notification failed: {e:#}")
                            }
                            Err(_) => tracing::error!("Stall restart notification timed out"),
                        }
                    }
                }
                ReconcileOutcome::SkippedNotEnabled => {
                    tracing::warn!(
                        "Bot desired state is OFF; not restarting. taskArn={}",
                        task_arn
                    );
                }
                ReconcileOutcome::SkippedNotRestartable { newly_stopped } => {
                    tracing::warn!(
                        "Task stop was not restartable (OOM, plan stall, requested restart); skipping restart. taskArn={}",
                        task_arn
                    );
                    // The bot is enabled and now down for good: tell its owner,
                    // once per stop. The send is bounded well under the
                    // function timeout and its failure is logged, not returned:
                    // a timed-out or failed invocation is retried, and the retry
                    // would send again.
                    if let (true, Some(notify)) = (newly_stopped, &state.notify_stopped) {
                        let send = notify.execute(user_id, bot_id, &stop_for_notify);
                        match tokio::time::timeout(NOTIFY_BUDGET, send).await {
                            Ok(Ok(n)) => tracing::info!("Stop notification sent to {} chat(s)", n),
                            Ok(Err(e)) => tracing::error!("Stop notification failed: {e:#}"),
                            Err(_) => tracing::error!("Stop notification timed out"),
                        }
                    }
                }
                ReconcileOutcome::SkippedSuperseded => {
                    tracing::warn!(
                        "Stopped task is not the row's current task (a duplicate or late STOPPED, or a launch's task before its id was attached); not restarting. taskArn={}",
                        task_arn
                    );
                }
                ReconcileOutcome::BotNotFound => {
                    tracing::warn!(
                        "Bot not found for user_id={:?}, bot_id={:?}; skipping restart. taskArn={}",
                        user_id,
                        bot_id,
                        task_arn
                    );
                }
            }
            Ok(())
        }

        other => {
            tracing::info!("Ignore task state change: lastStatus={}", other);
            Ok(())
        }
    }
}
