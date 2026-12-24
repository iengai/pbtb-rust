//! The Telegram bot's composition root, shared by the binary that polls for
//! updates (`src/main.rs`) and the function they are pushed to
//! (`telebot_webhook`).
//!
//! Included by each bin rather than exported from the library, for the reason
//! `mcp_deps.rs` gives.

use anyhow::Context;
use pbtb_rust::config::configs::Configs;
use pbtb_rust::domain::{self, SystemClock};
use pbtb_rust::infra::client::{
    setup_dynamodb_with_configs, setup_ecs_with_configs, setup_s3_with_configs,
};
use pbtb_rust::infra::{
    DynamoBotRepository, S3ApiKeyRepository, S3BotConfigRepository, S3TemplateRepository,
};
use pbtb_rust::interface::telegram::{Deps, router};
use pbtb_rust::usecase::*;
use std::sync::Arc;
use teloxide::prelude::DependencyMap;

/// What the handlers extract from, and the ledger the push entrance claims
/// updates in.
pub struct Telebot {
    pub handler_deps: DependencyMap,
    #[allow(dead_code)]
    pub updates: Arc<dyn domain::InboundUpdateRepository>,
}

pub async fn telebot(configs: &Configs) -> anyhow::Result<Telebot> {
    // Setup DynamoDB
    let (dynamodb_client, table_name) = setup_dynamodb_with_configs(configs).await;
    // Setup S3
    let (s3_client, bucket_name) = setup_s3_with_configs(configs).await;
    // Setup ECS (for telebot Run/Stop -> RunTask/StopTask actuation)
    let (ecs_client, cluster_arn, td_by_engine) = setup_ecs_with_configs(configs).await;
    // engine line -> passivbot task definition; a bad table fails startup.
    let engines =
        EngineTaskDefinitions::parse(&td_by_engine).context("APP__ECS__TD_PASSIVBOT_BY_ENGINE")?;
    let container_name = configs.ecs.td_passivbot_container_name.clone();

    // Create repositories
    let bot_repository = Arc::new(DynamoBotRepository::new(dynamodb_client, table_name));
    let template_repository = Arc::new(S3TemplateRepository::new(
        s3_client.clone(),
        bucket_name.clone(),
    ));
    let bot_config_repository = Arc::new(S3BotConfigRepository::new(
        s3_client.clone(),
        bucket_name.clone(),
    ));
    let api_keys_repository = Arc::new(S3ApiKeyRepository::new(s3_client, bucket_name));
    // Use cases depend on the domain ApiKeyRepository port, not the concrete infra impl.
    let api_keys_repo: Arc<dyn domain::ApiKeyRepository> = api_keys_repository.clone();

    // Create clock
    let clock = Arc::new(SystemClock);

    // Create use cases - Bot management
    let list_bots_usecase = Arc::new(ListBotsUseCase::new(bot_repository.clone()));
    let add_bot_usecase = Arc::new(AddBotUseCase::new(
        bot_repository.clone(),
        api_keys_repo.clone(),
        clock.clone(),
    ));
    let delete_bot_usecase = Arc::new(DeleteBotUseCase::new(
        bot_repository.clone(),
        api_keys_repo.clone(),
    ));

    // Create use cases - Template management
    let list_templates_usecase = Arc::new(ListTemplatesUseCase::new(template_repository.clone()));

    // Create use cases - Bot config management
    // DynamoBotRepository also implements ConfigSwitchRepository; the same Arc is
    // upcast into that port so applying a template records the switch timeline the
    // return-curve chart annotates.
    let config_switches: Arc<dyn domain::ConfigSwitchRepository> = bot_repository.clone();
    let apply_template_usecase = Arc::new(ApplyTemplateUseCase::new(
        template_repository.clone(),
        bot_repository.clone(),
        bot_config_repository.clone(),
        config_switches,
        clock.clone(),
        engines.clone(),
    ));
    let get_bot_config_usecase = Arc::new(GetBotConfigUseCase::new(bot_config_repository.clone()));
    let update_bot_config_usecase = Arc::new(UpdateBotConfigUseCase::new(
        bot_config_repository.clone(),
        clock.clone(),
    ));
    let set_strategy_side_usecase = Arc::new(SetStrategySideUseCase::new(
        bot_config_repository.clone(),
        clock.clone(),
    ));
    // Per-bot image choice within the engine line (Python passivbot vs
    // pb-runner); gated on the same table the launch resolves against.
    let set_bot_runtime_usecase = Arc::new(SetBotRuntimeUseCase::new(
        bot_repository.clone(),
        bot_config_repository.clone(),
        engines.clone(),
        clock.clone(),
    ));

    // Create use cases - Runtime / desired-state management
    // DynamoBotRepository implements BotRepository, BotRuntimeRepository and
    // StartLockRepository, so coerce the same Arc into each trait object.
    let bots_dyn: Arc<dyn domain::BotRepository> = bot_repository.clone();
    // The operator's showcase link on a bot; the role check is the use case's.
    let set_bot_public_url_usecase =
        Arc::new(SetBotPublicUrlUseCase::new(bots_dyn.clone(), clock.clone()));
    let runtimes_dyn: Arc<dyn domain::BotRuntimeRepository> = bot_repository.clone();
    let start_locks: Arc<dyn domain::StartLockRepository> = bot_repository.clone();
    let get_bot_runtime_usecase = Arc::new(GetBotRuntimeUseCase::new(runtimes_dyn.clone()));

    // Who a sender is: the `telegram` identity row, then the account behind it.
    let link_tickets: Arc<dyn domain::identity::LinkTicketRepository> = bot_repository.clone();
    let identities: Arc<dyn domain::IdentityRepository> = bot_repository.clone();
    let users: Arc<dyn domain::UserRepository> = bot_repository.clone();
    let resolve_sender_usecase =
        Arc::new(ResolveTelegramSenderUseCase::new(identities.clone(), users));
    let bind_telegram_usecase = Arc::new(BindTelegramUseCase::new(
        link_tickets,
        identities.clone(),
        clock.clone(),
    ));
    let unbind_telegram_usecase = Arc::new(UnbindTelegramUseCase::new(identities));

    // Create use cases - ECS actuation (Run/Stop buttons -> RunTask/StopTask)
    // A launch is routed to the task definition registered for the engine line the
    // bot's stored config targets (config_version), so a proven v7 strategy is
    // never started on a v8 binary or vice versa.
    let bot_configs_port: Arc<dyn domain::botconfig::BotConfigRepository> =
        bot_config_repository.clone();
    let launch_targets: Arc<dyn LaunchTargetResolver> =
        Arc::new(EngineRoutedResolver::new(bot_configs_port, engines));
    let task_runner: Arc<dyn TaskRunner> = Arc::new(RunTaskUseCase::new(ecs_client.clone()));
    let task_controller: Arc<dyn TaskController> = Arc::new(EcsTaskController::new(ecs_client));
    let start_bot_usecase = Arc::new(StartBotUseCase::new(
        bots_dyn.clone(),
        runtimes_dyn.clone(),
        start_locks,
        task_runner,
        task_controller.clone(),
        clock.clone(),
        cluster_arn.clone(),
        launch_targets,
        container_name,
    ));
    let stop_bot_usecase = Arc::new(StopBotUseCase::new(
        bots_dyn.clone(),
        runtimes_dyn.clone(),
        task_controller,
        clock.clone(),
        cluster_arn,
    ));
    let restart_bot_usecase = Arc::new(RestartBotUseCase::new(
        bots_dyn,
        runtimes_dyn,
        stop_bot_usecase.clone(),
        start_bot_usecase.clone(),
        clock.clone(),
    ));

    // Construct dependencies
    let deps = Deps {
        // Bot management
        list_bots_usecase,
        add_bot_usecase,
        delete_bot_usecase,
        // Template management
        list_templates_usecase,
        // Bot config management
        apply_template_usecase,
        get_bot_config_usecase,
        update_bot_config_usecase,
        set_strategy_side_usecase,
        set_bot_runtime_usecase,
        set_bot_public_url_usecase,
        // Runtime / desired-state management
        get_bot_runtime_usecase,
        // Sender resolution and Telegram binding
        resolve_sender_usecase,
        bind_telegram_usecase,
        unbind_telegram_usecase,
        // ECS actuation
        start_bot_usecase,
        stop_bot_usecase,
        restart_bot_usecase,
    };

    Ok(Telebot {
        handler_deps: router::deps_map(deps, bot_repository.clone(), clock),
        updates: bot_repository,
    })
}
