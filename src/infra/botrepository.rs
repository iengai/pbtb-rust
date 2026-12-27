use crate::domain::alert::AlertConfirmationRepository;
use crate::domain::bot::{Bot, BotRepository};
use crate::domain::configswitch::{ConfigSwitchEvent, ConfigSwitchKind, ConfigSwitchRepository};
use crate::domain::engine::Runtime;
use crate::domain::error::DomainError;
use crate::domain::exchange::Exchange;
use crate::domain::identity::{
    IdentityRepository, LinkOutcome, LinkTicket, LinkTicketRepository, LinkedIdentity,
};
use crate::domain::runtime::{
    BotRuntime, BotRuntimeRepository, ClaimNote, RuntimePhase, StartClaim, StartLockRepository,
};
use crate::domain::user::{Role, User, UserRepository, UserStatus};
use crate::infra::aws_error::sdk_err;
use async_trait::async_trait;
use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::error::SdkError;
use aws_sdk_dynamodb::operation::update_item::{UpdateItemError, UpdateItemOutput};
use aws_sdk_dynamodb::types::AttributeValue;
use std::collections::{HashMap, HashSet};

/// Collapse a conditional UpdateItem result: `acquired` on success, `contended`
/// when the condition failed (we lost the race, or it is a benign no-op),
/// otherwise a repository error.
fn cas_result<T>(
    res: Result<UpdateItemOutput, SdkError<UpdateItemError>>,
    acquired: T,
    contended: T,
) -> Result<T, DomainError> {
    match res {
        Ok(_) => Ok(acquired),
        Err(e)
            if e.as_service_error()
                .map(|se| se.is_conditional_check_failed_exception())
                .unwrap_or(false) =>
        {
            Ok(contended)
        }
        Err(e) => Err(sdk_err("DynamoDB update_item failed", e)),
    }
}

/// Parse a present DynamoDB item into a domain `Bot`. A row that fails to map
/// (unknown exchange, unparseable timestamp, …) is a `CorruptRecord` fault, not
/// an absence: collapsing it into `None` would let a corrupt live bot read back
/// as "not found" (see docs/conventions.md § Error Handling). The message names
/// only the keys — never the api_key/secret_key the row carries.
fn parse_bot_row(
    item: &HashMap<String, AttributeValue>,
    user_id: &str,
) -> Result<Bot, DomainError> {
    BotItem::from_item(item)
        .and_then(|bot_item| bot_item.to_domain())
        .ok_or_else(|| {
            DomainError::CorruptRecord(format!("bot row pk=user_id#{user_id} did not parse"))
        })
}

/// A bot row's `sk` is the bare `bot_id`; every other row kept in a tenant
/// partition (`ecs_task_metadata#…`, `config_switch#…`, `identity#…`, and any
/// shape added later) carries a `<kind>#` prefix. The two readers that walk a
/// partition with no sort-key condition rely on this to skip what is not a bot,
/// so a shape they were never taught cannot reach `parse_bot_row` and fail the
/// whole list for that tenant. `Bot::validate_name` keeps `#` out of bot ids for
/// the same reason. A genuinely corrupt *bot* row still fails loud — it is not
/// skipped here.
fn is_bot_row(item: &HashMap<String, AttributeValue>) -> bool {
    item.get("sk")
        .and_then(|v| v.as_s().ok())
        .is_some_and(|sk| !sk.contains('#'))
}

/// Storage model for the infra layer
pub struct BotItem {
    pub pk: String, // user_id#<user_id>
    pub sk: String, // <bot_id>
    pub name: String,
    pub exchange: String,
    pub api_key: String,
    pub secret_key: String,
    pub enabled: bool,
    /// `py` | `rs`. Absent on rows written before the attribute existed, which
    /// read back as `py` — the image every bot ran on until then.
    pub runtime: Option<String>,
    /// Absent on a private bot. Read as stored: a value that no longer passes
    /// `Bot::validate_public_url` is the operator's to fix, not a corrupt row.
    pub public_url: Option<String>,
    /// Absent until the operator makes a showcase choice.
    pub showcase: Option<bool>,
    /// Absent until a paper bot's owner gives the link. Read as stored, like
    /// `public_url`.
    pub leader_url: Option<String>,
    pub created_at: i64, // Unix timestamp in seconds
    pub updated_at: i64, // Unix timestamp in seconds
}

impl BotItem {
    /// Extract user_id from PK format: "user_id#<user_id>"
    fn extract_user_id_from_pk(pk: &str) -> Option<String> {
        pk.strip_prefix("user_id#").map(|s| s.to_string())
    }

    /// Construct PK from user_id
    fn construct_pk(user_id: &str) -> String {
        format!("user_id#{user_id}")
    }

    fn from_item(item: &HashMap<String, AttributeValue>) -> Option<Self> {
        Some(Self {
            pk: item.get("pk")?.as_s().ok()?.to_string(),
            sk: item.get("sk")?.as_s().ok()?.to_string(),
            exchange: item.get("exchange")?.as_s().ok()?.to_string(),
            name: item.get("name")?.as_s().ok()?.to_string(),
            api_key: item.get("api_key")?.as_s().ok()?.to_string(),
            secret_key: item.get("secret_key")?.as_s().ok()?.to_string(),
            enabled: item.get("enabled")?.as_bool().ok().copied()?,
            runtime: match item.get("runtime") {
                Some(v) => Some(v.as_s().ok()?.to_string()),
                None => None,
            },
            public_url: item
                .get("public_url")
                .and_then(|v| v.as_s().ok())
                .map(String::from),
            showcase: item.get("showcase").and_then(|v| v.as_bool().ok()).copied(),
            leader_url: item
                .get("leader_url")
                .and_then(|v| v.as_s().ok())
                .map(String::from),
            created_at: item.get("created_at")?.as_n().ok()?.parse().ok()?,
            updated_at: item.get("updated_at")?.as_n().ok()?.parse().ok()?,
        })
    }

    fn to_item(&self) -> HashMap<String, AttributeValue> {
        let mut map = HashMap::new();
        map.insert("pk".to_string(), AttributeValue::S(self.pk.clone()));
        map.insert("sk".to_string(), AttributeValue::S(self.sk.clone()));
        map.insert(
            "exchange".to_string(),
            AttributeValue::S(self.exchange.clone()),
        );
        map.insert("name".to_string(), AttributeValue::S(self.name.clone()));
        map.insert(
            "api_key".to_string(),
            AttributeValue::S(self.api_key.clone()),
        );
        map.insert(
            "secret_key".to_string(),
            AttributeValue::S(self.secret_key.clone()),
        );
        map.insert("enabled".to_string(), AttributeValue::Bool(self.enabled));
        if let Some(runtime) = &self.runtime {
            map.insert("runtime".to_string(), AttributeValue::S(runtime.clone()));
        }
        if let Some(url) = &self.public_url {
            map.insert("public_url".to_string(), AttributeValue::S(url.clone()));
        }
        if let Some(shown) = self.showcase {
            map.insert("showcase".to_string(), AttributeValue::Bool(shown));
        }
        if let Some(url) = &self.leader_url {
            map.insert("leader_url".to_string(), AttributeValue::S(url.clone()));
        }
        map.insert(
            "created_at".to_string(),
            AttributeValue::N(self.created_at.to_string()),
        );
        map.insert(
            "updated_at".to_string(),
            AttributeValue::N(self.updated_at.to_string()),
        );
        map
    }

    fn to_domain(&self) -> Option<Bot> {
        let user_id = Self::extract_user_id_from_pk(&self.pk)?;
        let exchange = Exchange::from_str(self.exchange.as_str())?;
        let runtime = match &self.runtime {
            Some(s) => s.parse::<Runtime>().ok()?,
            None => Runtime::default(),
        };
        Some(Bot {
            id: self.sk.clone(), // bot_id from SK
            user_id,
            exchange,
            name: self.name.clone(),
            api_key: self.api_key.clone(),
            secret_key: self.secret_key.clone(),
            enabled: self.enabled,
            runtime,
            public_url: self.public_url.clone(),
            showcase: self.showcase,
            leader_url: self.leader_url.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }

    fn from_domain(bot: &Bot) -> Self {
        Self {
            pk: Self::construct_pk(&bot.user_id),
            sk: bot.id.clone(),
            exchange: bot.exchange.as_str().to_string(),
            name: bot.name.clone(),
            api_key: bot.api_key.clone(),
            secret_key: bot.secret_key.clone(),
            enabled: bot.enabled,
            runtime: Some(bot.runtime.as_str().to_string()),
            public_url: bot.public_url.clone(),
            showcase: bot.showcase,
            leader_url: bot.leader_url.clone(),
            created_at: bot.created_at,
            updated_at: bot.updated_at,
        }
    }
}

/// Private storage/mapping struct for the observed ECS runtime of a bot.
/// Item shape: pk = user_id#<user_id>, sk = ecs_task_metadata#<bot_id>,
/// attributes: status (String), task_id (String), task_updated_at (Number),
/// task_current_version (Number), and on a `starting` claim only the string
/// sets pending_task_ids and stopped_task_ids. The struct reads
/// pending_task_ids but writes neither set, so every whole-row put built from
/// it drops them; only a claim needs them.
struct BotECSTaskMetadata {
    pk: String, // user_id#<user_id>
    sk: String, // ecs_task_metadata#<bot_id>
    status: String,
    task_id: String,
    updated_at: i64,
    task_current_version: i64,
    pending_task_ids: Vec<String>,
}

/// Sort-key prefix that marks a row as a bot's observed ECS runtime / start-lock
/// row rather than the bot row itself. Both live under the same `pk`.
const ECS_TASK_METADATA_SK_PREFIX: &str = "ecs_task_metadata#";

/// Sort-key prefix that marks a row as a config-switch timeline event for a bot
/// (`sk = config_switch#<bot_id>#<applied_at>`), sharing the bot's `pk`.
const CONFIG_SWITCH_SK_PREFIX: &str = "config_switch#";

impl BotECSTaskMetadata {
    fn construct_sk(bot_id: &str) -> String {
        format!("{ECS_TASK_METADATA_SK_PREFIX}{bot_id}")
    }

    fn get_bot_id(&self) -> String {
        self.sk
            .strip_prefix(ECS_TASK_METADATA_SK_PREFIX)
            .unwrap_or(&self.sk)
            .to_string()
    }

    fn from_item(item: &HashMap<String, AttributeValue>) -> Option<Self> {
        Some(Self {
            pk: item.get("pk")?.as_s().ok()?.to_string(),
            sk: item.get("sk")?.as_s().ok()?.to_string(),
            status: item
                .get("status")
                .and_then(|v| v.as_s().ok())
                .map(|s| s.to_string())
                .unwrap_or_default(),
            task_id: item
                .get("task_id")
                .and_then(|v| v.as_s().ok())
                .map(|s| s.to_string())
                .unwrap_or_default(),
            updated_at: item
                .get("task_updated_at")
                .and_then(|v| v.as_n().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            task_current_version: item
                .get("task_current_version")
                .and_then(|v| v.as_n().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            pending_task_ids: item
                .get("pending_task_ids")
                .and_then(|v| v.as_ss().ok())
                .cloned()
                .unwrap_or_default(),
        })
    }

    fn to_item(&self) -> HashMap<String, AttributeValue> {
        let mut map = HashMap::new();
        map.insert("pk".to_string(), AttributeValue::S(self.pk.clone()));
        map.insert("sk".to_string(), AttributeValue::S(self.sk.clone()));
        map.insert("status".to_string(), AttributeValue::S(self.status.clone()));
        map.insert(
            "task_id".to_string(),
            AttributeValue::S(self.task_id.clone()),
        );
        map.insert(
            "task_updated_at".to_string(),
            AttributeValue::N(self.updated_at.to_string()),
        );
        map.insert(
            "task_current_version".to_string(),
            AttributeValue::N(self.task_current_version.to_string()),
        );
        map
    }

    fn from_domain(runtime: &BotRuntime) -> Self {
        Self {
            pk: BotItem::construct_pk(&runtime.user_id),
            sk: Self::construct_sk(&runtime.bot_id),
            status: runtime.phase.as_str().to_string(),
            task_id: runtime.task_id.clone().unwrap_or_default(),
            updated_at: runtime.observed_at,
            task_current_version: runtime.version,
            pending_task_ids: Vec::new(),
        }
    }

    fn to_domain(&self) -> BotRuntime {
        let user_id = BotItem::extract_user_id_from_pk(&self.pk).unwrap_or_default();
        let bot_id = self.get_bot_id();
        let task_id = if self.task_id.is_empty() {
            None
        } else {
            Some(self.task_id.clone())
        };
        let phase = RuntimePhase::from_str(&self.status).unwrap_or(RuntimePhase::Stopped);
        BotRuntime {
            user_id,
            bot_id,
            task_id,
            phase,
            version: self.task_current_version,
            observed_at: self.updated_at,
            pending_task_ids: self.pending_task_ids.clone(),
        }
    }
}

/// Storage/mapping struct for a bot's config-switch timeline event.
/// Item shape: pk = user_id#<user_id>, sk = config_switch#<bot_id>#<applied_at>,
/// attributes: bot_id (String), kind (String), template_name (String),
/// template_version (String, only when present), applied_at (Number, unix
/// seconds). `applied_at` is fixed-width in the sort key, so the natural key
/// order is chronological.
struct ConfigSwitchItem {
    pk: String, // user_id#<user_id>
    sk: String, // config_switch#<bot_id>#<applied_at>
    bot_id: String,
    kind: String,
    template_name: String,
    template_version: Option<String>,
    applied_at: i64,
}

impl ConfigSwitchItem {
    fn construct_sk(bot_id: &str, applied_at: i64) -> String {
        format!("{CONFIG_SWITCH_SK_PREFIX}{bot_id}#{applied_at}")
    }

    /// Sort-key prefix selecting every switch event of one bot, for a
    /// `begins_with` range query.
    fn sk_prefix_for_bot(bot_id: &str) -> String {
        format!("{CONFIG_SWITCH_SK_PREFIX}{bot_id}#")
    }

    fn from_domain(event: &ConfigSwitchEvent) -> Self {
        Self {
            pk: BotItem::construct_pk(&event.user_id),
            sk: Self::construct_sk(&event.bot_id, event.applied_at),
            bot_id: event.bot_id.clone(),
            kind: event.kind.as_str().to_string(),
            template_name: event.template_name.clone(),
            template_version: event.template_version.clone(),
            applied_at: event.applied_at,
        }
    }

    fn to_item(&self) -> HashMap<String, AttributeValue> {
        let mut map = HashMap::new();
        map.insert("pk".to_string(), AttributeValue::S(self.pk.clone()));
        map.insert("sk".to_string(), AttributeValue::S(self.sk.clone()));
        map.insert("bot_id".to_string(), AttributeValue::S(self.bot_id.clone()));
        map.insert("kind".to_string(), AttributeValue::S(self.kind.clone()));
        map.insert(
            "template_name".to_string(),
            AttributeValue::S(self.template_name.clone()),
        );
        if let Some(version) = &self.template_version {
            map.insert(
                "template_version".to_string(),
                AttributeValue::S(version.clone()),
            );
        }
        map.insert(
            "applied_at".to_string(),
            AttributeValue::N(self.applied_at.to_string()),
        );
        map
    }

    fn from_item(item: &HashMap<String, AttributeValue>) -> Option<Self> {
        Some(Self {
            pk: item.get("pk")?.as_s().ok()?.to_string(),
            sk: item.get("sk")?.as_s().ok()?.to_string(),
            bot_id: item.get("bot_id")?.as_s().ok()?.to_string(),
            kind: item.get("kind")?.as_s().ok()?.to_string(),
            template_name: item.get("template_name")?.as_s().ok()?.to_string(),
            template_version: item
                .get("template_version")
                .and_then(|v| v.as_s().ok())
                .map(|s| s.to_string()),
            applied_at: item.get("applied_at")?.as_n().ok()?.parse().ok()?,
        })
    }

    fn to_domain(&self) -> Option<ConfigSwitchEvent> {
        let user_id = BotItem::extract_user_id_from_pk(&self.pk)?;
        let kind = ConfigSwitchKind::from_str(&self.kind)?;
        Some(ConfigSwitchEvent {
            user_id,
            bot_id: self.bot_id.clone(),
            kind,
            template_name: self.template_name.clone(),
            template_version: self.template_version.clone(),
            applied_at: self.applied_at,
        })
    }
}

pub struct DynamoBotRepository {
    pub(super) client: Client,
    pub(super) table_name: String,
}

impl DynamoBotRepository {
    pub fn new(client: Client, table_name: String) -> Self {
        Self { client, table_name }
    }

    /// Enumerate every bot across all users via a paginated Scan. The return-curve
    /// collector has no per-user context, so it cannot use the single-partition
    /// `find_by_user_id` Query. Rows that are not bots (`is_bot_row`) are
    /// skipped; a genuinely unparseable bot row still fails loud, exactly as in
    /// `find_by_user_id`.
    pub async fn find_all(&self) -> Result<Vec<Bot>, DomainError> {
        let mut bots = Vec::new();
        let mut start_key: Option<HashMap<String, AttributeValue>> = None;

        loop {
            let mut req = self.client.scan().table_name(&self.table_name);
            if let Some(key) = start_key.take() {
                req = req.set_exclusive_start_key(Some(key));
            }
            let output = req
                .send()
                .await
                .map_err(|e| sdk_err("DynamoDB scan failed", e))?;

            for item in output.items() {
                // A whole-table scan meets every row shape in the table,
                // including ones added long after this was written. Taking only
                // what parses as a tenant partition, rather than excluding the
                // shapes known today, is what keeps a new shape from failing the
                // scan for every tenant at once.
                let Some(user_id) = item
                    .get("pk")
                    .and_then(|v| v.as_s().ok())
                    .and_then(|pk| BotItem::extract_user_id_from_pk(pk))
                else {
                    continue;
                };
                if !is_bot_row(item) {
                    continue;
                }
                bots.push(parse_bot_row(item, &user_id)?);
            }

            match output.last_evaluated_key() {
                Some(key) if !key.is_empty() => start_key = Some(key.clone()),
                _ => break,
            }
        }

        Ok(bots)
    }
}

#[async_trait]
impl BotRuntimeRepository for DynamoBotRepository {
    async fn find(&self, user_id: &str, bot_id: &str) -> Result<Option<BotRuntime>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key(
                "sk",
                AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id)),
            )
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        match result.item() {
            Some(item) => Ok(BotECSTaskMetadata::from_item(item).map(|m| m.to_domain())),
            None => Ok(None),
        }
    }

    async fn find_consistent(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<BotRuntime>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key(
                "sk",
                AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id)),
            )
            .consistent_read(true)
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        match result.item() {
            Some(item) => Ok(BotECSTaskMetadata::from_item(item).map(|m| m.to_domain())),
            None => Ok(None),
        }
    }

    async fn record(&self, runtime: &BotRuntime) -> Result<(), DomainError> {
        let metadata = BotECSTaskMetadata::from_domain(runtime);

        // Phase-aware conditional write. Its production callers are record-running
        // (Running), StopBot/Restart (Stopping, identity-guarded below), and
        // `settle_stopped` for a STOPPED that names no task (Stopped, which only
        // creates a row or moves a stopped one forward); a STOPPED that names its
        // task goes through `settle_stopped`'s identity condition instead. Event
        // times are whole seconds, so RUNNING and STOPPED of one bot can land on the
        // same second; events can also arrive out of order or concurrently. The
        // Running and Starting arms are time-ordered, enforced atomically at commit
        // so a non-atomic read-then-write can't lose to a race:
        //   - a strictly newer observation wins;
        //   - at an equal second a RUNNING loses to a stopped or stopping row
        //     (RUNNING always precedes STOPPED for a task, so it is the
        //     reordered/stale one);
        //   - over a `starting` claim a RUNNING is ordered by identity alone:
        //     the claim's stamp is a launcher's wall clock rather than an event
        //     time, so only the task the claim carries wins, at any stamp
        //     (`BotRuntime::admits_running_of`).
        // `:observed_at` is added per-arm (only the timestamp-ordered arms use it);
        // DynamoDB rejects a request whose ExpressionAttributeValues are not all
        // referenced, so the identity-guarded Stopping arm must NOT define it.
        let observed_at = AttributeValue::N(runtime.observed_at.to_string());
        let put = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .set_item(Some(metadata.to_item()));

        let put = match runtime.phase {
            // A STOPPED that names no task only creates a row or moves a stopped one
            // forward; settling a row that tracks a task is `settle_stopped`'s,
            // which knows the task.
            RuntimePhase::Stopped => put
                .condition_expression("attribute_not_exists(task_updated_at) OR (#st = :stopped AND task_updated_at <= :observed_at)")
                .expression_attribute_names("#st", "status")
                .expression_attribute_values(":observed_at", observed_at)
                .expression_attribute_values(":stopped", AttributeValue::S("stopped".to_string())),
            // A same-second RUNNING must not resurrect a terminal Stopped NOR a
            // just-written Stopping (the task is on its way down), so the tie-break
            // excludes both. A strictly-newer RUNNING still wins (a real relaunch).
            // A `starting` claim is left out of the time order: it admits only
            // the RUNNING of the task attached to it, at any stamp, and not even
            // that once a STOPPED of the task reached the claim before the
            // attach (`stopped_task_ids`).
            RuntimePhase::Running => {
                let claimed = if metadata.task_id.is_empty() {
                    ""
                } else {
                    " OR (#st = :starting AND task_id = :tid AND NOT contains(stopped_task_ids, :tid))"
                };
                let put = put
                    .condition_expression(format!(
                        "attribute_not_exists(task_updated_at) OR (#st <> :starting AND (task_updated_at < :observed_at OR (task_updated_at = :observed_at AND #st <> :stopped AND #st <> :stopping))){claimed}"
                    ))
                    .expression_attribute_names("#st", "status")
                    .expression_attribute_values(":observed_at", observed_at)
                    .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
                    .expression_attribute_values(":stopped", AttributeValue::S("stopped".to_string()))
                    .expression_attribute_values(":stopping", AttributeValue::S("stopping".to_string()));
                if metadata.task_id.is_empty() {
                    put
                } else {
                    put.expression_attribute_values(":tid", AttributeValue::S(metadata.task_id.clone()))
                }
            }
            // Stopping is stamped synchronously by StopBot the instant StopTask is
            // issued. IDENTITY-GUARDED: it may only mark the row while it still
            // refers to the exact task we stopped (`task_id = :expected_task`) and
            // that task is still running/starting. It must NEVER clobber a newer
            // generation — e.g. a restart lock a concurrent reconcile just claimed
            // (which clears task_id and bumps the version) — or the relaunched
            // task's id would be silently orphaned, breaking the runtime-row mirror
            // the no-double-run invariant depends on. This arm is purely identity-
            // ordered, so it does NOT reference :observed_at.
            RuntimePhase::Stopping => put
                .condition_expression("(#st = :running OR #st = :starting) AND task_id = :expected_task")
                .expression_attribute_names("#st", "status")
                .expression_attribute_values(":running", AttributeValue::S("running".to_string()))
                .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
                .expression_attribute_values(":expected_task", AttributeValue::S(metadata.task_id.clone())),
            // The starting lock is normally written via StartLockRepository's
            // conditional CAS, not this observed-write path. Keep the arm total
            // and conservative: a transient `starting` may only win if strictly
            // newer, so it never overwrites a same-second running/stopped.
            RuntimePhase::Starting => put
                .condition_expression("attribute_not_exists(task_updated_at) OR task_updated_at < :observed_at")
                .expression_attribute_values(":observed_at", observed_at),
        };

        send_runtime_put(put, runtime, &metadata).await
    }

    /// Adds `task_id` to the claim's `pending_task_ids` while no id is
    /// attached; a set, so a late RUNNING of another task cannot displace the
    /// launch's. Once an id is attached, the attach has already looked for a
    /// pending match, so a RUNNING of that id settles the row itself, unless
    /// the task's STOPPED reached the claim first.
    async fn note_running_on_claim(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
    ) -> Result<ClaimNote, DomainError> {
        if task_id.is_empty() {
            return Ok(ClaimNote::Untouched);
        }
        let pk = AttributeValue::S(BotItem::construct_pk(user_id));
        let sk = AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id));
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", pk.clone())
            .key("sk", sk.clone())
            .update_expression("ADD pending_task_ids :tids")
            .condition_expression("#st = :starting AND task_id = :empty")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .expression_attribute_values(":tids", AttributeValue::Ss(vec![task_id.to_string()]))
            .send()
            .await;
        if cas_result(res, true, false)? {
            return Ok(ClaimNote::Kept);
        }
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", pk)
            .key("sk", sk)
            .update_expression("SET #st = :running, task_current_version = if_not_exists(task_current_version, :one) REMOVE pending_task_ids, stopped_task_ids")
            .condition_expression(
                "#st = :starting AND task_id = :tid AND NOT contains(stopped_task_ids, :tid)",
            )
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":running", AttributeValue::S("running".to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":tid", AttributeValue::S(task_id.to_string()))
            .send()
            .await;
        cas_result(res, ClaimNote::Settled, ClaimNote::Untouched)
    }

    async fn adopt_pending_task(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
        claimed_at: i64,
    ) -> Result<bool, DomainError> {
        if task_id.is_empty() {
            return Ok(false);
        }
        // `task_updated_at = :claimed_at` pins the claim the caller read: a
        // reclaim restamps the row, so a newer claim is never adopted into.
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key(
                "sk",
                AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id)),
            )
            .update_expression("SET #st = :running, task_id = :tid, task_current_version = if_not_exists(task_current_version, :one) REMOVE pending_task_ids, stopped_task_ids")
            .condition_expression("#st = :starting AND task_id = :empty AND task_updated_at = :claimed_at AND contains(pending_task_ids, :tid) AND NOT contains(stopped_task_ids, :tid)")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":running", AttributeValue::S("running".to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .expression_attribute_values(":claimed_at", AttributeValue::N(claimed_at.to_string()))
            .expression_attribute_values(":tid", AttributeValue::S(task_id.to_string()))
            .send()
            .await;
        cas_result(res, true, false)
    }

    /// The atomic form of `BotRuntime::admits_stopped_of`: a row that tracks the
    /// task settles whatever either stamp says (a clock-ahead telebot's future
    /// `stopping` stamp included; with no sweeper, a dropped settlement would
    /// leave it), a stopped row moves only forward in time, and a row that has
    /// moved past the task is left alone. An empty `task_id` names no task, and
    /// would otherwise match every id-less launch claim.
    async fn settle_stopped(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
        version: i64,
        observed_at: i64,
    ) -> Result<(), DomainError> {
        let runtime = BotRuntime::stopped(
            user_id.to_string(),
            bot_id.to_string(),
            version,
            observed_at,
        );
        if task_id.is_empty() {
            return BotRuntimeRepository::record(self, &runtime).await;
        }
        let metadata = BotECSTaskMetadata::from_domain(&runtime);

        // A claim with no id attached refuses the stop, which may be the
        // launch's own task stopped before the attach: keep it, so a RUNNING of
        // that task kept in pending_task_ids cannot settle the claim to
        // `running` for a task that is gone. This runs before the identity put
        // so an attach cannot land between a refused put and the keep.
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(metadata.pk.clone()))
            .key("sk", AttributeValue::S(metadata.sk.clone()))
            .update_expression("ADD stopped_task_ids :tids")
            .condition_expression("#st = :starting AND task_id = :empty")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .expression_attribute_values(":tids", AttributeValue::Ss(vec![task_id.to_string()]))
            .send()
            .await;
        if cas_result(res, true, false)? {
            return Ok(());
        }

        let put = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .set_item(Some(metadata.to_item()))
            .condition_expression("attribute_not_exists(task_updated_at) OR task_id = :expected_task OR (#st = :stopped AND task_updated_at <= :observed_at)")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":observed_at", AttributeValue::N(observed_at.to_string()))
            .expression_attribute_values(":stopped", AttributeValue::S("stopped".to_string()))
            .expression_attribute_values(":expected_task", AttributeValue::S(task_id.to_string()));
        send_runtime_put(put, &runtime, &metadata).await
    }
}

/// Sends an observed-runtime write. A failed condition means the row already
/// holds an observation this one must not overwrite (newer, tie-winning, or of
/// another task), so the write is dropped; any other failure is returned.
async fn send_runtime_put(
    put: aws_sdk_dynamodb::operation::put_item::builders::PutItemFluentBuilder,
    runtime: &BotRuntime,
    metadata: &BotECSTaskMetadata,
) -> Result<(), DomainError> {
    match put.send().await {
        Ok(_) => Ok(()),
        Err(e) => {
            if e.as_service_error()
                .map(|se| se.is_conditional_check_failed_exception())
                .unwrap_or(false)
            {
                tracing::info!(
                    "runtime write skipped (condition not met, observed_at={}, phase={}): pk={}, sk={}",
                    runtime.observed_at,
                    runtime.phase.as_str(),
                    metadata.pk,
                    metadata.sk
                );
                Ok(())
            } else {
                Err(sdk_err("DynamoDB put_item failed", e))
            }
        }
    }
}

#[async_trait]
impl StartLockRepository for DynamoBotRepository {
    async fn try_acquire_start(
        &self,
        user_id: &str,
        bot_id: &str,
        now: i64,
        stale_after: i64,
    ) -> Result<StartClaim, DomainError> {
        let pk = BotItem::construct_pk(user_id);
        let sk = BotECSTaskMetadata::construct_sk(bot_id);
        let stale_cutoff = now - stale_after;

        // Strongly-consistent pre-read: lets us report AlreadyRunning /
        // AlreadyStarting precisely and skip a doomed write. It is NOT the safety
        // gate — two callers can both read `stopped` here. The conditional
        // UpdateItem below is the gate.
        let existing = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk.clone()))
            .key("sk", AttributeValue::S(sk.clone()))
            .consistent_read(true)
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        if let Some(meta) = existing.item().and_then(BotECSTaskMetadata::from_item) {
            match meta.status.as_str() {
                "running" => return Ok(StartClaim::AlreadyRunning),
                "starting" if meta.updated_at > stale_cutoff => {
                    return Ok(StartClaim::AlreadyStarting);
                }
                // A freshly-stopping task is still winding down — refuse to launch
                // and tell the caller to retry once it settles. A stale `stopping`
                // (a dropped STOPPED event) falls through to the CAS, whose reclaim
                // is gated by the ECS-liveness check in start_bot.
                "stopping" if meta.updated_at > stale_cutoff => {
                    return Ok(StartClaim::AlreadyStopping);
                }
                _ => {} // stopped, missing, or a stale starting/stopping lock -> attempt to claim
            }
        }

        // Authoritative compare-and-set. DynamoDB serializes conditional writes
        // per item, so concurrent claimers cannot both satisfy the condition.
        // Clearing task_id marks "launch in flight, id not yet known".
        let res = self.client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk))
            .key("sk", AttributeValue::S(sk))
            .update_expression("SET #st = :starting, task_updated_at = :now, task_id = :empty REMOVE pending_task_ids, stopped_task_ids")
            .condition_expression("attribute_not_exists(#st) OR #st = :stopped OR (#st = :starting AND task_updated_at <= :stale_cutoff) OR (#st = :stopping AND task_updated_at <= :stale_cutoff)")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":stopped", AttributeValue::S("stopped".to_string()))
            .expression_attribute_values(":stopping", AttributeValue::S("stopping".to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .expression_attribute_values(":stale_cutoff", AttributeValue::N(stale_cutoff.to_string()))
            .send()
            .await;

        // A conditional failure means the row went running, or another fresh lock
        // was claimed, between the pre-read and the CAS — skipping is correct.
        cas_result(res, StartClaim::Acquired, StartClaim::AlreadyStarting)
    }

    async fn try_acquire_restart(
        &self,
        user_id: &str,
        bot_id: &str,
        stopped_task_id: &str,
        now: i64,
    ) -> Result<StartClaim, DomainError> {
        // Authoritative CAS, no pre-read: claim only while the stopped task is
        // still the row's current task, bumping the restart counter. Concurrent or
        // duplicate STOPPED events serialize per item — the first clears task_id,
        // so the rest fail the condition. A conditional failure means the stopped
        // task is no longer current (already replaced/stopped); the caller treats
        // any non-`Acquired` outcome as "nothing to restart". A `stopping` row is
        // admitted because a restart's own StopTask stamps one, and the STOPPED
        // event is ECS saying that very task is gone; a stale-reclaim CAS racing
        // this one is serialized on the same item, so exactly one wins.
        let res = self.client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key("sk", AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id)))
            .update_expression("SET #st = :starting, task_updated_at = :now, task_id = :empty, task_current_version = if_not_exists(task_current_version, :zero) + :one REMOVE pending_task_ids, stopped_task_ids")
            .condition_expression("task_id = :stopped AND (#st = :running OR #st = :starting OR #st = :stopping)")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":running", AttributeValue::S("running".to_string()))
            .expression_attribute_values(":stopping", AttributeValue::S("stopping".to_string()))
            .expression_attribute_values(":stopped", AttributeValue::S(stopped_task_id.to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .expression_attribute_values(":zero", AttributeValue::N("0".to_string()))
            .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
            .send()
            .await;

        cas_result(res, StartClaim::Acquired, StartClaim::AlreadyStarting)
    }

    async fn attach_started_task(
        &self,
        user_id: &str,
        bot_id: &str,
        task_id: &str,
    ) -> Result<(), DomainError> {
        let pk = AttributeValue::S(BotItem::construct_pk(user_id));
        let sk = AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id));
        // Only the task_id is set; the claim timestamp is left intact so the
        // stale-lock clock keeps running from when the launch began. Conditional
        // on the row still being `starting` so a RUNNING/STOPPED observation that
        // already won the row is never reverted.
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", pk.clone())
            .key("sk", sk.clone())
            .update_expression("SET task_id = :tid")
            .condition_expression("#st = :starting")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":tid", AttributeValue::S(task_id.to_string()))
            .send()
            .await;
        if !cas_result(res, true, false)? {
            return Ok(());
        }

        // A RUNNING that landed before the id was attached waits in
        // pending_task_ids; one that lands after finds the id and settles the
        // row itself, so between them every interleaving reaches `running`. A
        // STOPPED of the task that reached the claim first (stopped_task_ids)
        // leaves `starting(task_id)` for the liveness-gated reclaim instead.
        //
        // The id is attached and the callers' later steps (the restart's
        // post-launch disable check) must still run, and a RUNNING kept on the
        // claim was already acknowledged, so a failed settle is retried once
        // (its condition makes it idempotent) and then logged, not returned.
        let mut attempt = 0;
        loop {
            let res = self
                .client
                .update_item()
                .table_name(&self.table_name)
                .key("pk", pk.clone())
                .key("sk", sk.clone())
                .update_expression("SET #st = :running, task_current_version = if_not_exists(task_current_version, :one) REMOVE pending_task_ids, stopped_task_ids")
                .condition_expression("#st = :starting AND task_id = :tid AND contains(pending_task_ids, :tid) AND NOT contains(stopped_task_ids, :tid)")
                .expression_attribute_names("#st", "status")
                .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
                .expression_attribute_values(":running", AttributeValue::S("running".to_string()))
                .expression_attribute_values(":one", AttributeValue::N("1".to_string()))
                .expression_attribute_values(":tid", AttributeValue::S(task_id.to_string()))
                .send()
                .await;
            match cas_result(res, (), ()) {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 0 => {
                    tracing::warn!(user_id, bot_id, task_id, error = %e, "retrying the claim settle after attach");
                    attempt += 1;
                }
                Err(e) => {
                    tracing::warn!(user_id, bot_id, task_id, error = %e, "claim settle after attach failed; the row stays starting");
                    return Ok(());
                }
            }
        }
    }

    async fn release_start(
        &self,
        user_id: &str,
        bot_id: &str,
        now: i64,
    ) -> Result<(), DomainError> {
        // Roll a held lock back to stopped when no task was launched. Conditional
        // on the row still being `starting` so a concurrent real observation wins.
        let res = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key(
                "sk",
                AttributeValue::S(BotECSTaskMetadata::construct_sk(bot_id)),
            )
            .update_expression("SET #st = :stopped, task_updated_at = :now, task_id = :empty REMOVE pending_task_ids, stopped_task_ids")
            .condition_expression("#st = :starting")
            .expression_attribute_names("#st", "status")
            .expression_attribute_values(":stopped", AttributeValue::S("stopped".to_string()))
            .expression_attribute_values(":starting", AttributeValue::S("starting".to_string()))
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .expression_attribute_values(":empty", AttributeValue::S(String::new()))
            .send()
            .await;

        cas_result(res, (), ())
    }
}

#[async_trait]
impl BotRepository for DynamoBotRepository {
    async fn find(&self, user_id: &str, bot_id: &str) -> Result<Option<Bot>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key("sk", AttributeValue::S(bot_id.to_string()))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        // Absent row -> Ok(None); a present-but-unparseable row is a CorruptRecord
        // fault, never collapsed into None, so "bot does not exist" stays distinct
        // from "the row is corrupt" and from "the read failed".
        match result.item() {
            None => Ok(None),
            Some(item) => parse_bot_row(item, user_id).map(Some),
        }
    }

    async fn find_consistent(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<Bot>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key("sk", AttributeValue::S(bot_id.to_string()))
            .consistent_read(true)
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        match result.item() {
            None => Ok(None),
            Some(item) => parse_bot_row(item, user_id).map(Some),
        }
    }

    async fn save(&self, bot: &Bot) -> Result<(), DomainError> {
        let bot_item = BotItem::from_domain(bot);
        let item = bot_item.to_item();

        self.client
            .put_item()
            .table_name(&self.table_name)
            .set_item(Some(item))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))?;

        Ok(())
    }

    async fn find_by_user_id(&self, user_id: &str) -> Result<Vec<Bot>, DomainError> {
        let pk_value = BotItem::construct_pk(user_id);

        let output = self
            .client
            .query()
            .table_name(&self.table_name)
            .key_condition_expression("pk = :pk")
            .expression_attribute_values(":pk", AttributeValue::S(pk_value))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB query failed", e))?;

        // The query returns the whole partition, which mixes bot rows with the
        // `<kind>#` rows kept beside them; those are skipped. Among the rows that
        // SHOULD be bots, a single unparseable one fails the whole list rather
        // than silently dropping out of it — a partial list that looks complete
        // is the same swallowed-fault trap as a collapsed `None`
        // (docs/conventions.md § Error Handling).
        output
            .items()
            .iter()
            .filter(|item| is_bot_row(item))
            .map(|item| parse_bot_row(item, user_id))
            .collect()
    }

    async fn delete(&self, user_id: &str, bot_id: &str) -> Result<(), DomainError> {
        let pk_value = BotItem::construct_pk(user_id);

        self.client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(pk_value))
            .key("sk", AttributeValue::S(bot_id.to_string()))
            .send()
            .await
            .map_err(|e| sdk_err("Failed to delete bot", e))?;

        Ok(())
    }
}

#[async_trait]
impl ConfigSwitchRepository for DynamoBotRepository {
    async fn record(&self, event: &ConfigSwitchEvent) -> Result<(), DomainError> {
        // Append-only: each event has a distinct sort key (…#<applied_at>), so an
        // unconditional put adds to the timeline rather than overwriting it.
        let item = ConfigSwitchItem::from_domain(event).to_item();

        self.client
            .put_item()
            .table_name(&self.table_name)
            .set_item(Some(item))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))?;

        Ok(())
    }

    async fn list_for_bot(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Vec<ConfigSwitchEvent>, DomainError> {
        let output = self
            .client
            .query()
            .table_name(&self.table_name)
            .key_condition_expression("pk = :pk AND begins_with(sk, :prefix)")
            .expression_attribute_values(":pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .expression_attribute_values(
                ":prefix",
                AttributeValue::S(ConfigSwitchItem::sk_prefix_for_bot(bot_id)),
            )
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB query failed", e))?;

        // Every row under this prefix is a switch event; an unparseable one is a
        // CorruptRecord fault, never dropped, so a broken timeline fails loud
        // rather than reading back as a silently short one (docs/conventions.md
        // § Error Handling).
        let mut events = output
            .items()
            .iter()
            .map(|item| {
                ConfigSwitchItem::from_item(item)
                    .and_then(|ci| ci.to_domain())
                    .ok_or_else(|| {
                        DomainError::CorruptRecord(format!(
                            "config_switch row pk=user_id#{user_id} did not parse"
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;

        events.sort_by_key(|e| e.applied_at);
        Ok(events)
    }
}

/// Item shape: pk = identity#<provider>#<subject>, sk = profile.
///
/// Keyed by the identity rather than by the tenant, because that is the
/// direction a request arrives from: a token carries a subject and the tenant is
/// what has to be looked up. The reverse row a tenant lists its own links
/// through is a separate write.
const IDENTITY_PK_PREFIX: &str = "identity#";
const IDENTITY_SK: &str = "profile";

fn identity_pk(provider: &str, subject: &str) -> String {
    format!("{IDENTITY_PK_PREFIX}{provider}#{subject}")
}

/// Item shape: pk = link_ticket#<purpose>#<sha256(token)>, sk = ticket.
///
/// `expires_at` is also the table's TTL attribute, so a ticket nobody redeems
/// disappears on its own. TTL deletion is best-effort and can lag by hours,
/// which is why redemption checks the expiry itself rather than trusting the row
/// to be gone.
const LINK_TICKET_PK_PREFIX: &str = "link_ticket#";
const LINK_TICKET_SK: &str = "ticket";

fn link_ticket_pk(purpose: &str, token_hash: &str) -> String {
    format!("{LINK_TICKET_PK_PREFIX}{purpose}#{token_hash}")
}

/// Item shape: pk = user_id#<user_id>, sk = alert_confirmed#<alert id>.
const ALERT_CONFIRMED_SK_PREFIX: &str = "alert_confirmed#";

#[async_trait]
impl AlertConfirmationRepository for DynamoBotRepository {
    async fn confirmed(&self, user_id: &str) -> Result<HashSet<String>, DomainError> {
        let mut pages = self
            .client
            .query()
            .table_name(&self.table_name)
            .key_condition_expression("pk = :pk AND begins_with(sk, :prefix)")
            .expression_attribute_values(":pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .expression_attribute_values(
                ":prefix",
                AttributeValue::S(ALERT_CONFIRMED_SK_PREFIX.to_string()),
            )
            // The console reads the list again right after a confirmation.
            .consistent_read(true)
            .into_paginator()
            .items()
            .send();
        let mut ids = HashSet::new();
        while let Some(item) = pages.next().await {
            let item = item.map_err(|e| sdk_err("DynamoDB query failed", e))?;
            ids.extend(
                item.get("sk")
                    .and_then(|v| v.as_s().ok())
                    .and_then(|sk| sk.strip_prefix(ALERT_CONFIRMED_SK_PREFIX))
                    .map(str::to_string),
            );
        }
        Ok(ids)
    }

    async fn confirm(&self, user_id: &str, alert_id: &str, now: i64) -> Result<(), DomainError> {
        self.client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .item(
                "sk",
                AttributeValue::S(format!("{ALERT_CONFIRMED_SK_PREFIX}{alert_id}")),
            )
            .item("confirmed_at", AttributeValue::N(now.to_string()))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))?;
        Ok(())
    }
}

#[async_trait]
impl LinkTicketRepository for DynamoBotRepository {
    async fn issue(
        &self,
        purpose: &str,
        token_hash: &str,
        ticket: &LinkTicket,
        now: i64,
        expires_at: i64,
    ) -> Result<(), DomainError> {
        let mut request = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", AttributeValue::S(link_ticket_pk(purpose, token_hash)))
            .item("sk", AttributeValue::S(LINK_TICKET_SK.to_string()))
            .item("user_id", AttributeValue::S(ticket.user_id.clone()))
            .item("chat_id", AttributeValue::N(ticket.chat_id.to_string()))
            .item("created_at", AttributeValue::N(now.to_string()))
            .item("expires_at", AttributeValue::N(expires_at.to_string()))
            // Two tickets hashing alike would mean the same token was minted
            // twice; refusing is the only safe reading of that.
            .condition_expression("attribute_not_exists(pk)");

        if let Some(verifier) = &ticket.code_verifier {
            request = request.item("code_verifier", AttributeValue::S(verifier.clone()));
        }

        request
            .send()
            .await
            .map(|_| ())
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))
    }

    async fn redeem(
        &self,
        purpose: &str,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<LinkTicket>, DomainError> {
        // Delete and read in one step. A read-then-delete would let two arrivals
        // both see an unredeemed ticket; DynamoDB serializes conditional writes
        // per item, so exactly one of them gets the row back.
        let deleted = self
            .client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(link_ticket_pk(purpose, token_hash)))
            .key("sk", AttributeValue::S(LINK_TICKET_SK.to_string()))
            .condition_expression("attribute_exists(pk) AND expires_at > :now")
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .return_values(aws_sdk_dynamodb::types::ReturnValue::AllOld)
            .send()
            .await;

        let item = match deleted {
            Ok(output) => output.attributes,
            // Missing, already redeemed, or expired. All three are the same
            // answer to the caller, and distinguishing them would tell whoever
            // guessed the hash which guess was close.
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                return Ok(None);
            }
            Err(e) => return Err(sdk_err("DynamoDB delete_item failed", e)),
        };

        let Some(item) = item else {
            return Ok(None);
        };

        let user_id = item
            .get("user_id")
            .and_then(|v| v.as_s().ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DomainError::CorruptRecord("link ticket has no user_id".into()))?
            .to_string();

        Ok(Some(LinkTicket {
            user_id,
            chat_id: item
                .get("chat_id")
                .and_then(|v| v.as_n().ok())
                .and_then(|n| n.parse().ok())
                .unwrap_or_default(),
            code_verifier: item
                .get("code_verifier")
                .and_then(|v| v.as_s().ok())
                .map(String::from),
        }))
    }
}

#[async_trait]
impl IdentityRepository for DynamoBotRepository {
    async fn find_link(
        &self,
        provider: &str,
        subject: &str,
    ) -> Result<Option<LinkedIdentity>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            // Strongly consistent: an unlink has to take effect immediately.
            // Serving a revoked link from a stale replica would keep a removed
            // identity trading for as long as the replica lagged.
            .consistent_read(true)
            .key("pk", AttributeValue::S(identity_pk(provider, subject)))
            .key("sk", AttributeValue::S(IDENTITY_SK.to_string()))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        let Some(item) = result.item() else {
            return Ok(None);
        };

        let user_id = item
            .get("user_id")
            .and_then(|v| v.as_s().ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                DomainError::CorruptRecord(format!(
                    "identity row for {provider} subject has no user_id"
                ))
            })?
            .to_string();

        Ok(Some(LinkedIdentity {
            user_id,
            email: item
                .get("email")
                .and_then(|v| v.as_s().ok())
                .map(String::from),
            linked_at: item
                .get("linked_at")
                .and_then(|v| v.as_n().ok())
                .and_then(|n| n.parse().ok())
                .unwrap_or_default(),
        }))
    }

    async fn link(
        &self,
        provider: &str,
        subject: &str,
        identity: &LinkedIdentity,
    ) -> Result<LinkOutcome, DomainError> {
        let mut request = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", AttributeValue::S(identity_pk(provider, subject)))
            .item("sk", AttributeValue::S(IDENTITY_SK.to_string()))
            .item("user_id", AttributeValue::S(identity.user_id.clone()))
            .item(
                "linked_at",
                AttributeValue::N(identity.linked_at.to_string()),
            )
            // An identity names exactly one tenant. Re-linking to the same one is
            // how someone recovers from a flow that died after this write, so it
            // succeeds; a second tenant claiming it does not, because that would
            // be a takeover of the first tenant's bots.
            .condition_expression("attribute_not_exists(pk) OR user_id = :user_id")
            .expression_attribute_values(":user_id", AttributeValue::S(identity.user_id.clone()))
            // The row it replaced, so a repeat of a link that already succeeded
            // can be reported as such instead of as a fresh one.
            .return_values(aws_sdk_dynamodb::types::ReturnValue::AllOld);

        if let Some(email) = &identity.email {
            request = request.item("email", AttributeValue::S(email.clone()));
        }

        let outcome = match request.send().await {
            Ok(output) if output.attributes.is_some() => LinkOutcome::AlreadyLinked,
            Ok(_) => LinkOutcome::Linked,
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                // Refused, and nothing was written. The tenant's own listing is
                // only reached below, so a claim that lost leaves no trace
                // asserting a link it does not have.
                return Ok(LinkOutcome::ClaimedByAnother);
            }
            Err(e) => return Err(sdk_err("DynamoDB put_item failed", e)),
        };

        // The tenant's own listing, written second. A fault between the two
        // leaves a link that works but is not listed; re-linking is idempotent,
        // so a retry finishes the job.
        self.client
            .put_item()
            .table_name(&self.table_name)
            .item(
                "pk",
                AttributeValue::S(BotItem::construct_pk(&identity.user_id)),
            )
            .item(
                "sk",
                AttributeValue::S(format!("{IDENTITY_PK_PREFIX}{provider}#{subject}")),
            )
            .item(
                "linked_at",
                AttributeValue::N(identity.linked_at.to_string()),
            )
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB put_item failed", e))?;

        Ok(outcome)
    }

    async fn links_of(&self, user_id: &str) -> Result<Vec<(String, String)>, DomainError> {
        let result = self
            .client
            .query()
            .table_name(&self.table_name)
            .key_condition_expression("pk = :pk AND begins_with(sk, :prefix)")
            .expression_attribute_values(":pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .expression_attribute_values(
                ":prefix",
                AttributeValue::S(IDENTITY_PK_PREFIX.to_string()),
            )
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB query failed", e))?;

        Ok(result
            .items()
            .iter()
            .filter_map(|item| item.get("sk").and_then(|v| v.as_s().ok()))
            .filter_map(|sk| sk.strip_prefix(IDENTITY_PK_PREFIX))
            // `provider#subject`, and a subject may itself contain `#`, so the
            // split takes only the first one.
            .filter_map(|rest| rest.split_once('#'))
            .map(|(provider, subject)| (provider.to_string(), subject.to_string()))
            .collect())
    }

    async fn unlink(
        &self,
        provider: &str,
        subject: &str,
        user_id: &str,
    ) -> Result<bool, DomainError> {
        // The identity row first: it is the one that grants access, so a fault
        // between the two leaves only an unusable listing, which the next unlink
        // clears. The condition is what scopes this to the tenant's own — a
        // delete on someone else's link fails rather than succeeding quietly.
        let deleted = self
            .client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(identity_pk(provider, subject)))
            .key("sk", AttributeValue::S(IDENTITY_SK.to_string()))
            .condition_expression("user_id = :user_id")
            .expression_attribute_values(":user_id", AttributeValue::S(user_id.to_string()))
            .send()
            .await;

        match deleted {
            Ok(_) => {}
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                return Ok(false);
            }
            Err(e) => return Err(sdk_err("DynamoDB delete_item failed", e)),
        }

        self.client
            .delete_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(BotItem::construct_pk(user_id)))
            .key(
                "sk",
                AttributeValue::S(format!("{IDENTITY_PK_PREFIX}{provider}#{subject}")),
            )
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB delete_item failed", e))?;

        Ok(true)
    }
}

/// Item shape: pk = user#<user_id>, sk = profile.
///
/// Its own partition prefix, distinct from the tenant's `user_id#` partition,
/// so neither `find_by_user_id` nor the table-wide scan ever meets it: the row
/// is not a bot and must not be parsed as one.
const USER_PK_PREFIX: &str = "user#";
const USER_SK: &str = "profile";

fn user_pk(user_id: &str) -> String {
    format!("{USER_PK_PREFIX}{user_id}")
}

fn parse_user_row(
    item: &HashMap<String, AttributeValue>,
    user_id: &str,
) -> Result<User, DomainError> {
    let number = |key: &str| -> Option<i64> {
        item.get(key)
            .and_then(|v| v.as_n().ok())
            .and_then(|n| n.parse().ok())
    };
    let vip_level = number("vip_level")
        .and_then(|n| u8::try_from(n).ok())
        .ok_or_else(|| {
            DomainError::CorruptRecord(format!("user row for {user_id} has no vip_level"))
        })?;
    let status = item
        .get("status")
        .and_then(|v| v.as_s().ok())
        .and_then(|s| UserStatus::parse(s))
        .ok_or_else(|| {
            DomainError::CorruptRecord(format!("user row for {user_id} has an unknown status"))
        })?;
    // Absent on every row written before the attribute existed and on every
    // member. An unknown value reads as member and is logged: a bad role must
    // not lock the account out the way a bad status would.
    let role = match item.get("role").and_then(|v| v.as_s().ok()) {
        None => Role::Member,
        Some(s) => Role::parse(s).unwrap_or_else(|| {
            tracing::warn!(user_id, role = %s, "unknown role on the account row; read as member");
            Role::Member
        }),
    };
    Ok(User {
        id: user_id.to_string(),
        vip_level,
        status,
        role,
        email: item
            .get("email")
            .and_then(|v| v.as_s().ok())
            .map(String::from),
        created_at: number("created_at").unwrap_or_default(),
        updated_at: number("updated_at").unwrap_or_default(),
    })
}

#[async_trait]
impl UserRepository for DynamoBotRepository {
    async fn find_user(&self, user_id: &str) -> Result<Option<User>, DomainError> {
        let result = self
            .client
            .get_item()
            .table_name(&self.table_name)
            // Strongly consistent for the same reason an identity lookup is: a
            // suspension has to hold on the next request, not once a replica
            // catches up.
            .consistent_read(true)
            .key("pk", AttributeValue::S(user_pk(user_id)))
            .key("sk", AttributeValue::S(USER_SK.to_string()))
            .send()
            .await
            .map_err(|e| sdk_err("DynamoDB get_item failed", e))?;

        match result.item() {
            Some(item) => parse_user_row(item, user_id).map(Some),
            None => Ok(None),
        }
    }

    async fn create_user(&self, user: &User) -> Result<bool, DomainError> {
        let mut request = self
            .client
            .put_item()
            .table_name(&self.table_name)
            .item("pk", AttributeValue::S(user_pk(&user.id)))
            .item("sk", AttributeValue::S(USER_SK.to_string()))
            .item("vip_level", AttributeValue::N(user.vip_level.to_string()))
            .item(
                "status",
                AttributeValue::S(user.status.as_str().to_string()),
            )
            .item("created_at", AttributeValue::N(user.created_at.to_string()))
            .item("updated_at", AttributeValue::N(user.updated_at.to_string()))
            .condition_expression("attribute_not_exists(pk)");
        if let Some(email) = &user.email {
            request = request.item("email", AttributeValue::S(email.clone()));
        }
        if user.role != Role::Member {
            request = request.item("role", AttributeValue::S(user.role.as_str().to_string()));
        }

        match request.send().await {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(sdk_err("DynamoDB put_item failed", e)),
        }
    }

    async fn set_vip_level(&self, user_id: &str, level: u8, now: i64) -> Result<bool, DomainError> {
        self.update_user_field(
            user_id,
            "vip_level",
            AttributeValue::N(level.to_string()),
            now,
        )
        .await
    }

    async fn set_role(&self, user_id: &str, role: Role, now: i64) -> Result<bool, DomainError> {
        self.update_user_field(
            user_id,
            "role",
            AttributeValue::S(role.as_str().to_string()),
            now,
        )
        .await
    }

    async fn set_status(
        &self,
        user_id: &str,
        status: UserStatus,
        now: i64,
    ) -> Result<bool, DomainError> {
        self.update_user_field(
            user_id,
            "status",
            AttributeValue::S(status.as_str().to_string()),
            now,
        )
        .await
    }
}

impl DynamoBotRepository {
    /// One attribute of the user row, refusing to conjure the row: an update
    /// on a missing account would otherwise create a half-formed one that the
    /// next read reports as corrupt.
    async fn update_user_field(
        &self,
        user_id: &str,
        field: &str,
        value: AttributeValue,
        now: i64,
    ) -> Result<bool, DomainError> {
        let result = self
            .client
            .update_item()
            .table_name(&self.table_name)
            .key("pk", AttributeValue::S(user_pk(user_id)))
            .key("sk", AttributeValue::S(USER_SK.to_string()))
            .update_expression("SET #f = :v, updated_at = :now")
            .condition_expression("attribute_exists(pk)")
            .expression_attribute_names("#f", field)
            .expression_attribute_values(":v", value)
            .expression_attribute_values(":now", AttributeValue::N(now.to_string()))
            .send()
            .await;

        match result {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(err))
                if err.err().is_conditional_check_failed_exception() =>
            {
                Ok(false)
            }
            Err(e) => Err(sdk_err("DynamoDB update_item failed", e)),
        }
    }
}

#[cfg(test)]
mod bot_item_tests {
    use super::*;

    fn legacy_item() -> HashMap<String, AttributeValue> {
        HashMap::from([
            ("pk".to_string(), AttributeValue::S("user_id#u1".into())),
            ("sk".to_string(), AttributeValue::S("b1".into())),
            ("exchange".to_string(), AttributeValue::S("bybit".into())),
            ("name".to_string(), AttributeValue::S("b1".into())),
            ("api_key".to_string(), AttributeValue::S("ak".into())),
            ("secret_key".to_string(), AttributeValue::S("sk".into())),
            ("enabled".to_string(), AttributeValue::Bool(true)),
            ("created_at".to_string(), AttributeValue::N("1".into())),
            ("updated_at".to_string(), AttributeValue::N("2".into())),
        ])
    }

    #[test]
    fn row_without_runtime_reads_as_python() {
        let bot = parse_bot_row(&legacy_item(), "u1").unwrap();
        assert_eq!(bot.runtime, Runtime::Py);
        assert_eq!(bot.user_id, "u1");
        assert!(bot.enabled);
    }

    #[test]
    fn runtime_attribute_round_trips() {
        let mut item = legacy_item();
        item.insert("runtime".to_string(), AttributeValue::S("rs".into()));
        let bot = parse_bot_row(&item, "u1").unwrap();
        assert_eq!(bot.runtime, Runtime::Rs);

        let written = BotItem::from_domain(&bot).to_item();
        assert_eq!(
            written.get("runtime"),
            Some(&AttributeValue::S("rs".into()))
        );
    }

    #[test]
    fn unknown_runtime_value_is_a_corrupt_record() {
        let mut item = legacy_item();
        item.insert("runtime".to_string(), AttributeValue::S("go".into()));
        let err = parse_bot_row(&item, "u1").unwrap_err();
        assert!(matches!(err, DomainError::CorruptRecord(_)), "{err}");
    }
}
