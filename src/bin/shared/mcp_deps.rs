//! The composition root both MCP binaries share.
//!
//! Outside `src/`, and included by each bin rather than exported from the
//! library, so library code cannot reach it: a composition root is the one place
//! allowed to name concrete infra, and putting it on the public surface would
//! offer every layer a shortcut past the dependency direction.

use anyhow::Context;
use pbtb_rust::config::configs::Configs;
use pbtb_rust::domain::{self, SystemClock};
use pbtb_rust::infra::client::{
    setup_dynamodb_with_configs, setup_ecs_with_configs, setup_s3_with_configs,
};
use pbtb_rust::infra::{
    BybitMarket, DynamoBotRepository, S3ApiKeyRepository, S3BotConfigRepository, S3LiveFillStore,
    S3MarketTrendStore, S3PaperFillRepository, S3ReturnCurveRepository, S3ShowcaseStore,
    S3TemplateAudienceStore, S3TemplateBacktestRepository, S3TemplateRepository,
};
use pbtb_rust::interface::{api, mcp};
use pbtb_rust::usecase::*;
use std::sync::Arc;

/// Wire the use cases the tools drive. A strictly smaller set than telebot's:
/// no add-bot dialogue, no whole-config write.
#[allow(dead_code)]
pub async fn mcp_deps(configs: &Configs) -> anyhow::Result<mcp::Deps> {
    Ok(wire(configs).await?.mcp)
}

/// Wire the REST surface: the tool set plus what only the web offers — key
/// entry and signup.
#[allow(dead_code)]
pub async fn api_deps(configs: &Configs) -> anyhow::Result<api::Deps> {
    wire(configs).await
}

async fn wire(configs: &Configs) -> anyhow::Result<api::Deps> {
    let (dynamodb_client, table_name) = setup_dynamodb_with_configs(configs).await;
    let (s3_client, bucket_name) = setup_s3_with_configs(configs).await;
    let (ecs_client, cluster_arn, td_by_engine) = setup_ecs_with_configs(configs).await;
    let engines =
        EngineTaskDefinitions::parse(&td_by_engine).context("APP__ECS__TD_PASSIVBOT_BY_ENGINE")?;
    let container_name = configs.ecs.td_passivbot_container_name.clone();

    let bot_repository = Arc::new(DynamoBotRepository::new(dynamodb_client, table_name));
    let templates: Arc<dyn domain::configtemplate::ConfigTemplateRepository> = Arc::new(
        S3TemplateRepository::new(s3_client.clone(), bucket_name.clone()),
    );
    let bot_configs: Arc<dyn domain::botconfig::BotConfigRepository> = Arc::new(
        S3BotConfigRepository::new(s3_client.clone(), bucket_name.clone()),
    );
    let paper_fills: Arc<dyn domain::PaperFillRepository> = Arc::new(S3PaperFillRepository::new(
        s3_client.clone(),
        bucket_name.clone(),
    ));
    let api_keys: Arc<dyn domain::ApiKeyRepository> = Arc::new(S3ApiKeyRepository::new(
        s3_client.clone(),
        bucket_name.clone(),
    ));
    let template_backtests: Arc<dyn domain::TemplateBacktestRepository> = Arc::new(
        S3TemplateBacktestRepository::new(s3_client.clone(), bucket_name),
    );
    // The chart bucket is in the same account and region as the config bucket,
    // so the one client serves both; only the bucket differs.
    let curves = configs.chart.as_ref().map(|chart| {
        Arc::new(S3ReturnCurveRepository::new(
            s3_client.clone(),
            chart.bucket_name.clone(),
            chart.key_prefix.clone(),
        )) as Arc<dyn domain::ReturnCurveRepository>
    });
    let get_bot_returns_usecase = curves
        .clone()
        .map(|curves| Arc::new(GetBotReturnsUseCase::new(curves)));

    let market_trend = configs.chart.as_ref().map(|chart| {
        Arc::new(S3MarketTrendStore::new(
            s3_client.clone(),
            chart.bucket_name.clone(),
            &chart.key_prefix,
        )) as Arc<dyn domain::MarketTrendRepository>
    });
    let live_fills_client = s3_client.clone();
    let clock = Arc::new(SystemClock);
    // The template switch and the showcase switch publish to the same chart
    // bucket; where none is configured each saves its choice alone.
    let template_audience_publisher = configs.chart.as_ref().map(|chart| {
        Arc::new(S3TemplateAudienceStore::new(s3_client.clone(), chart))
            as Arc<dyn domain::TemplateAudiencePublisher>
    });
    let showcase_publisher = configs.chart.as_ref().map(|chart| {
        Arc::new(S3ShowcaseStore::new(s3_client, chart, clock.clone()))
            as Arc<dyn domain::ShowcasePublisher>
    });
    let bots: Arc<dyn domain::BotRepository> = bot_repository.clone();
    let runtimes: Arc<dyn domain::BotRuntimeRepository> = bot_repository.clone();
    let live_fills = configs.chart.as_ref().map(|chart| {
        Arc::new(S3LiveFillStore::new(
            live_fills_client,
            chart.bucket_name.clone(),
            chart.key_prefix.clone(),
        )) as Arc<dyn domain::LiveFillRepository>
    });
    let get_live_fills_usecase = live_fills
        .clone()
        .zip(curves.clone())
        .map(|(fills, curves)| {
            Arc::new(GetLiveFillsUseCase::new(
                bots.clone(),
                fills,
                bot_repository.clone(),
                curves,
            ))
        });
    let alerts_usecase = Arc::new(AlertsUseCase::new(
        bots.clone(),
        runtimes.clone(),
        market_trend,
        bot_repository.clone(),
        clock.clone(),
    ));
    let get_bot_accounts_usecase = Arc::new(GetBotAccountsUseCase::new(
        bots.clone(),
        paper_fills.clone(),
        live_fills,
        bot_repository.clone(),
        curves,
    ));
    let market = Arc::new(BybitMarket::new().context("Failed to build the market data client")?);
    let get_klines_usecase = Arc::new(GetKlinesUseCase::new(market.clone()));
    let get_ticker_usecase = Arc::new(GetTickerUseCase::new(market));
    let start_locks: Arc<dyn domain::StartLockRepository> = bot_repository.clone();
    let config_switches: Arc<dyn domain::ConfigSwitchRepository> = bot_repository.clone();

    let launch_targets: Arc<dyn LaunchTargetResolver> = Arc::new(EngineRoutedResolver::new(
        bot_configs.clone(),
        engines.clone(),
    ));
    let task_runner: Arc<dyn TaskRunner> = Arc::new(RunTaskUseCase::new(ecs_client.clone()));
    let task_controller: Arc<dyn TaskController> = Arc::new(EcsTaskController::new(ecs_client));

    let identities: Arc<dyn domain::IdentityRepository> = bot_repository.clone();
    let add_bot_usecase = Arc::new(AddBotUseCase::new(
        bots.clone(),
        api_keys.clone(),
        clock.clone(),
    ));
    let promote_paper_bot_usecase = Arc::new(PromotePaperBotUseCase::new(
        bots.clone(),
        start_locks.clone(),
        api_keys.clone(),
        bot_configs.clone(),
        config_switches.clone(),
        clock.clone(),
        engines.clone(),
    ));
    let get_template_usecase = Arc::new(GetTemplateUseCase::new(templates.clone()));
    let get_template_backtests_usecase = Arc::new(GetTemplateBacktestsUseCase::new(
        templates.clone(),
        template_backtests,
    ));
    let set_template_audience_usecase = Arc::new(SetTemplateAudienceUseCase::new(
        templates.clone(),
        clock.clone(),
        template_audience_publisher.clone(),
    ));
    let showcase_usecase = Arc::new(BotShowcaseUseCase::new(
        bots.clone(),
        clock.clone(),
        showcase_publisher,
    ));
    let set_bot_leader_url_usecase =
        Arc::new(SetBotLeaderUrlUseCase::new(bots.clone(), clock.clone()));
    let list_identities_usecase = Arc::new(ListIdentitiesUseCase::new(identities.clone()));
    let users: Arc<dyn domain::UserRepository> = bot_repository.clone();
    let tickets: Arc<dyn domain::LinkTicketRepository> = bot_repository.clone();
    let signup_usecase = Arc::new(SignupUseCase::new(identities.clone(), users, clock.clone()));
    let issue_bind_ticket_usecase =
        Arc::new(IssueTelegramBindTicketUseCase::new(tickets, clock.clone()));
    let unbind_telegram_usecase = Arc::new(UnbindTelegramUseCase::new(identities));
    let bot_username = configs.telegram.bot_username.clone();

    let start_bot_usecase = Arc::new(StartBotUseCase::new(
        bots.clone(),
        runtimes.clone(),
        start_locks,
        task_runner,
        task_controller.clone(),
        clock.clone(),
        cluster_arn.clone(),
        launch_targets,
        container_name,
    ));
    let get_task_image_usecase = Arc::new(GetTaskImageUseCase::new(
        task_controller.clone(),
        cluster_arn.clone(),
    ));
    let stop_bot_usecase = Arc::new(StopBotUseCase::new(
        bots.clone(),
        runtimes.clone(),
        task_controller,
        clock.clone(),
        cluster_arn,
    ));
    let restart_bot_usecase = Arc::new(RestartBotUseCase::new(
        bots.clone(),
        runtimes.clone(),
        stop_bot_usecase.clone(),
        start_bot_usecase.clone(),
        clock.clone(),
    ));

    let mcp = mcp::Deps {
        add_bot_usecase: add_bot_usecase.clone(),
        list_bots_usecase: Arc::new(ListBotsUseCase::new(bots.clone())),
        delete_bot_usecase: Arc::new(DeleteBotUseCase::new(bots.clone(), api_keys)),
        list_templates_usecase: Arc::new(ListTemplatesUseCase::new(templates.clone())),
        apply_template_usecase: Arc::new(ApplyTemplateUseCase::new(
            templates.clone(),
            bots.clone(),
            bot_configs.clone(),
            config_switches,
            clock.clone(),
            engines.clone(),
        )),
        get_bot_config_usecase: Arc::new(GetBotConfigUseCase::new(bot_configs.clone())),
        set_strategy_side_usecase: Arc::new(SetStrategySideUseCase::new(
            bot_configs.clone(),
            clock.clone(),
        )),
        set_bot_runtime_usecase: Arc::new(SetBotRuntimeUseCase::new(
            bots.clone(),
            bot_configs,
            engines,
            clock.clone(),
        )),
        get_bot_runtime_usecase: Arc::new(GetBotRuntimeUseCase::new(runtimes.clone())),
        get_task_image_usecase,
        start_bot_usecase,
        stop_bot_usecase,
        restart_bot_usecase,
        get_template_usecase,
        fork_template_usecase: Arc::new(ForkTemplateUseCase::new(templates.clone(), clock.clone())),
        set_template_labels_usecase: Arc::new(SetTemplateLabelsUseCase::new(
            templates.clone(),
            clock.clone(),
            template_audience_publisher,
        )),
        set_template_parent_usecase: Arc::new(SetTemplateParentUseCase::new(
            templates.clone(),
            clock.clone(),
        )),
        promote_template_usecase: Arc::new(PromoteTemplateUseCase::new(
            templates.clone(),
            clock.clone(),
        )),
        get_bot_returns_usecase,
        get_paper_fills_usecase: Arc::new(GetPaperFillsUseCase::new(bots.clone(), paper_fills)),
        list_identities_usecase,
        issue_bind_ticket_usecase,
        unbind_telegram_usecase,
        bot_username,
    };

    Ok(api::Deps {
        mcp,
        add_bot_usecase,
        promote_paper_bot_usecase,
        signup_usecase,
        showcase_usecase,
        set_bot_leader_url_usecase,
        set_template_audience_usecase,
        get_template_backtests_usecase,
        get_live_fills_usecase,
        alerts_usecase,
        get_bot_accounts_usecase,
        get_klines_usecase,
        get_ticker_usecase,
    })
}
