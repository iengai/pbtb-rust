use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::ServerHandler;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::{tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::Deps;
use super::auth::{Authenticator, Principal, SCOPE_CONFIG_READ, SCOPE_READ, SCOPE_WRITE};
use crate::domain::bot::Bot;
use crate::domain::configlineage::ForkKind;
use crate::domain::configtemplate::TemplateTexts;
use crate::domain::engine::Runtime;
use crate::domain::error::DomainError;
use crate::domain::identity::{LINK_TICKET_TTL, PROVIDER_TELEGRAM};
use crate::interface::describe;
use crate::interface::redaction::redact;
use crate::usecase::{
    AddOutcome, DeleteOutcome, ForkRequest, PaperAccountOutcome, PaperFillsOutcome, RestartOutcome,
    SetRuntimeOutcome, StartOutcome, StopOutcome,
};
use std::str::FromStr;

/// Identifies one bot. No tool takes a `user_id`: the tenant comes from the
/// authenticated principal, so a caller can only ever name a bot within their
/// own tenant.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BotRef {
    /// The bot's id, as returned by `list_bots`.
    pub bot_id: String,
}

/// Identifies one configuration template.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TemplateRef {
    /// A template name from `list_templates`.
    pub template_name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApplyTemplateArgs {
    pub bot_id: String,
    /// A template name from `list_templates`.
    pub template_name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StrategySideArgs {
    pub bot_id: String,
    /// `long` or `short`.
    pub side: String,
    pub enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RuntimeArgs {
    pub bot_id: String,
    /// `py` for the Python passivbot image, `rs` for pb-runner.
    pub runtime: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AddPaperBotArgs {
    /// The new bot's name, which becomes its id.
    pub name: String,
    /// The simulated account's starting balance in USDT.
    pub starting_balance_usdt: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteArgs {
    pub bot_id: String,
    /// Must equal `bot_id`. Deleting a bot drops its config and its exchange
    /// keys, so the caller has to name the target twice rather than delete on a
    /// single mistaken argument.
    pub confirm: String,
}

/// How a template stands to the one it is made from.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindArg {
    /// An experiment that changes one variable of its parent.
    Variant,
    /// The next version of the main line.
    Next,
}

impl From<KindArg> for ForkKind {
    fn from(kind: KindArg) -> Self {
        match kind {
            KindArg::Variant => Self::Variant,
            KindArg::Next => Self::Next,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForkTemplateArgs {
    /// The template to fork, a name from `list_templates`.
    pub template_name: String,
    pub kind: KindArg,
    /// A JSON Merge Patch (RFC 7386) of the parent's config: only the keys that
    /// change, nested as in the config; `null` removes a key, an array is
    /// replaced whole. It may not write `pbtb`, `lab` or the live user.
    pub patch: Map<String, Value>,
    /// The operator's own name for the new template.
    pub label: String,
    /// The operator's notes: why the experiment is run.
    #[serde(default)]
    pub notes: Option<String>,
    /// The public titles, the parent's when left out. They name no filter and
    /// no threshold.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_zh: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateLabelsArgs {
    /// A template name from `list_templates`.
    pub template_name: String,
    /// The operator's own name for it. Any text left out stays as it is; a
    /// blank `label` or `notes` removes it.
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    /// The public titles. They name no filter and no threshold.
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_zh: Option<String>,
}

/// The template a template was made from.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParentArg {
    /// A template name from `list_templates`.
    pub template_name: String,
    pub kind: KindArg,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateParentArgs {
    /// A template name from `list_templates`.
    pub template_name: String,
    /// `null` takes the record of a parent away.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(required)]
    pub parent: Option<ParentArg>,
}

/// What a client is told the server is for, ahead of any tool call. It names the
/// two boundaries a caller would otherwise discover by hitting them: there is no
/// way to reach another tenant, and keys are not entered here.
const INSTRUCTIONS: &str = concat!(
    "Manage passivbot trading bots. Every tool acts on the authenticated caller's own ",
    "bots; there is no way to name another tenant. Exchange API keys are never accepted ",
    "or returned here - add a real bot and enter its keys in the Telegram bot or the web ",
    "console; a paper bot, which has no keys, can be added here. Config changes apply on ",
    "a bot's next start or restart.",
);

#[derive(Clone)]
pub struct BotTools {
    deps: Deps,
    auth: Arc<dyn Authenticator>,
}

impl BotTools {
    pub fn new(deps: Deps, auth: Arc<dyn Authenticator>) -> Self {
        Self { deps, auth }
    }

    /// The caller, once their scope is known to cover this call.
    fn principal(&self, scope: &str) -> Result<Principal, McpError> {
        let Some(principal) = self.auth.authenticate() else {
            return Err(McpError::invalid_request(
                "not authenticated: this server serves no anonymous caller",
                None,
            ));
        };
        if !principal.has(scope) {
            return Err(McpError::invalid_request(
                format!("this token does not carry the {scope} scope"),
                None,
            ));
        }
        Ok(principal)
    }

    /// Record a write with everything an audit needs: who, what, which bot, and
    /// how it ended. Emitted after the call so the outcome is real, not intended.
    fn audit(principal: &Principal, tool: &str, bot_id: &str, outcome: &str) {
        tracing::info!(
            principal = %principal.user_id,
            tool,
            bot_id,
            outcome,
            "mcp write"
        );
    }

    fn ok(value: serde_json::Value) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![ContentBlock::text(
            value.to_string(),
        )]))
    }

    /// Audit a write to a template and unwrap what it answers with.
    fn template_written<T>(
        principal: &Principal,
        tool: &str,
        action: &str,
        template: &str,
        outcome: Result<Option<T>, DomainError>,
    ) -> Result<T, McpError> {
        let status = match &outcome {
            Ok(Some(_)) => "written",
            Ok(None) => "not_found",
            Err(_) => "error",
        };
        tracing::info!(
            principal = %principal.user_id,
            tool,
            template,
            outcome = status,
            "mcp write"
        );
        outcome
            .map_err(|e| failed(action, e))?
            .ok_or_else(|| no_template(template))
    }

    /// The caller's bot by id. Looked up within the tenant, so a bot that
    /// exists under another one answers exactly like a bot that does not exist.
    async fn find_bot(&self, user_id: &str, bot_id: &str) -> Result<Bot, McpError> {
        self.deps
            .list_bots_usecase
            .execute(user_id)
            .await
            .map_err(|e| failed("reading the bot", e))?
            .into_iter()
            .find(|b| b.id == bot_id)
            .ok_or_else(|| McpError::resource_not_found(format!("no bot {bot_id:?}"), None))
    }
}

/// A use-case fault as a tool error, redacted the same way a chat reply is: the
/// consequence and a correlation id, never the cause. A tool result is read by a
/// model and kept in a transcript, so leaking an internal chain here is worse
/// than in a chat, not better.
fn failed(action: &str, err: DomainError) -> McpError {
    McpError::internal_error(redact(action, &err), None)
}

fn no_template(name: &str) -> McpError {
    McpError::resource_not_found(format!("no template {name:?}"), None)
}

#[tool_router(vis = "pub")]
impl BotTools {
    /// List the caller's bots with their observed runtime phase.
    #[tool(annotations(read_only_hint = true))]
    pub async fn list_bots(&self) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let bots = self
            .deps
            .list_bots_usecase
            .execute(&principal.user_id)
            .await
            .map_err(|e| failed("listing bots", e))?;

        let mut out = Vec::with_capacity(bots.len());
        for bot in bots {
            // A runtime-read failure degrades that bot's phase to null rather
            // than failing the whole listing, and is recorded either way.
            let phase = match self
                .deps
                .get_bot_runtime_usecase
                .execute(&principal.user_id, &bot.id)
                .await
            {
                Ok(runtime) => runtime.map(|r| r.phase.as_str().to_string()),
                Err(e) => {
                    tracing::warn!(bot_id = %bot.id, error = %e, "runtime read failed for list_bots");
                    None
                }
            };
            // No api_key or secret_key: they are never part of a tool result.
            out.push(json!({
                "bot_id": bot.id,
                "name": bot.name,
                "exchange": bot.exchange.as_str(),
                "enabled": bot.enabled,
                "runtime": bot.runtime.as_str(),
                "paper": bot.is_paper(),
                "leader_url": bot.leader_url,
                "phase": phase,
            }));
        }
        Self::ok(json!({ "bots": out }))
    }

    /// Who this token is: the account it resolves to, the level and scopes it
    /// carries, and the identities linked to it.
    #[tool(annotations(read_only_hint = true))]
    pub async fn whoami(&self) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let identities = self
            .deps
            .list_identities_usecase
            .execute(&principal.user_id)
            .await
            .map_err(|e| failed("listing linked identities", e))?;
        let mut scopes: Vec<&String> = principal.scopes.iter().collect();
        scopes.sort();
        let telegram = identities
            .iter()
            .find(|(provider, _)| provider == PROVIDER_TELEGRAM)
            .map(|(_, subject)| subject.clone());
        Self::ok(json!({
            "user_id": principal.user_id,
            "vip_level": principal.vip_level,
            "role": principal.role.as_str(),
            "scopes": scopes,
            "telegram": telegram,
            "identities": identities
                .into_iter()
                .map(|(provider, subject)| json!({ "provider": provider, "subject": subject }))
                .collect::<Vec<_>>(),
        }))
    }

    /// One bot in full: identity, desired and observed state, and its config
    /// described — sides, coins, risk, the strategy it runs. The parameters
    /// themselves are `get_bot_config`'s, not this tool's.
    #[tool(annotations(read_only_hint = true))]
    pub async fn describe_bot(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let bot = self.find_bot(&principal.user_id, &args.bot_id).await?;
        let runtime = self
            .deps
            .get_bot_runtime_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the bot's status", e))?;

        // A bot with no config yet is a normal state — the one the add flow
        // leaves a bot in — so it renders as `null`, not as a fault.
        let config = match self
            .deps
            .get_bot_config_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
        {
            Ok(config) => Some(describe::config(&config, bot.paper_balance())),
            Err(e) => {
                tracing::info!(bot_id = %args.bot_id, error = %e, "no config to describe");
                None
            }
        };

        let mut body = describe::bot(&bot, runtime.as_ref().map(|r| r.phase.as_str().to_string()));
        body["task_id"] = json!(runtime.as_ref().and_then(|r| r.task_id.clone()));
        body["observed_at"] = json!(runtime.as_ref().map(|r| r.observed_at));
        body["restarts"] = json!(runtime.as_ref().map(|r| r.version));
        body["config"] = json!(config);
        Self::ok(body)
    }

    /// The bot's return series as the collector wrote it: a normalized
    /// index and cumulative return, the realized PnL, the net money paid in and,
    /// on a real Bybit bot, the open PnL at each day's close.
    #[tool(annotations(read_only_hint = true))]
    pub async fn get_bot_returns(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        self.find_bot(&principal.user_id, &args.bot_id).await?;
        let Some(returns) = &self.deps.get_bot_returns_usecase else {
            return Err(McpError::internal_error(
                "this deployment collects no return series: it has no chart bucket configured",
                None,
            ));
        };
        let series = returns
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the return curve", e))?
            .ok_or_else(|| {
                McpError::resource_not_found(
                    format!("no series has been collected for {:?} yet", args.bot_id),
                    None,
                )
            })?;
        Self::ok(series)
    }

    /// A paper bot's simulated trades (time, coin, side, qty, price, fee,
    /// PnL, order type) and funding settlements (reason `funding`, `pnl` what
    /// was received), the newest 1000 oldest first, with totals over all.
    /// `total` counts both, `trades` only the trades. Paper trades reach no
    /// exchange, so this is the only record of them. Refused for a bot on a
    /// real key, whose trades are on its exchange account.
    #[tool(annotations(read_only_hint = true))]
    pub async fn get_paper_fills(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let outcome = self
            .deps
            .get_paper_fills_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the paper fills", e))?;
        match outcome {
            PaperFillsOutcome::NotFound => Err(McpError::resource_not_found(
                format!("no bot {:?}", args.bot_id),
                None,
            )),
            PaperFillsOutcome::NotPaper => Err(McpError::invalid_params(
                "this bot trades a real exchange account; its trades are on the exchange",
                None,
            )),
            PaperFillsOutcome::Fills(fills) => Self::ok(describe::paper_fills(
                &args.bot_id,
                &fills,
                describe::MCP_PAPER_FILLS,
            )),
        }
    }

    /// A paper bot's simulated account: realized balance, open positions
    /// (coin, side, qty, average entry price) and waiting orders. It holds no market price, so
    /// unrealized PnL is not in it. Refused for a bot on a real key, whose
    /// positions are on its exchange account.
    #[tool(annotations(read_only_hint = true))]
    pub async fn get_paper_account(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let outcome = self
            .deps
            .get_paper_fills_usecase
            .account(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the paper account", e))?;
        match outcome {
            PaperAccountOutcome::NotFound => Err(McpError::resource_not_found(
                format!("no bot {:?}", args.bot_id),
                None,
            )),
            PaperAccountOutcome::NotPaper => Err(McpError::invalid_params(
                "this bot trades a real exchange account; its positions are on the exchange",
                None,
            )),
            PaperAccountOutcome::Account(account) => {
                Self::ok(describe::paper_account(&args.bot_id, account.as_ref()))
            }
        }
    }

    /// The observed runtime state of one bot: phase, task id and restart
    /// generation.
    #[tool(annotations(read_only_hint = true))]
    pub async fn get_bot_status(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let runtime = self
            .deps
            .get_bot_runtime_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the bot's status", e))?;

        match runtime {
            Some(r) => Self::ok(json!({
                "bot_id": args.bot_id,
                "phase": r.phase.as_str(),
                "task_id": r.task_id,
                "version": r.version,
                "observed_at": r.observed_at,
            })),
            None => Self::ok(json!({ "bot_id": args.bot_id, "phase": null })),
        }
    }

    /// The bot's stored passivbot configuration, parameters included. Needs
    /// the `config:read` scope, which `bots:read` does not imply.
    #[tool(annotations(read_only_hint = true))]
    pub async fn get_bot_config(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_CONFIG_READ)?;
        let config = self
            .deps
            .get_bot_config_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| failed("reading the bot's config", e))?;

        Self::ok(json!({
            "bot_id": config.bot_id,
            "template_name": config.template_name,
            "template_version": config.template_version,
            "updated_at": config.updated_at,
            "config": config.config_data,
        }))
    }

    /// The configuration templates a bot can be switched to, each with its
    /// title and the VIP level it asks for (`apply_template` refuses one above
    /// the caller's). A template addressed to the operator is listed to the
    /// operator's account only. To that account each carries `internal`: its
    /// internal name and notes, the template it was made from, and, with the
    /// `config:read` scope, what it changes of that one.
    #[tool(annotations(read_only_hint = true))]
    pub async fn list_templates(&self) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let templates = self
            .deps
            .list_templates_usecase
            .execute(principal.role)
            .await
            .map_err(|e| failed("listing templates", e))?;
        let parameters = principal.scopes.contains(SCOPE_CONFIG_READ);
        let templates: Vec<Value> = templates
            .iter()
            .map(|t| describe::listing(t, parameters))
            .collect();
        Self::ok(json!({ "templates": templates }))
    }

    /// One template described — what it trades, which sides, the level it asks
    /// for. Its parameters stay on the server.
    #[tool(annotations(read_only_hint = true))]
    pub async fn describe_template(
        &self,
        Parameters(args): Parameters<TemplateRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_READ)?;
        let preview = self
            .deps
            .get_template_usecase
            .execute(principal.role, &args.template_name)
            .await
            .map_err(|e| failed("reading the template", e))?
            .ok_or_else(|| no_template(&args.template_name))?;
        Self::ok(describe::template(&preview))
    }

    /// Make a new template from an existing one and a change to it. For the
    /// operator's account alone, and so is the new template until it is
    /// published. The parent and every bot on it stay as they are. What was
    /// changed is listed only with the `config:read` scope, else counted.
    #[tool]
    pub async fn fork_template(
        &self,
        Parameters(args): Parameters<ForkTemplateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let request = ForkRequest {
            kind: args.kind.into(),
            patch: args.patch,
            texts: TemplateTexts {
                label: Some(args.label),
                notes: args.notes,
                title: args.title,
                title_zh: args.title_zh,
            },
        };
        let outcome = self
            .deps
            .fork_template_usecase
            .execute(principal.role, &args.template_name, &request)
            .await;
        let made = Self::template_written(
            &principal,
            "fork_template",
            "forking the template",
            &args.template_name,
            outcome,
        )?;
        Self::ok(describe::lineage(&made, principal.has(SCOPE_CONFIG_READ)))
    }

    /// Rewrite what a template is called: the operator's name and notes, the
    /// public titles. For the operator's account alone; the strategy is not
    /// touched.
    #[tool]
    pub async fn set_template_labels(
        &self,
        Parameters(args): Parameters<TemplateLabelsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let texts = TemplateTexts {
            label: args.label,
            notes: args.notes,
            title: args.title,
            title_zh: args.title_zh,
        };
        let outcome = self
            .deps
            .set_template_labels_usecase
            .execute(principal.role, &args.template_name, &texts)
            .await;
        let now = Self::template_written(
            &principal,
            "set_template_labels",
            "naming the template",
            &args.template_name,
            outcome,
        )?;
        Self::ok(describe::texts(&now))
    }

    /// Record which template a template was made from, for one made without the
    /// record, or take the record away. For the operator's account alone; the
    /// strategy is not touched. Check what the answer says it changes.
    #[tool]
    pub async fn set_template_parent(
        &self,
        Parameters(args): Parameters<TemplateParentArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let parent = args
            .parent
            .as_ref()
            .map(|p| (p.template_name.as_str(), p.kind.into()));
        let outcome = self
            .deps
            .set_template_parent_usecase
            .execute(principal.role, &args.template_name, parent)
            .await;
        let now = Self::template_written(
            &principal,
            "set_template_parent",
            "setting the template's parent",
            &args.template_name,
            outcome,
        )?;
        Self::ok(describe::lineage(&now, principal.has(SCOPE_CONFIG_READ)))
    }

    /// Take an experiment's change into the main line: the experiment becomes
    /// the next version, or, where the main line has moved on since, a new
    /// template makes the same change to its last version. Answers with that
    /// template. For the operator's account alone; no bot is moved onto it.
    #[tool]
    pub async fn promote_template(
        &self,
        Parameters(args): Parameters<TemplateRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .promote_template_usecase
            .execute(principal.role, &args.template_name)
            .await;
        let now = Self::template_written(
            &principal,
            "promote_template",
            "promoting the template",
            &args.template_name,
            outcome,
        )?;
        Self::ok(describe::lineage(&now, principal.has(SCOPE_CONFIG_READ)))
    }

    /// Mint a one-time link that binds a Telegram account to the caller's own
    /// account.
    ///
    /// The URL is a credential for that account and is spent by whoever opens
    /// it first: hand it to the account holder to open themselves, and to
    /// nobody else.
    #[tool]
    pub async fn issue_telegram_bind_ticket(&self) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let token = self
            .deps
            .issue_bind_ticket_usecase
            .execute(&principal.user_id)
            .await
            .map_err(|e| {
                Self::audit(&principal, "issue_telegram_bind_ticket", "-", "error");
                failed("preparing the bind link", e)
            })?;
        Self::audit(&principal, "issue_telegram_bind_ticket", "-", "issued");
        // Without the bot's username there is no deep link to build, so the
        // bare `/start` payload is what the caller gets.
        let username = self.deps.bot_username.trim().trim_start_matches('@');
        let url = (!username.is_empty()).then(|| format!("https://t.me/{username}?start={token}"));
        Self::ok(json!({
            "token": token,
            "url": url,
            "expires_in": LINK_TICKET_TTL,
        }))
    }

    /// Release the caller's Telegram id, so another can be bound.
    #[tool(annotations(idempotent_hint = true))]
    pub async fn unbind_telegram(&self) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let released = self
            .deps
            .unbind_telegram_usecase
            .execute(&principal.user_id)
            .await
            .map_err(|e| {
                Self::audit(&principal, "unbind_telegram", "-", "error");
                failed("unbinding telegram", e)
            })?;
        Self::audit(&principal, "unbind_telegram", "-", "released");
        Self::ok(json!({ "released": released }))
    }

    /// Turn a bot on: record the intent and launch its task if none is running.
    ///
    /// Idempotent by construction — the launch claims an exclusive DynamoDB
    /// lock, so calling this while a task is starting or running launches
    /// nothing and says so.
    #[tool(annotations(idempotent_hint = true))]
    pub async fn start_bot(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .start_bot_usecase
            .execute(&principal.user_id, principal.vip_level, &args.bot_id)
            .await
            .map_err(|e| {
                Self::audit(&principal, "start_bot", &args.bot_id, "error");
                failed("starting the bot", e)
            })?;

        let body = match &outcome {
            StartOutcome::Started { task_id } => {
                json!({ "status": "started", "task_id": task_id })
            }
            StartOutcome::AlreadyRunning => json!({ "status": "already_running" }),
            StartOutcome::AlreadyStarting => json!({ "status": "already_starting" }),
            StartOutcome::Stopping => json!({ "status": "stopping", "retry": true }),
            StartOutcome::BotNotFound => json!({ "status": "bot_not_found" }),
        };
        Self::audit(
            &principal,
            "start_bot",
            &args.bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Turn a bot off: clear the intent and stop its task.
    #[tool(annotations(idempotent_hint = true))]
    pub async fn stop_bot(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .stop_bot_usecase
            .execute(&principal.user_id, &args.bot_id)
            .await
            .map_err(|e| {
                Self::audit(&principal, "stop_bot", &args.bot_id, "error");
                failed("stopping the bot", e)
            })?;

        let body = match &outcome {
            StopOutcome::Stopped { task_id } => json!({ "status": "stopped", "task_id": task_id }),
            StopOutcome::NotRunning => json!({ "status": "not_running" }),
            StopOutcome::StartInProgress => json!({ "status": "start_in_progress", "retry": true }),
            StopOutcome::AlreadyStopping => json!({ "status": "already_stopping" }),
            StopOutcome::BotNotFound => json!({ "status": "bot_not_found" }),
        };
        Self::audit(
            &principal,
            "stop_bot",
            &args.bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Restart a bot with its current config: the task stops and the reconcile
    /// Lambda launches the replacement once it is gone. Desired state stays on.
    ///
    /// Not idempotent: each call that finds a live task stops it again.
    #[tool(annotations(idempotent_hint = false))]
    pub async fn restart_bot(
        &self,
        Parameters(args): Parameters<BotRef>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .restart_bot_usecase
            .execute(&principal.user_id, principal.vip_level, &args.bot_id)
            .await
            .map_err(|e| {
                Self::audit(&principal, "restart_bot", &args.bot_id, "error");
                failed("restarting the bot", e)
            })?;

        let body = match &outcome {
            RestartOutcome::Restarting { task_id } => {
                json!({ "status": "restarting", "task_id": task_id })
            }
            RestartOutcome::Started { task_id } => {
                json!({ "status": "started", "task_id": task_id })
            }
            RestartOutcome::StartInProgress => {
                json!({ "status": "start_in_progress", "retry": true })
            }
            RestartOutcome::Stopping => json!({ "status": "stopping", "retry": true }),
            RestartOutcome::BotNotFound => json!({ "status": "bot_not_found" }),
        };
        Self::audit(
            &principal,
            "restart_bot",
            &args.bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Switch a bot to a configuration template. Applies on its next start or
    /// restart.
    #[tool]
    pub async fn apply_template(
        &self,
        Parameters(args): Parameters<ApplyTemplateArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        self.deps
            .apply_template_usecase
            .execute(
                &principal.user_id,
                principal.vip_level,
                principal.role,
                &args.bot_id,
                &args.template_name,
            )
            .await
            .map_err(|e| {
                Self::audit(&principal, "apply_template", &args.bot_id, "error");
                failed("applying the template", e)
            })?;
        Self::audit(&principal, "apply_template", &args.bot_id, "applied");
        Self::ok(json!({ "status": "applied", "template_name": args.template_name }))
    }

    /// Enable or disable one side of the strategy. Applies on the next start or
    /// restart.
    #[tool]
    pub async fn set_strategy_side(
        &self,
        Parameters(args): Parameters<StrategySideArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        self.deps
            .set_strategy_side_usecase
            .execute(&principal.user_id, &args.bot_id, &args.side, args.enabled)
            .await
            .map_err(|e| {
                Self::audit(&principal, "set_strategy_side", &args.bot_id, "error");
                failed("setting the strategy side", e)
            })?;
        Self::audit(&principal, "set_strategy_side", &args.bot_id, "updated");
        Self::ok(json!({ "status": "updated", "side": args.side, "enabled": args.enabled }))
    }

    /// Choose which image the bot launches on within its engine line. Takes
    /// effect on the next start or restart; a running task keeps the binary it
    /// started with.
    #[tool]
    pub async fn set_bot_runtime(
        &self,
        Parameters(args): Parameters<RuntimeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let runtime = Runtime::from_str(&args.runtime)
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;
        let outcome = self
            .deps
            .set_bot_runtime_usecase
            .execute(&principal.user_id, &args.bot_id, runtime)
            .await
            .map_err(|e| {
                Self::audit(&principal, "set_bot_runtime", &args.bot_id, "error");
                failed("setting the bot runtime", e)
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
            SetRuntimeOutcome::BotNotFound => json!({ "status": "bot_not_found" }),
        };
        Self::audit(
            &principal,
            "set_bot_runtime",
            &args.bot_id,
            body["status"].as_str().unwrap_or("unknown"),
        );
        Self::ok(body)
    }

    /// Add a Bybit paper bot: simulated fills on public market data, no
    /// exchange account. It starts stopped and with no config; apply a
    /// template, then start it.
    #[tool(annotations(idempotent_hint = true))]
    pub async fn add_paper_bot(
        &self,
        Parameters(args): Parameters<AddPaperBotArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .add_bot_usecase
            .add_paper(
                &principal.user_id,
                args.name.clone(),
                args.starting_balance_usdt,
            )
            .await
            .map_err(|e| {
                Self::audit(&principal, "add_paper_bot", &args.name, "error");
                match e {
                    DomainError::InvalidPaperBalance { .. } | DomainError::InvalidBotName(_) => {
                        McpError::invalid_params(e.to_string(), None)
                    }
                    other => failed("adding the paper bot", other),
                }
            })?;
        // A name already taken may be a bot with real keys; `paper` says so,
        // so a caller does not go on to start it as if it were the paper bot.
        let (status, bot) = match outcome {
            AddOutcome::Added(bot) => ("added", bot),
            AddOutcome::AlreadyExists(bot) => ("already_exists", bot),
        };
        Self::audit(&principal, "add_paper_bot", &bot.id, status);
        Self::ok(json!({
            "status": status,
            "bot_id": bot.id,
            "exchange": bot.exchange.as_str(),
            "paper": bot.is_paper(),
        }))
    }

    /// Delete a bot, its config and its stored exchange keys. Not reversible.
    #[tool(annotations(destructive_hint = true, idempotent_hint = false))]
    pub async fn delete_bot(
        &self,
        Parameters(args): Parameters<DeleteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let principal = self.principal(SCOPE_WRITE)?;
        let outcome = self
            .deps
            .delete_bot_usecase
            .execute(&principal.user_id, &args.bot_id, &args.confirm)
            .await
            .map_err(|e| {
                Self::audit(&principal, "delete_bot", &args.bot_id, "error");
                failed("deleting the bot", e)
            })?;
        match outcome {
            DeleteOutcome::ConfirmMismatch => Err(McpError::invalid_params(
                format!("confirm must equal bot_id ({:?}) to delete it", args.bot_id),
                None,
            )),
            DeleteOutcome::Deleted => {
                Self::audit(&principal, "delete_bot", &args.bot_id, "deleted");
                Self::ok(json!({ "status": "deleted", "bot_id": args.bot_id }))
            }
        }
    }
}

#[tool_handler]
impl ServerHandler for BotTools {
    fn get_info(&self) -> ServerInfo {
        let mut info = ServerInfo::default();
        // The default names the SDK, which tells a client nothing about which
        // server it reached when several are configured.
        let mut server = Implementation::from_build_env();
        server.name = env!("CARGO_PKG_NAME").to_string();
        server.version = env!("CARGO_PKG_VERSION").to_string();
        info.server_info = server;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.instructions = Some(INSTRUCTIONS.to_string());
        info
    }
}
