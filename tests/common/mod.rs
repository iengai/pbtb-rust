//! End-to-end harness: a synthetic Telegram update goes through the real
//! router, the real handlers and the real use cases, onto DynamoDB Local.
//!
//! What is real: the handler tree (`router::schema`, so branch order is under
//! test), every use case, and every DynamoDB write — including the exclusive
//! start lock's conditional expressions, which an in-memory mock cannot check.
//! What is faked: object storage, ECS, and the Bot API.
//!
//! `#![allow(dead_code)]` because each test binary compiles the whole module
//! and uses part of it.
#![allow(dead_code)]

pub mod dynamo;
pub mod fakes;
pub mod oauth;
pub mod telegram;

use std::ops::ControlFlow;
use std::sync::Arc;

use pbtb_rust::domain;
use pbtb_rust::infra::DynamoBotRepository;
use pbtb_rust::interface::telegram::{
    Deps, router,
    states::{BotContext, DialogueState},
    storage::ChatStorage,
    webhook,
};
use pbtb_rust::interface::{api, mcp};
use pbtb_rust::usecase::*;
use serde_json::Value;
use teloxide::prelude::*;
use teloxide::types::Me;

use fakes::{
    FixedClock, InMemoryApiKeys, InMemoryBotConfigs, InMemoryKlines, InMemoryLiveFills,
    InMemoryMarketTrend, InMemoryPaperFills, InMemoryReturnCurves, InMemoryShowcasePublisher,
    InMemoryTemplateAudiencePublisher, InMemoryTemplateBacktests, InMemoryTemplates, RecordingEcs,
};
use telegram::FakeTelegram;

pub const CLUSTER_ARN: &str = "arn:aws:ecs:us-east-1:000000000000:cluster/test";
pub const CONTAINER_NAME: &str = "passivbot-container";
pub const TD_V7: &str = "arn:aws:ecs:us-east-1:000000000000:task-definition/pb-v7:1";
pub const TD_V8: &str = "arn:aws:ecs:us-east-1:000000000000:task-definition/pb-v8:1";
pub const TD_V9_RS: &str = "arn:aws:ecs:us-east-1:000000000000:task-definition/pb-v9-rs:1";
pub const TD_PBTB1: &str = "arn:aws:ecs:us-east-1:000000000000:task-definition/pb-pbtb1:1";
/// The instant `FixedClock` reports, so timestamp assertions are exact.
pub const NOW: i64 = 1_700_000_000;
/// The URL the HTTP edge answers as. Only its shape matters here — it is what a
/// refusal points a client at, and what a token has to be audienced for.
pub const RESOURCE: &str = "https://abc123.lambda-url.ap-northeast-1.on.aws/";
pub const LINK_URL: &str = "https://abc123.lambda-url.ap-northeast-1.on.aws/link";
/// The web console the bot points a stranger at.
pub const SITE_URL: &str = "https://console.example.test/";
/// The bot's username, for the bind deep link.
pub const BOT_USERNAME: &str = "pbtb_test_bot";

pub struct Harness {
    /// Holds the fixture's table (and its container, when it started one).
    _db: dynamo::Dynamo,
    pub telegram: FakeTelegram,
    pub bots: Arc<DynamoBotRepository>,
    pub configs: Arc<InMemoryBotConfigs>,
    pub api_keys: Arc<InMemoryApiKeys>,
    pub ecs: Arc<RecordingEcs>,
    pub templates: Arc<InMemoryTemplates>,
    pub backtests: Arc<InMemoryTemplateBacktests>,
    pub curves: Arc<InMemoryReturnCurves>,
    pub paper_fills: Arc<InMemoryPaperFills>,
    pub live_fills: Arc<InMemoryLiveFills>,
    pub market_trend: Arc<InMemoryMarketTrend>,
    pub klines: Arc<InMemoryKlines>,
    pub showcase: Arc<InMemoryShowcasePublisher>,
    pub template_audiences: Arc<InMemoryTemplateAudiencePublisher>,
    schema: teloxide::dispatching::UpdateHandler<DependencyMap>,
    deps_map: DependencyMap,
    bot: Bot,
    me: Me,
}

impl Harness {
    /// Build the whole stack, with the operator's account in place: an active
    /// account whose id is the Telegram id (as a tenant that predates account
    /// rows has), bound to that Telegram id. `None` when no DynamoDB Local is
    /// reachable, matching the skip behaviour of the repository suite.
    pub async fn start() -> Option<Self> {
        let h = Self::start_empty().await?;
        h.given_account(&telegram::USER_ID.to_string(), 0).await;
        h.given_link(
            domain::identity::PROVIDER_TELEGRAM,
            &telegram::USER_ID.to_string(),
            &telegram::USER_ID.to_string(),
        )
        .await;
        Some(h)
    }

    /// The stack with no accounts at all.
    pub async fn start_empty() -> Option<Self> {
        let db = dynamo::start().await?;

        let bots = Arc::new(DynamoBotRepository::new(
            db.client.clone(),
            db.table.clone(),
        ));
        let configs = Arc::new(InMemoryBotConfigs::default());
        let api_keys = Arc::new(InMemoryApiKeys::default());
        let ecs = Arc::new(RecordingEcs::default());
        let templates = Arc::new(InMemoryTemplates::default());
        let clock = Arc::new(FixedClock(NOW));

        let deps = build_deps(
            bots.clone(),
            configs.clone(),
            api_keys.clone(),
            ecs.clone(),
            templates.clone(),
            clock,
        );

        let telegram = FakeTelegram::start().await;
        let bot = telegram.bot();

        Some(Self {
            _db: db,
            telegram,
            bots: bots.clone(),
            configs,
            api_keys,
            ecs,
            templates,
            backtests: Arc::new(InMemoryTemplateBacktests::default()),
            curves: Arc::new(InMemoryReturnCurves::default()),
            paper_fills: Arc::new(InMemoryPaperFills::default()),
            live_fills: Arc::new(InMemoryLiveFills::default()),
            market_trend: Arc::new(InMemoryMarketTrend::default()),
            klines: Arc::new(InMemoryKlines::default()),
            showcase: Arc::new(InMemoryShowcasePublisher::default()),
            template_audiences: Arc::new(InMemoryTemplateAudiencePublisher::default()),
            schema: router::schema(SITE_URL.to_string()),
            deps_map: router::deps_map(deps, bots.clone(), Arc::new(FixedClock(NOW))),
            bot,
            me: me_stub(),
        })
    }

    /// Push one update through the router. `true` when a branch claimed it.
    ///
    /// The dispatcher's own loop is skipped deliberately: it adds an update
    /// stream and a shutdown handshake without adding coverage of this crate's
    /// code, and dispatching the schema directly makes "was it handled" an
    /// answer rather than a timeout.
    pub async fn send(&self, update: Value) -> bool {
        // Via a string, not `from_value`: teloxide's `UpdateKind` visitor asks
        // for a borrowed `&str` key, which an owned `serde_json::Value` cannot
        // provide, and its fallback leaves the map consumed. The update then
        // deserializes to `UpdateKind::Error` with no sender and no chat — no
        // error, just an update that matches nothing.
        let update: Update = serde_json::from_str(&update.to_string()).expect("valid update json");
        let mut deps = self.deps_map.clone();
        deps.insert(update);
        deps.insert(self.bot.clone());
        deps.insert(self.me.clone());

        match self.schema.dispatch(deps).await {
            ControlFlow::Break(result) => {
                // A handler that fails maps its error to an empty map, so the
                // update is still "handled"; the reply text is what a test
                // asserts on.
                let _ = result;
                true
            }
            ControlFlow::Continue(_) => false,
        }
    }

    /// The push entrance over this harness's dependencies, admitting only
    /// requests that carry `secret`.
    pub fn webhook(&self, secret: &str) -> webhook::Webhook {
        let bot = self.bot.clone();
        webhook::Webhook::new(
            secret.to_string(),
            self.bots.clone(),
            Arc::new(FixedClock(NOW)),
            Arc::new(move || bot.clone()),
            self.me.clone(),
            self.deps_map.clone(),
            SITE_URL.to_string(),
        )
    }

    /// Keep the chats' state in `conversations` from here on.
    pub fn with_conversations(
        &mut self,
        conversations: Arc<dyn domain::conversation::ConversationRepository>,
    ) {
        let clock = Arc::new(FixedClock(NOW));
        self.deps_map.insert(ChatStorage::<DialogueState>::new(
            conversations.clone(),
            clock.clone(),
        ));
        self.deps_map
            .insert(ChatStorage::<BotContext>::new(conversations, clock));
    }

    /// Build the production dispatcher over this harness's dependencies. `send`
    /// dispatches the schema directly and so skips the type check the build
    /// runs, which panics when a handler extracts a value nothing provides.
    pub fn build_dispatcher(&self) {
        let _ = router::dispatcher(
            self.bot.clone(),
            self.deps_map.clone(),
            SITE_URL.to_string(),
        );
    }

    /// Everything the chat was told so far.
    pub async fn transcript(&self) -> String {
        self.telegram.transcript().await
    }

    /// Seed a bot straight into the repository, skipping the add dialogue.
    pub async fn given_bot(&self, bot: domain::bot::Bot) {
        use domain::bot::BotRepository;
        self.bots.save(&bot).await.expect("seed bot");
    }

    /// An active account at `vip_level`, as signing up on the web leaves one.
    pub async fn given_account(&self, user_id: &str, vip_level: u8) {
        use domain::user::UserRepository;
        let mut user = domain::User::new(user_id.to_string(), None, NOW);
        user.vip_level = vip_level;
        assert!(
            self.bots.create_user(&user).await.expect("seed account"),
            "account {user_id} seeded twice"
        );
    }

    /// Suspend an account, as an operator would.
    pub async fn given_suspended(&self, user_id: &str) {
        use domain::user::UserRepository;
        self.bots
            .set_status(user_id, domain::UserStatus::Suspended, NOW)
            .await
            .expect("suspend");
    }

    /// A one-time Telegram bind token for `user_id`, as the web hands out.
    pub async fn given_bind_ticket(&self, user_id: &str) -> String {
        let tickets: Arc<dyn domain::identity::LinkTicketRepository> = self.bots.clone();
        IssueTelegramBindTicketUseCase::new(tickets, Arc::new(FixedClock(NOW)))
            .execute(user_id)
            .await
            .expect("issue a bind ticket")
    }
}

/// The engine line -> task definition table the launch path routes against.
fn engines() -> EngineTaskDefinitions {
    EngineTaskDefinitions::parse(&format!(
        "7={TD_V7},8={TD_V8},9rs={TD_V9_RS},pbtb1={TD_PBTB1}"
    ))
    .expect("engine table")
}

impl Harness {
    /// The MCP tool surface over the same repositories the telegram adapter
    /// drives, so a tool call and a button press meet the same start lock and the
    /// same rows.
    pub fn mcp_tools(&self, auth: Arc<dyn mcp::Authenticator>) -> mcp::BotTools {
        mcp::BotTools::new(self.mcp_deps(), auth)
    }

    /// The same surface behind the HTTP edge, reached only with `token`.
    pub fn http_mcp(&self, token: &str) -> mcp::HttpMcp {
        self.http_mcp_with(
            Arc::new(mcp::StaticToken::new(token, telegram::USER_ID.to_string())),
            mcp::http::Metadata::unissued(RESOURCE),
        )
    }

    /// The HTTP edge with a caller-supplied verifier, for the OAuth path.
    pub fn http_mcp_with(
        &self,
        tokens: Arc<dyn mcp::TokenVerifier>,
        metadata: mcp::http::Metadata,
    ) -> mcp::HttpMcp {
        mcp::HttpMcp::new(self.mcp_deps(), tokens, metadata)
    }

    /// The REST surface behind the same edge, reached only with `token`.
    pub fn http_api(&self, token: &str) -> api::WebApi {
        self.http_api_with(Arc::new(mcp::StaticToken::new(
            token,
            telegram::USER_ID.to_string(),
        )))
    }

    /// The REST surface with a caller-supplied verifier, for scope and tenant
    /// cases.
    pub fn http_api_with(&self, tokens: Arc<dyn mcp::TokenVerifier>) -> api::WebApi {
        api::WebApi::new(
            self.api_deps(),
            tokens,
            mcp::http::Metadata::unissued(RESOURCE),
        )
    }

    fn api_deps(&self) -> api::Deps {
        let bots_dyn: Arc<dyn domain::BotRepository> = self.bots.clone();
        let identities: Arc<dyn domain::IdentityRepository> = self.bots.clone();
        let users: Arc<dyn domain::UserRepository> = self.bots.clone();
        let clock = Arc::new(FixedClock(NOW));
        api::Deps {
            mcp: self.mcp_deps(),
            add_bot_usecase: Arc::new(AddBotUseCase::new(
                bots_dyn.clone(),
                self.api_keys.clone(),
                clock.clone(),
            )),
            promote_paper_bot_usecase: Arc::new(PromotePaperBotUseCase::new(
                bots_dyn.clone(),
                self.bots.clone(),
                self.api_keys.clone(),
                self.configs.clone(),
                self.bots.clone(),
                clock.clone(),
                engines(),
            )),
            signup_usecase: Arc::new(SignupUseCase::new(identities, users, clock.clone())),
            set_bot_leader_url_usecase: Arc::new(SetBotLeaderUrlUseCase::new(
                bots_dyn.clone(),
                clock.clone(),
            )),
            showcase_usecase: Arc::new(BotShowcaseUseCase::new(
                bots_dyn,
                clock,
                Some(self.showcase.clone()),
            )),
            set_template_audience_usecase: Arc::new(SetTemplateAudienceUseCase::new(
                self.templates.clone(),
                Arc::new(FixedClock(NOW)),
                Some(self.template_audiences.clone()),
            )),
            alerts_usecase: Arc::new(AlertsUseCase::new(
                self.bots.clone(),
                self.bots.clone(),
                Some(self.market_trend.clone()),
                self.bots.clone(),
                Arc::new(FixedClock(NOW)),
            )),
            get_bot_accounts_usecase: Arc::new(GetBotAccountsUseCase::new(
                self.bots.clone(),
                self.paper_fills.clone(),
                Some(self.live_fills.clone()),
                self.bots.clone(),
                Some(self.curves.clone()),
            )),
            get_klines_usecase: Arc::new(GetKlinesUseCase::new(self.klines.clone())),
            get_ticker_usecase: Arc::new(GetTickerUseCase::new(self.klines.clone())),
            get_live_fills_usecase: Some(Arc::new(GetLiveFillsUseCase::new(
                self.bots.clone(),
                self.live_fills.clone(),
                self.bots.clone(),
                self.curves.clone(),
            ))),
            get_template_backtests_usecase: Arc::new(GetTemplateBacktestsUseCase::new(
                self.templates.clone(),
                self.backtests.clone(),
            )),
        }
    }

    /// The OAuth verifier over this harness's rows, pointed at a stand-in
    /// issuer: the only verifier that can identify a subject with no account.
    pub async fn oauth_verifier(&self, issuer: &str) -> Arc<dyn mcp::TokenVerifier> {
        let verifier =
            mcp::OAuthTokens::discover(issuer, RESOURCE, self.bots.clone(), self.bots.clone())
                .await
                .expect("the issuer publishes discovery and a key set");
        Arc::new(verifier)
    }

    /// The account-linking flow over the same repositories, pointed at a
    /// stand-in authorization server.
    pub async fn link_flow(&self, issuer: &str) -> pbtb_rust::interface::link::LinkFlow {
        let tickets: Arc<dyn domain::identity::LinkTicketRepository> = self.bots.clone();
        let identities: Arc<dyn domain::IdentityRepository> = self.bots.clone();
        let client = pbtb_rust::interface::link::OAuthClient::discover(
            issuer,
            "a-client-id",
            "a-client-secret",
            format!("{RESOURCE}link/callback"),
        )
        .await
        .expect("the issuer publishes its endpoints");

        pbtb_rust::interface::link::LinkFlow::new(
            tickets,
            identities,
            Arc::new(FixedClock(NOW)),
            client,
            "workos",
        )
    }

    /// A one-time link URL for `user_id`, as the bot's button would hand out.
    pub async fn given_link_ticket(&self, user_id: &str, chat_id: i64) -> String {
        let tickets: Arc<dyn domain::identity::LinkTicketRepository> = self.bots.clone();
        IssueLinkTicketUseCase::new(tickets, Arc::new(FixedClock(NOW)), LINK_URL)
            .execute(user_id, chat_id)
            .await
            .expect("issue a ticket")
    }

    /// Link an external identity to a tenant, the way the flow does.
    ///
    /// Through the repository rather than the client, so the fixture leaves both
    /// rows a real link leaves — a test that set up only the identity row would
    /// be exercising a state the flow never produces.
    pub async fn given_link(&self, provider: &str, subject: &str, user_id: &str) {
        let identities: &dyn domain::IdentityRepository = self.bots.as_ref();
        identities
            .link(
                provider,
                subject,
                &domain::LinkedIdentity {
                    user_id: user_id.to_string(),
                    email: None,
                    linked_at: NOW,
                },
            )
            .await
            .expect("link the identity");
    }

    fn mcp_deps(&self) -> mcp::Deps {
        let engines = engines();
        let bots_dyn: Arc<dyn domain::BotRepository> = self.bots.clone();
        let identities: Arc<dyn domain::IdentityRepository> = self.bots.clone();
        let tickets: Arc<dyn domain::LinkTicketRepository> = self.bots.clone();
        let runtimes_dyn: Arc<dyn domain::BotRuntimeRepository> = self.bots.clone();
        let locks: Arc<dyn domain::StartLockRepository> = self.bots.clone();
        let switches: Arc<dyn domain::ConfigSwitchRepository> = self.bots.clone();
        let configs_dyn: Arc<dyn domain::botconfig::BotConfigRepository> = self.configs.clone();
        let clock = Arc::new(FixedClock(NOW));
        let targets: Arc<dyn LaunchTargetResolver> = Arc::new(EngineRoutedResolver::new(
            configs_dyn.clone(),
            engines.clone(),
        ));

        let start_bot_usecase = Arc::new(StartBotUseCase::new(
            bots_dyn.clone(),
            runtimes_dyn.clone(),
            locks,
            self.ecs.clone(),
            self.ecs.clone(),
            clock.clone(),
            CLUSTER_ARN.to_string(),
            targets,
            CONTAINER_NAME.to_string(),
        ));
        let stop_bot_usecase = Arc::new(StopBotUseCase::new(
            bots_dyn.clone(),
            runtimes_dyn.clone(),
            self.ecs.clone(),
            clock.clone(),
            CLUSTER_ARN.to_string(),
        ));
        mcp::Deps {
            add_bot_usecase: Arc::new(AddBotUseCase::new(
                bots_dyn.clone(),
                self.api_keys.clone(),
                clock.clone(),
            )),
            list_bots_usecase: Arc::new(ListBotsUseCase::new(bots_dyn.clone())),
            delete_bot_usecase: Arc::new(DeleteBotUseCase::new(
                bots_dyn.clone(),
                self.api_keys.clone(),
            )),
            list_templates_usecase: Arc::new(ListTemplatesUseCase::new(self.templates.clone())),
            apply_template_usecase: Arc::new(ApplyTemplateUseCase::new(
                self.templates.clone(),
                bots_dyn.clone(),
                configs_dyn.clone(),
                switches,
                clock.clone(),
                engines.clone(),
            )),
            get_bot_config_usecase: Arc::new(GetBotConfigUseCase::new(configs_dyn.clone())),
            set_strategy_side_usecase: Arc::new(SetStrategySideUseCase::new(
                configs_dyn.clone(),
                clock.clone(),
            )),
            set_bot_runtime_usecase: Arc::new(SetBotRuntimeUseCase::new(
                bots_dyn.clone(),
                configs_dyn,
                engines,
                clock.clone(),
            )),
            get_bot_runtime_usecase: Arc::new(GetBotRuntimeUseCase::new(runtimes_dyn.clone())),
            get_task_image_usecase: Arc::new(GetTaskImageUseCase::new(
                self.ecs.clone(),
                CLUSTER_ARN.to_string(),
            )),
            start_bot_usecase: start_bot_usecase.clone(),
            stop_bot_usecase: stop_bot_usecase.clone(),
            restart_bot_usecase: Arc::new(RestartBotUseCase::new(
                bots_dyn,
                runtimes_dyn,
                stop_bot_usecase,
                start_bot_usecase,
                clock.clone(),
            )),
            get_template_usecase: Arc::new(GetTemplateUseCase::new(self.templates.clone())),
            fork_template_usecase: Arc::new(ForkTemplateUseCase::new(
                self.templates.clone(),
                clock.clone(),
            )),
            set_template_labels_usecase: Arc::new(SetTemplateLabelsUseCase::new(
                self.templates.clone(),
                clock.clone(),
                Some(self.template_audiences.clone()),
            )),
            set_template_parent_usecase: Arc::new(SetTemplateParentUseCase::new(
                self.templates.clone(),
                clock.clone(),
            )),
            promote_template_usecase: Arc::new(PromoteTemplateUseCase::new(
                self.templates.clone(),
                clock.clone(),
            )),
            get_bot_returns_usecase: Some(Arc::new(GetBotReturnsUseCase::new(self.curves.clone()))),
            get_paper_fills_usecase: Arc::new(GetPaperFillsUseCase::new(
                self.bots.clone(),
                self.paper_fills.clone(),
            )),
            list_identities_usecase: Arc::new(ListIdentitiesUseCase::new(identities.clone())),
            issue_bind_ticket_usecase: Arc::new(IssueTelegramBindTicketUseCase::new(
                tickets,
                clock.clone(),
            )),
            unbind_telegram_usecase: Arc::new(UnbindTelegramUseCase::new(identities)),
            bot_username: BOT_USERNAME.to_string(),
        }
    }
}

fn build_deps(
    bots: Arc<DynamoBotRepository>,
    configs: Arc<InMemoryBotConfigs>,
    api_keys: Arc<InMemoryApiKeys>,
    ecs: Arc<RecordingEcs>,
    templates: Arc<InMemoryTemplates>,
    clock: Arc<FixedClock>,
) -> Deps {
    let engines = engines();

    let bots_dyn: Arc<dyn domain::BotRepository> = bots.clone();
    let runtimes_dyn: Arc<dyn domain::BotRuntimeRepository> = bots.clone();
    let locks: Arc<dyn domain::StartLockRepository> = bots.clone();
    let switches: Arc<dyn domain::ConfigSwitchRepository> = bots.clone();
    let configs_dyn: Arc<dyn domain::botconfig::BotConfigRepository> = configs.clone();

    let targets: Arc<dyn LaunchTargetResolver> = Arc::new(EngineRoutedResolver::new(
        configs_dyn.clone(),
        engines.clone(),
    ));

    let link_tickets: Arc<dyn domain::identity::LinkTicketRepository> = bots.clone();
    let identities: Arc<dyn domain::IdentityRepository> = bots.clone();
    let users: Arc<dyn domain::UserRepository> = bots.clone();

    let start_bot_usecase = Arc::new(StartBotUseCase::new(
        bots_dyn.clone(),
        runtimes_dyn.clone(),
        locks,
        ecs.clone(),
        ecs.clone(),
        clock.clone(),
        CLUSTER_ARN.to_string(),
        targets,
        CONTAINER_NAME.to_string(),
    ));
    let stop_bot_usecase = Arc::new(StopBotUseCase::new(
        bots_dyn.clone(),
        runtimes_dyn.clone(),
        ecs,
        clock.clone(),
        CLUSTER_ARN.to_string(),
    ));
    Deps {
        resolve_sender_usecase: Arc::new(ResolveTelegramSenderUseCase::new(
            identities.clone(),
            users,
        )),
        bind_telegram_usecase: Arc::new(BindTelegramUseCase::new(
            link_tickets,
            identities.clone(),
            clock.clone(),
        )),
        unbind_telegram_usecase: Arc::new(UnbindTelegramUseCase::new(identities)),
        list_bots_usecase: Arc::new(ListBotsUseCase::new(bots_dyn.clone())),
        add_bot_usecase: Arc::new(AddBotUseCase::new(
            bots_dyn.clone(),
            api_keys.clone(),
            clock.clone(),
        )),
        delete_bot_usecase: Arc::new(DeleteBotUseCase::new(bots_dyn.clone(), api_keys)),
        list_templates_usecase: Arc::new(ListTemplatesUseCase::new(templates.clone())),
        apply_template_usecase: Arc::new(ApplyTemplateUseCase::new(
            templates,
            bots_dyn.clone(),
            configs_dyn.clone(),
            switches,
            clock.clone(),
            engines.clone(),
        )),
        get_bot_config_usecase: Arc::new(GetBotConfigUseCase::new(configs_dyn.clone())),
        update_bot_config_usecase: Arc::new(UpdateBotConfigUseCase::new(
            configs_dyn.clone(),
            clock.clone(),
        )),
        set_strategy_side_usecase: Arc::new(SetStrategySideUseCase::new(
            configs_dyn.clone(),
            clock.clone(),
        )),
        set_bot_runtime_usecase: Arc::new(SetBotRuntimeUseCase::new(
            bots_dyn.clone(),
            configs_dyn,
            engines,
            clock.clone(),
        )),
        set_bot_public_url_usecase: Arc::new(SetBotPublicUrlUseCase::new(
            bots_dyn.clone(),
            clock.clone(),
        )),
        get_bot_runtime_usecase: Arc::new(GetBotRuntimeUseCase::new(runtimes_dyn.clone())),
        start_bot_usecase: start_bot_usecase.clone(),
        stop_bot_usecase: stop_bot_usecase.clone(),
        restart_bot_usecase: Arc::new(RestartBotUseCase::new(
            bots_dyn,
            runtimes_dyn,
            stop_bot_usecase,
            start_bot_usecase,
            clock,
        )),
    }
}

/// The bot's own identity, which `filter_command` needs to strip an
/// `@username` suffix. The real dispatcher fetches this with `getMe`.
fn me_stub() -> Me {
    serde_json::from_value(serde_json::json!({
        "id": 7,
        "is_bot": true,
        "first_name": "pbtb",
        "username": "pbtb_test_bot",
        "can_join_groups": false,
        "can_read_all_group_messages": false,
        "supports_inline_queries": false,
        "has_main_web_app": false,
    }))
    .expect("valid Me json")
}
