//! The route bodies. Each one resolves the principal's scope, drives one use
//! case, and renders the outcome; the edge in `mod.rs` owns authentication,
//! routing and error rendering.

use std::collections::HashMap;
use std::str::FromStr;

use futures_util::stream::{self, StreamExt};
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{ApiError, ApiResult, Deps, READ, WRITE, require, respond};
use crate::domain::bot::Bot;
use crate::domain::configlineage::ForkKind;
use crate::domain::configtemplate::{Audience, TemplateTexts};
use crate::domain::engine::Runtime;
use crate::domain::error::DomainError;
use crate::domain::exchange::Exchange;
use crate::domain::identity::{LINK_TICKET_TTL, PROVIDER_TELEGRAM};
use crate::domain::kline::{KlineInterval, KlineQuery, MAX_KLINES};
use crate::domain::user::Role;
use crate::interface::describe;
use crate::interface::mcp::auth::Principal;
use crate::usecase::{
    AddOutcome, DeleteOutcome, ForkRequest, LiveBotRequest, LiveFillsOutcome, LiveTarget,
    PaperAccountOutcome, PaperFillsOutcome, PromoteOutcome, RestartOutcome, SetAudienceOutcome,
    SetLeaderUrlOutcome, SetRuntimeOutcome, SetShowcaseOutcome, StartOutcome, StopOutcome,
    TemplateLineage,
};

pub(super) struct Handlers<'a> {
    pub deps: &'a Deps,
    pub principal: &'a Principal,
}

#[derive(Deserialize)]
pub(super) struct AddBotBody {
    pub name: String,
    /// `bybit` (the default when absent) or `hyperliquid`. It decides what the
    /// two credentials are: a Bybit API key and secret, or a Hyperliquid
    /// account address and API wallet private key.
    #[serde(default)]
    pub exchange: Option<String>,
    pub api_key: String,
    pub secret_key: String,
    /// Replace the keys of an existing bot of the same name. Off by default so
    /// a re-add never silently rotates keys; the caller sees a 409 first.
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Deserialize)]
pub(super) struct GoLiveBody {
    /// An existing bot to put the strategy on, with the key it holds. Given
    /// instead of the three fields of a new bot.
    #[serde(default)]
    pub bot_id: Option<String>,
    /// The new live bot's name; the paper bot keeps its own.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub secret_key: Option<String>,
    /// Required on the self-built engine, refused on a passivbot config, which
    /// carries its own.
    #[serde(default)]
    pub leverage: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct ConfirmBody {
    /// Must equal the bot id in the path. A delete drops the config and the
    /// exchange keys, so the target is named twice rather than once.
    #[serde(default)]
    pub confirm: String,
}

#[derive(Deserialize)]
pub(super) struct SideBody {
    /// `long` or `short`.
    pub side: String,
    pub enabled: bool,
}

#[derive(Deserialize)]
pub(super) struct RuntimeBody {
    /// `py` for the Python passivbot image, `rs` for pb-runner.
    pub runtime: String,
}

#[derive(Deserialize)]
pub(super) struct TemplateBody {
    pub name: String,
}

#[derive(Deserialize)]
pub(super) struct ShowcaseBody {
    pub public: bool,
}

#[derive(Deserialize)]
pub(super) struct LeaderBody {
    /// The leader's page on the bot's exchange; `null` or absent clears it.
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct AudienceBody {
    /// `everyone` publishes the template, `operator` retires it.
    pub audience: String,
}

/// The texts of a template to write; one left out, or `null`, stays as it is.
/// A blank `label` or `notes` removes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LabelsBody {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_zh: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ForkBody {
    /// `variant`, an experiment, or `next`, the main line's next version.
    pub kind: ForkKind,
    /// A JSON Merge Patch (RFC 7386) of the parent's config.
    pub patch: Map<String, Value>,
    pub label: String,
    #[serde(default)]
    pub notes: Option<String>,
    /// The parent's titles when left out.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_zh: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ParentBody {
    /// The parent's id; `null` takes the record away. The key is required, so
    /// that an empty body does not take it away by omission.
    #[serde(deserialize_with = "Option::deserialize")]
    pub parent: Option<String>,
    /// Required with a parent.
    #[serde(default)]
    pub kind: Option<ForkKind>,
}

#[derive(Deserialize)]
pub(super) struct ConfirmAlertBody {
    /// The `id` of an alert `GET /alerts` lists.
    pub id: String,
}

/// How many bots a listing reads the state of at once.
const READS_AT_ONCE: usize = 8;

impl Handlers<'_> {
    fn user_id(&self) -> &str {
        &self.principal.user_id
    }

    fn vip_level(&self) -> u8 {
        self.principal.vip_level
    }

    fn role(&self) -> Role {
        self.principal.role
    }

    /// Record a write with everything an audit needs: who, what, which bot, and
    /// how it ended. Emitted after the call so the outcome is real, not intended.
    fn audit(&self, route: &str, bot_id: &str, outcome: &str) {
        tracing::info!(
            principal = %self.principal.user_id,
            route,
            bot_id,
            outcome,
            "api write"
        );
    }

    /// `audit` for a write whose target is a template rather than a bot.
    fn audit_template(&self, route: &str, template: &str, outcome: &str) {
        tracing::info!(
            principal = %self.principal.user_id,
            route,
            template,
            outcome,
            "api write"
        );
    }

    fn ok(value: Value) -> ApiResult {
        Ok(respond(StatusCode::OK, value))
    }

    // ---------------------------------------------------------------- account

    pub async fn me(&self) -> ApiResult {
        require(self.principal, READ)?;
        let identities = self
            .deps
            .mcp
            .list_identities_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("listing linked identities", e))?;
        let mut scopes: Vec<&String> = self.principal.scopes.iter().collect();
        scopes.sort();
        let telegram = identities
            .iter()
            .find(|(provider, _)| provider == PROVIDER_TELEGRAM)
            .map(|(_, subject)| subject.clone());
        Self::ok(json!({
            "user_id": self.user_id(),
            "vip_level": self.principal.vip_level,
            "role": self.principal.role.as_str(),
            "scopes": scopes,
            "telegram": telegram,
            "identities": identities
                .into_iter()
                .map(|(provider, subject)| json!({ "provider": provider, "subject": subject }))
                .collect::<Vec<_>>(),
        }))
    }

    /// A one-time token that binds whichever Telegram account opens it to the
    /// caller's account. Handed out as the bot's deep link when the bot's
    /// username is known, and as the bare `/start` payload otherwise.
    pub async fn bind_ticket(&self) -> ApiResult {
        require(self.principal, WRITE)?;
        let token = self
            .deps
            .mcp
            .issue_bind_ticket_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| {
                self.audit("bind_ticket", "-", "error");
                ApiError::from_domain("preparing the bind link", e)
            })?;
        self.audit("bind_ticket", "-", "issued");
        let username = self.deps.mcp.bot_username.trim().trim_start_matches('@');
        let url = (!username.is_empty()).then(|| format!("https://t.me/{username}?start={token}"));
        Self::ok(json!({
            "token": token,
            "url": url,
            "expires_in": LINK_TICKET_TTL,
        }))
    }

    /// Release the caller's Telegram id, so another can be bound.
    pub async fn unbind_telegram(&self) -> ApiResult {
        require(self.principal, WRITE)?;
        let released = self
            .deps
            .mcp
            .unbind_telegram_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| {
                self.audit("unbind_telegram", "-", "error");
                ApiError::from_domain("unbinding telegram", e)
            })?;
        self.audit("unbind_telegram", "-", "released");
        Self::ok(json!({ "released": released }))
    }

    // ---------------------------------------------------------------- bots

    pub async fn list_bots(&self) -> ApiResult {
        require(self.principal, READ)?;
        let bots = self
            .deps
            .mcp
            .list_bots_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("listing bots", e))?;

        let out: Vec<Value> = stream::iter(bots)
            .map(|bot| async move { describe::bot(&bot, self.phase_of(&bot.id).await) })
            .buffered(READS_AT_ONCE)
            .collect()
            .await;
        Self::ok(json!({ "bots": out }))
    }

    /// Everything the console's first screen shows, in one answer: each bot as
    /// the listing has it, with its config described and its return series.
    ///
    /// One request rather than two per bot, because concurrent requests to an
    /// idle Lambda each wait out a cold start of their own.
    pub async fn overview(&self) -> ApiResult {
        require(self.principal, READ)?;
        let bots = self
            .deps
            .mcp
            .list_bots_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("listing bots", e))?;

        let out: Vec<Value> = stream::iter(bots)
            .map(|bot| async move {
                let (phase, config, returns) = tokio::join!(
                    self.phase_of(&bot.id),
                    self.config_of(&bot),
                    self.returns_of(&bot.id),
                );
                let mut body = describe::bot(&bot, phase);
                body["config"] = json!(config);
                body["returns"] = json!(returns);
                body
            })
            .buffered(READS_AT_ONCE)
            .collect()
            .await;
        Self::ok(json!({ "bots": out }))
    }

    /// What each of the caller's bots holds and has made, for the list and a
    /// real bot's page to price in the browser. Apart from [`Self::overview`],
    /// so the list does not wait for it and can ask again without the curves.
    pub async fn accounts(&self) -> ApiResult {
        require(self.principal, READ)?;
        let accounts = self
            .deps
            .get_bot_accounts_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("reading the accounts", e))?;
        Self::ok(json!({
            "accounts": accounts.iter().map(describe::bot_account).collect::<Vec<_>>()
        }))
    }

    /// A contract's candles, for a console that cannot reach the exchange or
    /// whose reader picks the server. `end` and `limit` are optional.
    pub async fn klines(&self, query: Option<&str>) -> ApiResult {
        require(self.principal, READ)?;
        let params: HashMap<_, _> =
            form_urlencoded::parse(query.unwrap_or_default().as_bytes()).collect();
        let bad = |name: &str| ApiError::BadRequest(format!("invalid {name}"));
        let interval = params
            .get("interval")
            .and_then(|i| KlineInterval::parse(i))
            .ok_or_else(|| bad("interval"))?;
        let end_ms = params.get("end").map(|v| v.parse()).transpose();
        let limit = params.get("limit").map(|v| v.parse()).transpose();
        let query = KlineQuery {
            symbol: params
                .get("symbol")
                .ok_or_else(|| bad("symbol"))?
                .to_string(),
            interval,
            end_ms: end_ms.map_err(|_| bad("end"))?,
            limit: limit.map_err(|_| bad("limit"))?.unwrap_or(MAX_KLINES),
        };
        let klines = self
            .deps
            .get_klines_usecase
            .execute(query)
            .await
            .map_err(|e| ApiError::from_domain("reading the candles", e))?
            .ok_or(ApiError::NotFound)?;
        Self::ok(json!({
            "klines": klines
                .iter()
                .map(|k| json!([k.start_ms, k.open, k.high, k.low, k.close, k.volume, k.turnover]))
                .collect::<Vec<_>>(),
        }))
    }

    /// A contract's market figures now, for a console that cannot reach the
    /// exchange or whose reader picks the server.
    pub async fn ticker(&self, query: Option<&str>) -> ApiResult {
        require(self.principal, READ)?;
        let symbol = form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .find_map(|(k, v)| (k == "symbol").then_some(v))
            .ok_or_else(|| ApiError::BadRequest("invalid symbol".into()))?;
        let t = self
            .deps
            .get_ticker_usecase
            .execute(&symbol)
            .await
            .map_err(|e| ApiError::from_domain("reading the ticker", e))?
            .ok_or(ApiError::NotFound)?;
        Self::ok(json!({
            "last": t.last,
            "mark": t.mark,
            "index": t.index,
            "change_24h": t.change_24h,
            "high_24h": t.high_24h,
            "low_24h": t.low_24h,
            "volume_24h": t.volume_24h,
            "turnover_24h": t.turnover_24h,
            "spot_turnover_24h": t.spot_turnover_24h,
            "open_interest": t.open_interest,
            "open_interest_value": t.open_interest_value,
            "bid": t.bid,
            "ask": t.ask,
            "funding": t.funding.map(|f| json!({
                "rate": f.rate,
                "next_ms": f.next_ms,
                "interval_hours": f.interval_hours,
            })),
        }))
    }

    /// What the console keeps at the top of every page until it is confirmed.
    pub async fn alerts(&self) -> ApiResult {
        require(self.principal, READ)?;
        let alerts = self
            .deps
            .alerts_usecase
            .open(self.role(), self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("reading the alerts", e))?;
        Self::ok(json!({
            "alerts": alerts.iter().map(describe::alert).collect::<Vec<_>>()
        }))
    }

    pub async fn confirm_alert(&self, body: ConfirmAlertBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let confirmed = self
            .deps
            .alerts_usecase
            .confirm(self.role(), self.user_id(), &body.id)
            .await
            .map_err(|e| {
                self.audit("confirm_alert", "-", "error");
                ApiError::from_domain("confirming the alert", e)
            })?;
        if !confirmed {
            return Err(ApiError::NotFound);
        }
        self.audit("confirm_alert", "-", "confirmed");
        Self::ok(json!({ "status": "confirmed" }))
    }

    /// One bot the way telebot's State view shows it: identity, desired and
    /// observed state, and the config described rather than dumped.
    pub async fn get_bot(&self, bot_id: &str) -> ApiResult {
        require(self.principal, READ)?;
        let bot = self.find_bot(bot_id).await?;
        let runtime = self
            .deps
            .mcp
            .get_bot_runtime_usecase
            .execute(self.user_id(), bot_id)
            .await
            .map_err(|e| ApiError::from_domain("reading the bot's status", e))?;

        let config = self.config_of(&bot).await;

        // What the task runs is read for display only: an ECS fault leaves it
        // `null` rather than failing the page.
        let image = match runtime.as_ref() {
            Some(r) => self
                .deps
                .mcp
                .get_task_image_usecase
                .execute(r)
                .await
                .unwrap_or_else(|e| {
                    tracing::info!(bot_id, error = %e, "no task image for the bot detail view");
                    None
                }),
            None => None,
        };

        let mut body = describe::bot(&bot, runtime.as_ref().map(|r| r.phase.as_str().to_string()));
        body["task_id"] = json!(runtime.as_ref().and_then(|r| r.task_id.clone()));
        body["observed_at"] = json!(runtime.as_ref().map(|r| r.observed_at));
        body["restarts"] = json!(runtime.as_ref().map(|r| r.version));
        body["config"] = json!(config);
        body["image"] = json!(image.as_ref().map(describe::task_image));
        Self::ok(body)
    }

    /// Store a bot and its exchange keys. This and `go_live` are the only routes
    /// on any surface that accept a secret; the body is handed to the use case
    /// and nothing of it is logged or echoed.
    pub async fn add_bot(&self, body: AddBotBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let name = body.name.trim().to_string();
        let api_key = body.api_key.trim().to_string();
        let secret_key = body.secret_key.trim().to_string();
        if name.is_empty() || api_key.is_empty() || secret_key.is_empty() {
            return Err(ApiError::BadRequest(
                "name, api_key and secret_key are all required".into(),
            ));
        }
        let exchange = match body.exchange.as_deref() {
            None => Exchange::Bybit,
            Some(given) => Exchange::from_str(given).ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "exchange must be one of {}",
                    Exchange::ALL.map(|e| e.as_str()).join(", ")
                ))
            })?,
        };

        if body.overwrite {
            let bot = self
                .deps
                .add_bot_usecase
                .overwrite(self.user_id(), exchange, name, api_key, secret_key)
                .await
                .map_err(|e| {
                    self.audit("add_bot", "-", "error");
                    ApiError::from_domain("saving the bot", e)
                })?;
            self.audit("add_bot", &bot.id, "overwritten");
            return Self::ok(json!({ "status": "overwritten", "bot": describe::bot(&bot, None) }));
        }

        let outcome = self
            .deps
            .add_bot_usecase
            .execute(self.user_id(), exchange, name, api_key, secret_key)
            .await
            .map_err(|e| {
                self.audit("add_bot", "-", "error");
                ApiError::from_domain("saving the bot", e)
            })?;
        match outcome {
            AddOutcome::Added(bot) => {
                self.audit("add_bot", &bot.id, "added");
                Ok(respond(
                    StatusCode::CREATED,
                    json!({ "status": "added", "bot": describe::bot(&bot, None) }),
                ))
            }
            AddOutcome::AlreadyExists(existing) => {
                self.audit("add_bot", &existing.id, "already_exists");
                Err(ApiError::Conflict(json!({
                    "status": "already_exists",
                    "bot": describe::bot(&existing, None),
                })))
            }
        }
    }

    /// Put a paper bot's config on a new live bot or on an existing stopped one.
    /// The live bot is left off: starting it is a separate request.
    pub async fn go_live(&self, bot_id: &str, body: GoLiveBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let target = match (body.bot_id, body.name, body.api_key, body.secret_key) {
            (Some(bot_id), None, None, None) => LiveTarget::Existing { bot_id },
            (None, Some(name), Some(api_key), Some(secret_key)) => LiveTarget::New {
                name: name.trim().to_string(),
                api_key,
                secret_key,
            },
            _ => {
                return Err(ApiError::BadRequest(
                    "give either bot_id, or name, api_key and secret_key".into(),
                ));
            }
        };
        let outcome = self
            .deps
            .promote_paper_bot_usecase
            .execute(
                self.user_id(),
                bot_id,
                LiveBotRequest {
                    target,
                    leverage: body.leverage,
                },
            )
            .await
            .map_err(|e| {
                self.audit("go_live", bot_id, "error");
                ApiError::from_domain("moving the bot to a real account", e)
            })?;
        match outcome {
            PromoteOutcome::Created(bot) => {
                self.audit("go_live", bot_id, "created");
                Ok(respond(
                    StatusCode::CREATED,
                    json!({ "status": "created", "bot": describe::bot(&bot, None) }),
                ))
            }
            PromoteOutcome::Replaced(bot) => {
                self.audit("go_live", bot_id, "moved_to_existing");
                self.audit("go_live", &bot.id, "replaced");
                Self::ok(json!({ "status": "replaced", "bot": describe::bot(&bot, None) }))
            }
            PromoteOutcome::TargetNotStopped(bot) => {
                self.audit("go_live", &bot.id, "target_not_stopped");
                Err(ApiError::Conflict(json!({
                    "error": "target_not_stopped",
                    "message": format!("bot {:?} is not stopped; stop it first", bot.name),
                })))
            }
            PromoteOutcome::NameTaken(existing) => {
                self.audit("go_live", bot_id, "already_exists");
                Err(ApiError::Conflict(json!({
                    "status": "already_exists",
                    "bot": describe::bot(&existing, None),
                })))
            }
            PromoteOutcome::NotPaper => {
                self.audit("go_live", bot_id, "not_paper");
                Err(ApiError::Conflict(json!({
                    "error": "not_paper",
                    "message": "this bot already trades a real exchange account",
                })))
            }
            PromoteOutcome::NotFound => {
                self.audit("go_live", bot_id, "bot_not_found");
                Err(ApiError::NotFound)
            }
        }
    }

    /// Delete a bot, its config and its stored exchange keys. Not reversible.
    pub async fn delete_bot(&self, bot_id: &str, body: ConfirmBody) -> ApiResult {
        require(self.principal, WRITE)?;
        self.find_bot(bot_id).await?;
        let outcome = self
            .deps
            .mcp
            .delete_bot_usecase
            .execute(self.user_id(), bot_id, &body.confirm)
            .await
            .map_err(|e| {
                self.audit("delete_bot", bot_id, "error");
                ApiError::from_domain("deleting the bot", e)
            })?;
        match outcome {
            DeleteOutcome::ConfirmMismatch => Err(ApiError::BadRequest(format!(
                "confirm must equal the bot id ({bot_id:?}) to delete it"
            ))),
            DeleteOutcome::Deleted => {
                self.audit("delete_bot", bot_id, "deleted");
                Self::ok(json!({ "status": "deleted", "bot_id": bot_id }))
            }
        }
    }

    /// Turn a bot on. Idempotent by construction: the launch claims the
    /// exclusive DynamoDB lock, so a second call while a task is starting or
    /// running launches nothing and says so.
    pub async fn start_bot(&self, bot_id: &str) -> ApiResult {
        require(self.principal, WRITE)?;
        let outcome = self
            .deps
            .mcp
            .start_bot_usecase
            .execute(self.user_id(), self.vip_level(), bot_id)
            .await
            .map_err(|e| {
                self.audit("start_bot", bot_id, "error");
                ApiError::from_domain("starting the bot", e)
            })?;
        let (status, body) = match &outcome {
            StartOutcome::Started { task_id } => (
                StatusCode::OK,
                json!({ "status": "started", "task_id": task_id }),
            ),
            StartOutcome::AlreadyRunning => {
                (StatusCode::OK, json!({ "status": "already_running" }))
            }
            StartOutcome::AlreadyStarting => {
                (StatusCode::OK, json!({ "status": "already_starting" }))
            }
            StartOutcome::Stopping => (
                StatusCode::CONFLICT,
                json!({ "status": "stopping", "retry": true }),
            ),
            StartOutcome::BotNotFound => {
                self.audit("start_bot", bot_id, "bot_not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit(
            "start_bot",
            bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Ok(respond(status, body))
    }

    /// Turn a bot off: clear the intent and stop its task.
    pub async fn stop_bot(&self, bot_id: &str) -> ApiResult {
        require(self.principal, WRITE)?;
        let outcome = self
            .deps
            .mcp
            .stop_bot_usecase
            .execute(self.user_id(), bot_id)
            .await
            .map_err(|e| {
                self.audit("stop_bot", bot_id, "error");
                ApiError::from_domain("stopping the bot", e)
            })?;
        let (status, body) = match &outcome {
            StopOutcome::Stopped { task_id } => (
                StatusCode::OK,
                json!({ "status": "stopped", "task_id": task_id }),
            ),
            StopOutcome::NotRunning => (StatusCode::OK, json!({ "status": "not_running" })),
            StopOutcome::AlreadyStopping => {
                (StatusCode::OK, json!({ "status": "already_stopping" }))
            }
            StopOutcome::StartInProgress => (
                StatusCode::CONFLICT,
                json!({ "status": "start_in_progress", "retry": true }),
            ),
            StopOutcome::BotNotFound => {
                self.audit("stop_bot", bot_id, "bot_not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit(
            "stop_bot",
            bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Ok(respond(status, body))
    }

    /// Restart a bot with its current config: the task stops and the reconcile
    /// Lambda launches the replacement once it is gone; desired state stays on.
    pub async fn restart_bot(&self, bot_id: &str) -> ApiResult {
        require(self.principal, WRITE)?;
        let outcome = self
            .deps
            .mcp
            .restart_bot_usecase
            .execute(self.user_id(), self.vip_level(), bot_id)
            .await
            .map_err(|e| {
                self.audit("restart_bot", bot_id, "error");
                ApiError::from_domain("restarting the bot", e)
            })?;
        let (status, body) = match &outcome {
            RestartOutcome::Restarting { task_id } => (
                StatusCode::OK,
                json!({ "status": "restarting", "task_id": task_id }),
            ),
            RestartOutcome::Started { task_id } => (
                StatusCode::OK,
                json!({ "status": "started", "task_id": task_id }),
            ),
            RestartOutcome::StartInProgress => (
                StatusCode::CONFLICT,
                json!({ "status": "start_in_progress", "retry": true }),
            ),
            RestartOutcome::Stopping => (
                StatusCode::CONFLICT,
                json!({ "status": "stopping", "retry": true }),
            ),
            RestartOutcome::BotNotFound => {
                self.audit("restart_bot", bot_id, "bot_not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit(
            "restart_bot",
            bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Ok(respond(status, body))
    }

    /// Enable or disable one side of the strategy. Applies on the next start or
    /// restart.
    pub async fn set_side(&self, bot_id: &str, body: SideBody) -> ApiResult {
        require(self.principal, WRITE)?;
        if body.side != "long" && body.side != "short" {
            return Err(ApiError::BadRequest(
                "side must be `long` or `short`".into(),
            ));
        }
        self.find_bot(bot_id).await?;
        self.deps
            .mcp
            .set_strategy_side_usecase
            .execute(self.user_id(), bot_id, &body.side, body.enabled)
            .await
            .map_err(|e| {
                self.audit("set_strategy_side", bot_id, "error");
                ApiError::from_domain("setting the strategy side", e)
            })?;
        self.audit("set_strategy_side", bot_id, "updated");
        Self::ok(json!({ "status": "updated", "side": body.side, "enabled": body.enabled }))
    }

    /// Choose which image the bot launches on within its engine line. Takes
    /// effect on the next start or restart; a running task keeps the binary it
    /// started with.
    pub async fn set_runtime(&self, bot_id: &str, body: RuntimeBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let runtime =
            Runtime::from_str(&body.runtime).map_err(|e| ApiError::BadRequest(e.to_string()))?;
        let outcome = self
            .deps
            .mcp
            .set_bot_runtime_usecase
            .execute(self.user_id(), bot_id, runtime)
            .await
            .map_err(|e| {
                self.audit("set_bot_runtime", bot_id, "error");
                ApiError::from_domain("setting the bot runtime", e)
            })?;
        let body = match outcome {
            SetRuntimeOutcome::Updated { previous, runtime } => json!({
                "status": "updated",
                "previous": previous.as_str(),
                "runtime": runtime.as_str(),
            }),
            SetRuntimeOutcome::Unchanged { runtime } => {
                json!({ "status": "unchanged", "runtime": runtime.as_str() })
            }
            SetRuntimeOutcome::BotNotFound => {
                self.audit("set_bot_runtime", bot_id, "bot_not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit(
            "set_bot_runtime",
            bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Switch a bot to a configuration template. Applies on its next start or
    /// restart.
    pub async fn apply_template(&self, bot_id: &str, body: TemplateBody) -> ApiResult {
        require(self.principal, WRITE)?;
        self.find_bot(bot_id).await?;
        self.deps
            .mcp
            .apply_template_usecase
            .execute(
                self.user_id(),
                self.vip_level(),
                self.role(),
                bot_id,
                &body.name,
            )
            .await
            .map_err(|e| {
                self.audit("apply_template", bot_id, "error");
                ApiError::from_domain("applying the template", e)
            })?;
        self.audit("apply_template", bot_id, "applied");
        Self::ok(json!({ "status": "applied", "template_name": body.name }))
    }

    /// The bot's return series as the collector wrote it (docs/web-api.md
    /// lists what it holds). Read under the caller's own tenant, so it is theirs or it is not found.
    pub async fn bot_returns(&self, bot_id: &str) -> ApiResult {
        require(self.principal, READ)?;
        self.find_bot(bot_id).await?;
        let Some(returns) = &self.deps.mcp.get_bot_returns_usecase else {
            return Err(ApiError::NotAvailable);
        };
        let series = returns
            .execute(self.user_id(), bot_id)
            .await
            .map_err(|e| ApiError::from_domain("reading the return curve", e))?
            .ok_or(ApiError::NotFound)?;
        Self::ok(series)
    }

    /// The exchange trades of a bot on a real key, oldest first, as the
    /// collector last read them. A paper bot answers 409 `paper`: its trades
    /// reach no exchange.
    pub async fn live_fills(&self, bot_id: &str) -> ApiResult {
        require(self.principal, READ)?;
        let Some(live) = &self.deps.get_live_fills_usecase else {
            return Err(ApiError::NotAvailable);
        };
        let outcome = live
            .execute(self.user_id(), bot_id, describe::API_PAPER_FILLS)
            .await
            .map_err(|e| ApiError::from_domain("reading the live trades", e))?;
        match outcome {
            LiveFillsOutcome::NotFound => Err(ApiError::NotFound),
            LiveFillsOutcome::Paper => Err(ApiError::Conflict(json!({
                "error": "paper",
                "message": "this bot trades a simulated account; its trades reach no exchange",
            }))),
            LiveFillsOutcome::History(history, start) => {
                Self::ok(describe::live_fills(bot_id, history.as_ref(), start))
            }
        }
    }

    /// A paper bot's simulated trades, oldest first. They reach no exchange,
    /// so this is the only place they can be read. A bot on a real key
    /// answers 409 `not_paper`: its trades are on its exchange account.
    pub async fn paper_fills(&self, bot_id: &str) -> ApiResult {
        require(self.principal, READ)?;
        let outcome = self
            .deps
            .mcp
            .get_paper_fills_usecase
            .execute(self.user_id(), bot_id)
            .await
            .map_err(|e| ApiError::from_domain("reading the paper fills", e))?;
        match outcome {
            PaperFillsOutcome::NotFound => Err(ApiError::NotFound),
            PaperFillsOutcome::NotPaper => Err(ApiError::Conflict(json!({
                "error": "not_paper",
                "message": "this bot trades a real exchange account; its trades are on the exchange",
            }))),
            PaperFillsOutcome::Fills(fills) => Self::ok(describe::paper_fills(
                bot_id,
                &fills,
                describe::API_PAPER_FILLS,
            )),
        }
    }

    /// A paper bot's simulated balance, open positions and waiting orders.
    /// The page prices the positions itself: the runtimes save no market price. A bot on a real key
    /// answers 409 `not_paper`.
    pub async fn paper_account(&self, bot_id: &str) -> ApiResult {
        require(self.principal, READ)?;
        let outcome = self
            .deps
            .mcp
            .get_paper_fills_usecase
            .account(self.user_id(), bot_id)
            .await
            .map_err(|e| ApiError::from_domain("reading the paper account", e))?;
        match outcome {
            PaperAccountOutcome::NotFound => Err(ApiError::NotFound),
            PaperAccountOutcome::NotPaper => Err(ApiError::Conflict(json!({
                "error": "not_paper",
                "message": "this bot trades a real exchange account; its positions are on the exchange",
            }))),
            PaperAccountOutcome::Account(account) => {
                Self::ok(describe::paper_account(bot_id, account.as_ref()))
            }
        }
    }

    // ---------------------------------------------------------------- showcase

    /// The caller's own bots as candidates for the public showcase page, each
    /// with its link and whether it is shown. The operator's account alone.
    pub async fn showcase(&self) -> ApiResult {
        require(self.principal, READ)?;
        let bots = self
            .deps
            .showcase_usecase
            .candidates(self.role(), self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("listing the showcase candidates", e))?;
        Self::ok(
            json!({ "bots": bots.iter().map(describe::showcase_candidate).collect::<Vec<_>>() }),
        )
    }

    /// Show one of the operator's bots on the showcase page or hide it, and
    /// bring its public artifact in line. The link stays either way.
    /// `published` says whether the artifact is on the public prefix now.
    pub async fn set_showcase(&self, bot_id: &str, body: ShowcaseBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let outcome = self
            .deps
            .showcase_usecase
            .set(self.role(), self.user_id(), bot_id, body.public)
            .await
            .map_err(|e| {
                self.audit("set_showcase", bot_id, "error");
                ApiError::from_domain("setting the showcase", e)
            })?;
        let body = match outcome {
            SetShowcaseOutcome::Updated { shown, published } => {
                json!({ "status": "updated", "public": shown, "published": published })
            }
            SetShowcaseOutcome::Unchanged { shown, published } => {
                json!({ "status": "unchanged", "public": shown, "published": published })
            }
            SetShowcaseOutcome::BotNotFound => {
                self.audit("set_showcase", bot_id, "bot_not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit(
            "set_showcase",
            bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Record the page of the leader a paper bot replicates, or clear it.
    pub async fn set_leader(&self, bot_id: &str, body: LeaderBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let outcome = self
            .deps
            .set_bot_leader_url_usecase
            .execute(self.user_id(), bot_id, body.url)
            .await
            .map_err(|e| {
                self.audit("set_leader", bot_id, "error");
                ApiError::from_domain("setting the leader's page", e)
            })?;
        let (status, answer) = match outcome {
            SetLeaderUrlOutcome::Updated => ("updated", Self::ok(json!({ "status": "updated" }))),
            SetLeaderUrlOutcome::Unchanged => {
                ("unchanged", Self::ok(json!({ "status": "unchanged" })))
            }
            SetLeaderUrlOutcome::NotPaper => (
                "not_paper",
                Err(ApiError::Conflict(json!({
                    "error": "not_paper",
                    "message": "only a paper bot carries the page of the leader it replicates",
                }))),
            ),
            SetLeaderUrlOutcome::BotNotFound => ("bot_not_found", Err(ApiError::NotFound)),
        };
        self.audit("set_leader", bot_id, status);
        answer
    }

    // ---------------------------------------------------------------- templates

    /// Every template with the level it asks for. Nothing is hidden by level:
    /// what a higher level unlocks is part of the catalogue. A template
    /// addressed to the operator is listed to the operator's account only, and
    /// `internal` is on that account's answer alone.
    pub async fn list_templates(&self) -> ApiResult {
        require(self.principal, READ)?;
        let templates = self
            .deps
            .mcp
            .list_templates_usecase
            .execute(self.role())
            .await
            .map_err(|e| ApiError::from_domain("listing templates", e))?;
        Self::ok(
            json!({ "templates": templates.iter().map(|t| describe::listing(t, true)).collect::<Vec<_>>() }),
        )
    }

    /// A template described, never dumped: the parameters are what make the
    /// strategy worth running, and a caller who can read them can run them
    /// anywhere.
    pub async fn get_template(&self, name: &str) -> ApiResult {
        require(self.principal, READ)?;
        let preview = self
            .deps
            .mcp
            .get_template_usecase
            .execute(self.role(), name)
            .await
            .map_err(|e| ApiError::from_domain("reading the template", e))?
            .ok_or(ApiError::NotFound)?;
        Self::ok(describe::template(&preview))
    }

    /// Publish a template to everyone or retire it to the operator's account.
    /// The public catalogue follows within its cache's half a minute: the use
    /// case republishes the overlay the public pages read.
    pub async fn set_template_audience(&self, name: &str, body: AudienceBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let audience = Audience::from_str(&body.audience).map_err(|()| {
            ApiError::BadRequest("audience must be `everyone` or `operator`".into())
        })?;
        let outcome = self
            .deps
            .set_template_audience_usecase
            .execute(self.role(), name, audience.is_operator())
            .await
            .map_err(|e| {
                self.audit_template("set_template_audience", name, "error");
                ApiError::from_domain("setting the template's audience", e)
            })?;
        let body = match outcome {
            SetAudienceOutcome::Updated { operator_only } => {
                json!({ "status": "updated", "audience": Audience::of(operator_only).as_str() })
            }
            SetAudienceOutcome::Unchanged { operator_only } => {
                json!({ "status": "unchanged", "audience": Audience::of(operator_only).as_str() })
            }
            SetAudienceOutcome::NotFound => {
                self.audit_template("set_template_audience", name, "not_found");
                return Err(ApiError::NotFound);
            }
        };
        self.audit_template(
            "set_template_audience",
            name,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Make a new template from this one and a change to it, for the operator's
    /// account alone until it is published.
    pub async fn fork_template(&self, name: &str, body: ForkBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let request = ForkRequest {
            kind: body.kind,
            patch: body.patch,
            texts: TemplateTexts {
                label: Some(body.label),
                notes: body.notes,
                title: body.title,
                title_zh: body.title_zh,
            },
        };
        let usecase = &self.deps.mcp.fork_template_usecase;
        let outcome = usecase.execute(self.role(), name, &request).await;
        let made = self.template_written("fork_template", "forking the template", name, outcome)?;
        Ok(respond(StatusCode::CREATED, describe::lineage(&made, true)))
    }

    /// Rewrite what a template is called; its strategy is written back as read.
    pub async fn set_template_labels(&self, name: &str, body: LabelsBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let texts = TemplateTexts {
            label: body.label,
            notes: body.notes,
            title: body.title,
            title_zh: body.title_zh,
        };
        let usecase = &self.deps.mcp.set_template_labels_usecase;
        let outcome = usecase.execute(self.role(), name, &texts).await;
        let now =
            self.template_written("set_template_labels", "naming the template", name, outcome)?;
        Self::ok(describe::texts(&now))
    }

    /// Record which template this one was made from, or take the record away.
    pub async fn set_template_parent(&self, name: &str, body: ParentBody) -> ApiResult {
        require(self.principal, WRITE)?;
        let parent = match (&body.parent, body.kind) {
            (None, _) => None,
            (Some(parent), Some(kind)) => Some((parent.as_str(), kind)),
            (Some(_), None) => {
                return Err(ApiError::BadRequest(
                    "kind must be `variant` or `next`".into(),
                ));
            }
        };
        let usecase = &self.deps.mcp.set_template_parent_usecase;
        let outcome = usecase.execute(self.role(), name, parent).await;
        let now = self.template_written(
            "set_template_parent",
            "setting the template's parent",
            name,
            outcome,
        )?;
        Self::ok(describe::lineage(&now, true))
    }

    /// Take an experiment's change into the main line. Answers with the
    /// template that is the main line's last version now. No bot moves.
    pub async fn promote_template(&self, name: &str) -> ApiResult {
        require(self.principal, WRITE)?;
        let usecase = &self.deps.mcp.promote_template_usecase;
        let outcome = usecase.execute(self.role(), name).await;
        let now: TemplateLineage =
            self.template_written("promote_template", "promoting the template", name, outcome)?;
        Self::ok(describe::lineage(&now, true))
    }

    /// Audit a write to a template and unwrap what it answers with: a 404 for
    /// a name the catalogue does not have.
    fn template_written<T>(
        &self,
        route: &str,
        action: &str,
        name: &str,
        outcome: Result<Option<T>, DomainError>,
    ) -> Result<T, ApiError> {
        let status = match &outcome {
            Ok(Some(_)) => "written",
            Ok(None) => "not_found",
            Err(_) => "error",
        };
        self.audit_template(route, name, status);
        outcome
            .map_err(|e| ApiError::from_domain(action, e))?
            .ok_or(ApiError::NotFound)
    }

    // ---------------------------------------------------------------- backtests

    /// The backtests the public site does not carry, one row per template
    /// without its curve, of the templates this account is listed.
    pub async fn list_backtests(&self) -> ApiResult {
        require(self.principal, READ)?;
        let rows = self
            .deps
            .get_template_backtests_usecase
            .list(self.role())
            .await
            .map_err(|e| ApiError::from_domain("listing the backtests", e))?;
        Self::ok(json!({ "backtests": rows }))
    }

    /// One of them with its curve. An operator-only template answers a member
    /// as one without a backtest does.
    pub async fn get_backtest(&self, template: &str) -> ApiResult {
        require(self.principal, READ)?;
        let backtest = self
            .deps
            .get_template_backtests_usecase
            .get(self.role(), template)
            .await
            .map_err(|e| ApiError::from_domain("reading the backtest", e))?
            .ok_or(ApiError::NotFound)?;
        Self::ok(backtest)
    }

    // ---------------------------------------------------------------- helpers

    /// The caller's bot by id, or `NotFound`. Looked up within the tenant, so a
    /// bot that exists elsewhere answers exactly like one that does not exist.
    async fn find_bot(&self, bot_id: &str) -> Result<Bot, ApiError> {
        self.deps
            .mcp
            .list_bots_usecase
            .execute(self.user_id())
            .await
            .map_err(|e| ApiError::from_domain("reading the bot", e))?
            .into_iter()
            .find(|b| b.id == bot_id)
            .ok_or(ApiError::NotFound)
    }

    /// A bot's config described, or `None` where there is none to show: the bot
    /// has no config yet, the state the add flow leaves it in, or the read
    /// failed. Either is logged and costs the bot its config, not the response.
    /// The operator's own bots carry their `rules` too, which are strategy
    /// parameters, and the `fingerprint` to hold against their template's.
    /// Neither reaches another account.
    async fn config_of(&self, bot: &Bot) -> Option<Value> {
        let bot_id = bot.id.as_str();
        match self
            .deps
            .mcp
            .get_bot_config_usecase
            .execute(self.user_id(), bot_id)
            .await
        {
            Ok(config) => {
                let mut described = describe::config(&config, bot.paper_balance());
                if self.role().is_operator() {
                    described["rules"] = json!(config.spike_strategy().map(describe::spike_rules));
                    described["fingerprint"] = json!(config.fingerprint());
                }
                Some(described)
            }
            Err(e) => {
                tracing::info!(bot_id, error = %e, "no config to describe for the bot");
                None
            }
        }
    }

    /// A bot's return series for a listing: `None` where no chart store is
    /// configured, where the collector has written none, and where the read
    /// failed, which costs that bot its curve and not the page.
    async fn returns_of(&self, bot_id: &str) -> Option<Value> {
        let returns = self.deps.mcp.get_bot_returns_usecase.as_ref()?;
        returns
            .execute(self.user_id(), bot_id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(bot_id, error = %e, "return curve read failed for the overview");
                None
            })
    }

    /// A runtime-read failure degrades that bot's phase to `null` rather than
    /// failing a whole listing, and is recorded either way.
    async fn phase_of(&self, bot_id: &str) -> Option<String> {
        match self
            .deps
            .mcp
            .get_bot_runtime_usecase
            .execute(self.user_id(), bot_id)
            .await
        {
            Ok(runtime) => runtime.map(|r| r.phase.as_str().to_string()),
            Err(e) => {
                tracing::warn!(bot_id, error = %e, "runtime read failed for the bot list");
                None
            }
        }
    }
}
