use std::sync::Arc;

use aws_lambda_events::event::eventbridge::EventBridgeEvent;
use lambda_runtime::{Error, LambdaEvent, run, service_fn, tracing};

use crate::config::TaskStateChangeConfig;
use pbtb_rust::config::configs::load_config;
use pbtb_rust::domain::bot::BotRepository;
use pbtb_rust::domain::botconfig::BotConfigRepository;
use pbtb_rust::domain::identity::IdentityRepository;
use pbtb_rust::domain::runtime::{BotRuntimeRepository, StartLockRepository};
use pbtb_rust::infra::client::{create_dynamodb_client, create_ecs_client, create_s3_client};
use pbtb_rust::infra::{DynamoBotRepository, S3BotConfigRepository, TelegramMessenger};
use pbtb_rust::observability::Telemetry;
use pbtb_rust::usecase::{
    EcsTaskController, EngineRoutedResolver, EngineTaskDefinitions, LaunchTargetResolver,
    NotifyBotStoppedUseCase, ReconcileStoppedTaskUseCase, RecordRunningTaskUseCase, RunTaskUseCase,
    TaskController, TaskRunner,
};

mod config;
mod event_handler;

#[derive(Clone)]
pub struct AppState {
    configs: Arc<TaskStateChangeConfig>,
    reconcile: Arc<ReconcileStoppedTaskUseCase>,
    record_running: Arc<RecordRunningTaskUseCase>,
    /// `None` when no token is configured or it could not be read.
    notify_stopped: Option<Arc<NotifyBotStoppedUseCase>>,
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let telemetry = Arc::new(Telemetry::init("task-state-change-handler"));

    // 冷启动初始化：只执行一次
    let configs: TaskStateChangeConfig =
        load_config().map_err(|e| Error::from(format!("Failed to load configs: {e:#}")))?;

    // ECS client for (re)starting tasks.
    let ecs_client = create_ecs_client(&configs.ecs).await;

    // The engine -> task-definition table. Parsed at cold start so a bad table
    // fails the function load, never a restart.
    let engines = EngineTaskDefinitions::parse(&configs.ecs.td_passivbot_by_engine)
        .map_err(|e| Error::from(format!("APP__ECS__TD_PASSIVBOT_BY_ENGINE: {e:#}")))?;

    // The restart relaunches on the engine the bot's CURRENT config targets, read
    // from the config bucket — the same routing the user's Run goes through.
    let s3_client = create_s3_client(&configs.s3).await;
    let bot_configs: Arc<dyn BotConfigRepository> = Arc::new(S3BotConfigRepository::new(
        s3_client,
        configs.s3.bucket_name.clone(),
    ));
    let launch_targets: Arc<dyn LaunchTargetResolver> =
        Arc::new(EngineRoutedResolver::new(bot_configs, engines));

    // DynamoDB client + repo for reading desired state (Bot.enabled) and
    // recording observed runtime.
    let dynamodb_client = create_dynamodb_client(&configs.dynamodb).await;
    let table_name = configs.dynamodb.table_name.clone();
    let repo = Arc::new(DynamoBotRepository::new(dynamodb_client, table_name));

    // The same repo satisfies every domain trait the use cases need.
    let bots: Arc<dyn BotRepository> = repo.clone();
    let bots_for_notify: Arc<dyn BotRepository> = repo.clone();
    let identities: Arc<dyn IdentityRepository> = repo.clone();
    let runtimes: Arc<dyn BotRuntimeRepository> = repo.clone();
    let runtimes_for_record: Arc<dyn BotRuntimeRepository> = repo.clone();
    let start_locks: Arc<dyn StartLockRepository> = repo.clone();

    let run_task: Arc<dyn TaskRunner> = Arc::new(RunTaskUseCase::new(ecs_client.clone()));
    // Stops a just-restarted task if the bot was disabled mid-launch.
    let stopper: Arc<dyn TaskController> = Arc::new(EcsTaskController::new(ecs_client));
    // The auto-restart goes through the same exclusive start lock as the telebot,
    // so a duplicate STOPPED event cannot launch a second live-trading task.
    let reconcile = Arc::new(ReconcileStoppedTaskUseCase::new(
        bots,
        runtimes,
        start_locks,
        run_task,
        stopper,
        launch_targets,
    ));
    // Observed-running recorder for the RUNNING branch.
    let record_running = Arc::new(RecordRunningTaskUseCase::new(runtimes_for_record));

    let notify_stopped = telegram_messenger(&configs.notify.telegram_token_param)
        .await
        .map(|messenger| {
            Arc::new(NotifyBotStoppedUseCase::new(
                bots_for_notify,
                identities,
                Arc::new(messenger),
            ))
        });

    let state = AppState {
        configs: Arc::new(configs),
        reconcile,
        record_running,
        notify_stopped,
    };

    // 每次 invocation 复用同一个 state（热启动不会重新 init）
    run(service_fn({
        let state = Arc::new(state);
        move |event: LambdaEvent<EventBridgeEvent>| {
            let state = state.clone();
            let telemetry = telemetry.clone();
            async move {
                let result = event_handler::function_handler(event, state).await;
                telemetry.flush();
                result
            }
        }
    }))
    .await
}

/// The messenger for stop notifications, or `None` to run without them. A token
/// that cannot be read is logged, never a failed cold start: the function's
/// main job is relaunching OOM-killed bots, and a notification must not be able
/// to take that down.
async fn telegram_messenger(param: &str) -> Option<TelegramMessenger> {
    let param = param.trim();
    if param.is_empty() {
        tracing::warn!("APP__NOTIFY__TELEGRAM_TOKEN_PARAM is empty; stop notifications are off");
        return None;
    }
    let ssm = aws_sdk_ssm::Client::new(
        &aws_config::defaults(aws_config::BehaviorVersion::latest())
            .load()
            .await,
    );
    let token = match ssm
        .get_parameter()
        .name(param)
        .with_decryption(true)
        .send()
        .await
    {
        Ok(out) => out.parameter.and_then(|p| p.value).unwrap_or_default(),
        Err(e) => {
            tracing::error!(param, error = %aws_sdk_ssm::error::DisplayErrorContext(&e), "cannot read the telegram token; stop notifications are off");
            return None;
        }
    };
    let token = token.trim();
    if token.is_empty() || token == "REPLACE_ME" {
        tracing::error!(
            param,
            "the telegram token parameter holds no token; stop notifications are off"
        );
        return None;
    }
    match TelegramMessenger::new(token.to_string()) {
        Ok(m) => Some(m),
        Err(e) => {
            tracing::error!(error = %e, "cannot build the telegram client; stop notifications are off");
            None
        }
    }
}
