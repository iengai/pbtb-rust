//! The REST surface the web console drives, through the same edge the Lambda
//! runs.
//!
//! What is asserted here is what a browser-facing API on a trading account gets
//! wrong: that nothing answers without the bearer, that a token's scope is
//! honoured, that a bot in another tenant is indistinguishable from none, that
//! the routes which accept exchange keys store them and never return them,
//! and that no route hands out a strategy's parameters, but for the rules of
//! the operator's own spike bots and what a template changes of its parent, to
//! the operator alone.

mod common;

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use common::oauth::FakeIssuer;
use common::telegram::STRANGER_ID;
use common::{BOT_USERNAME, Harness, NOW, RESOURCE};
use http::{Request, Response, StatusCode, header};
use pbtb_rust::domain::bot::{Bot, BotRepository};
use pbtb_rust::domain::botconfig::{BotConfig, BotConfigRepository};
use pbtb_rust::domain::configswitch::ConfigSwitchEvent;
use pbtb_rust::domain::configtemplate::ConfigTemplate;
use pbtb_rust::domain::engine::Runtime;
use pbtb_rust::domain::exchange::Exchange;
use pbtb_rust::domain::identity::{IdentityRepository, PROVIDER_TELEGRAM};
use pbtb_rust::domain::kline::{Kline, KlineInterval};
use pbtb_rust::domain::livefill::{LiveHistory, PeriodTotals};
use pbtb_rust::domain::markettrend::{DAY_SECS, MarketTrend, Spell};
use pbtb_rust::domain::paperfill::{
    AccountOrder, PaperAccount, PaperFill, PaperPosition, PaperTotals,
};
use pbtb_rust::domain::runtime::{BotRuntime, RuntimePhase};
use pbtb_rust::domain::ticker::{Funding, Ticker};
use pbtb_rust::domain::user::Role;
use pbtb_rust::interface::mcp::{AuthError, Principal, TokenVerifier};
use pbtb_rust::usecase::{BindOutcome, BindTelegramUseCase};
use serde_json::{Value, json};

const TOKEN: &str = "a-shared-bearer";
const USER: &str = "5351347639";
const SOMEONE_ELSE: &str = "4000000001";

macro_rules! harness {
    () => {
        match Harness::start().await {
            Some(h) => h,
            None => return,
        }
    };
}

fn request(method: &str, path: &str, auth: Option<&str>, body: Option<Value>) -> Request<Bytes> {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("{}api/v1{path}", RESOURCE))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = auth {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    request
        .body(body.map(|b| Bytes::from(b.to_string())).unwrap_or_default())
        .expect("a valid request")
}

fn get(path: &str) -> Request<Bytes> {
    request("GET", path, Some(TOKEN), None)
}

fn body(response: &Response<Bytes>) -> Value {
    serde_json::from_slice(response.body()).unwrap_or_else(|e| {
        panic!(
            "expected a json body, got {:?}: {e}",
            String::from_utf8_lossy(response.body())
        )
    })
}

fn a_bot(user_id: &str, name: &str) -> Bot {
    Bot::create(
        user_id.to_string(),
        Exchange::Bybit,
        name.to_string(),
        "key-of-the-bot".to_string(),
        "secret-of-the-bot".to_string(),
        NOW,
    )
}

/// A verifier handing out one fixed principal: the way to test what a token
/// with fewer scopes, or another tenant, can reach.
struct Fixed(Principal);

#[async_trait]
impl TokenVerifier for Fixed {
    async fn verify(&self, bearer: &str) -> Result<Principal, AuthError> {
        if bearer == TOKEN {
            Ok(self.0.clone())
        } else {
            Err(AuthError::Unauthenticated("wrong".into()))
        }
    }
}

fn read_only(user_id: &str) -> Arc<dyn TokenVerifier> {
    Arc::new(Fixed(Principal {
        user_id: user_id.to_string(),
        scopes: HashSet::from(["bots:read".to_string()]),
        vip_level: 0,
        role: Role::Member,
    }))
}

/// Both scopes at a given level, as a member: the way to test what a level
/// may do.
fn at_level(user_id: &str, vip_level: u8) -> Arc<dyn TokenVerifier> {
    Arc::new(Fixed(Principal {
        user_id: user_id.to_string(),
        scopes: HashSet::from(["bots:read".to_string(), "bots:write".to_string()]),
        vip_level,
        role: Role::Member,
    }))
}

// ---------------------------------------------------------------- the edge

#[tokio::test]
async fn nothing_answers_without_a_bearer() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    for path in [
        "/me",
        "/overview",
        "/accounts",
        "/market/klines?symbol=SOLUSDT&interval=15",
        "/market/ticker?symbol=SOLUSDT",
        "/alerts",
        "/bots",
        "/templates",
        "/bots/x",
    ] {
        let response = api.handle(request("GET", path, None, None)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert!(
            response.headers().contains_key(header::WWW_AUTHENTICATE),
            "{path}: a 401 that does not name the scheme leaves the client guessing"
        );
    }
}

#[tokio::test]
async fn an_unknown_route_is_a_404_only_once_authenticated() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    let anonymous = api.handle(request("GET", "/nothing", None, None)).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let known = api.handle(get("/nothing")).await;
    assert_eq!(known.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn risk_level_and_unstuck_are_not_routes() {
    let h = harness!();
    let bot = a_bot(USER, "abot");
    h.given_bot(bot.clone()).await;
    let api = h.http_api(TOKEN);

    let risk = api
        .handle(request(
            "PUT",
            &format!("/bots/{}/risk", bot.id),
            Some(TOKEN),
            Some(json!({ "long": 3.0, "short": 1.5 })),
        ))
        .await;
    assert_eq!(risk.status(), StatusCode::NOT_FOUND);

    let unstuck = api
        .handle(request(
            "POST",
            &format!("/bots/{}/unstuck", bot.id),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(unstuck.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_read_only_token_can_look_but_not_touch() {
    let h = harness!();
    h.given_bot(a_bot(USER, "abot")).await;
    let api = h.http_api_with(read_only(USER));

    let listing = api.handle(get("/bots")).await;
    assert_eq!(listing.status(), StatusCode::OK);
    let id = body(&listing)["bots"][0]["bot_id"]
        .as_str()
        .expect("the seeded bot")
        .to_string();

    let start = api
        .handle(request(
            "POST",
            &format!("/bots/{id}/start"),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(start.status(), StatusCode::FORBIDDEN);
    let challenge = start
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        challenge.contains("insufficient_scope") && challenge.contains("bots:write"),
        "the client should learn which scope to ask for: {challenge}"
    );
    assert!(
        h.ecs.launches().is_empty(),
        "a refused start must not have reached ECS"
    );
}

// ---------------------------------------------------------------- tenancy

#[tokio::test]
async fn another_tenants_bot_is_indistinguishable_from_none() {
    let h = harness!();
    h.given_bot(a_bot(SOMEONE_ELSE, "theirs")).await;
    let their_id = a_bot(SOMEONE_ELSE, "theirs").id;
    let api = h.http_api(TOKEN);

    let listing = api.handle(get("/bots")).await;
    assert_eq!(body(&listing)["bots"], json!([]));

    let detail = api.handle(get(&format!("/bots/{their_id}"))).await;
    let missing = api.handle(get("/bots/no-such-bot")).await;
    assert_eq!(detail.status(), StatusCode::NOT_FOUND);
    assert_eq!(detail.body(), missing.body());

    let stop = api
        .handle(request(
            "POST",
            &format!("/bots/{their_id}/stop"),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(stop.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn restart_stops_the_task_and_leaves_the_bot_enabled() {
    let h = harness!();
    let bot = a_bot(USER, "alpha");
    h.given_bot(bot.clone()).await;
    h.configs.put(
        pbtb_rust::domain::botconfig::BotConfig::from_template(
            USER.to_string(),
            bot.id.clone(),
            &a_template("v7-template"),
            NOW,
        )
        .expect("a config from the template"),
    );
    let api = h.http_api(TOKEN);

    let start = api
        .handle(request(
            "POST",
            &format!("/bots/{}/start", bot.id),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(start.status(), StatusCode::OK);

    let restart = api
        .handle(request(
            "POST",
            &format!("/bots/{}/restart", bot.id),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(
        restart.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(restart.body())
    );
    assert_eq!(body(&restart)["status"], json!("restarting"));
    assert_eq!(body(&restart)["task_id"], json!("task-1"));

    let stops = h.ecs.stops();
    assert_eq!(stops.len(), 1);
    assert_eq!(stops[0].2, pbtb_rust::usecase::RESTART_REASON);
    assert_eq!(h.ecs.launches().len(), 1, "the relaunch is the Lambda's");
    let stored = pbtb_rust::domain::bot::BotRepository::find(h.bots.as_ref(), USER, &bot.id)
        .await
        .expect("read")
        .expect("the bot");
    assert!(stored.enabled, "a restart keeps desired state ON");

    // While the task winds down a second restart is a 409 the console may retry.
    let again = api
        .handle(request(
            "POST",
            &format!("/bots/{}/restart", bot.id),
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(again.status(), StatusCode::CONFLICT);
    assert_eq!(body(&again)["status"], json!("stopping"));
    assert_eq!(body(&again)["retry"], json!(true));
    assert_eq!(
        h.ecs.stops().len(),
        1,
        "a winding-down task is not stopped twice"
    );
}

// ---------------------------------------------------------------- bots

#[tokio::test]
async fn adding_a_bot_stores_the_keys_and_returns_none_of_them() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    let created = api
        .handle(request(
            "POST",
            "/bots",
            Some(TOKEN),
            Some(json!({
                "name": "newbot",
                "api_key": "AKIA-the-key",
                "secret_key": "the-secret",
            })),
        ))
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(created.body())
    );
    let created = body(&created);
    assert_eq!(created["status"], json!("added"));
    let id = created["bot"]["bot_id"]
        .as_str()
        .expect("an id")
        .to_string();

    let stored = h
        .api_keys
        .get(USER, &id)
        .expect("the keys took the storage path");
    assert_eq!(
        stored,
        ("AKIA-the-key".to_string(), "the-secret".to_string())
    );

    // The keys are in the store and nowhere in any answer.
    for path in ["/bots", &format!("/bots/{id}")] {
        let text = String::from_utf8_lossy(api.handle(get(path)).await.body()).to_string();
        assert!(!text.contains("AKIA-the-key"), "{path} leaked the api key");
        assert!(!text.contains("the-secret"), "{path} leaked the secret");
    }
}

#[tokio::test]
async fn a_hyperliquid_bot_is_added_with_an_address_and_an_api_wallet_key() {
    let h = harness!();
    let api = h.http_api(TOKEN);
    // A published development key: known to everyone, guarding nothing.
    let agent = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
    let account = "0x1111111111111111111111111111111111111111";
    let add = |exchange: &str, key: &str| {
        request(
            "POST",
            "/bots",
            Some(TOKEN),
            Some(json!({
                "name": "hl",
                "exchange": exchange,
                "api_key": account,
                "secret_key": key,
            })),
        )
    };

    let unknown = api.handle(add("binance", agent)).await;
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    let malformed = api.handle(add("hyperliquid", "the-secret")).await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let text = String::from_utf8_lossy(malformed.body()).to_string();
    assert!(text.contains("64 hex"), "{text}");
    assert!(
        !text.contains("the-secret"),
        "the refusal echoes no secret: {text}"
    );
    assert_eq!(
        h.api_keys.get(USER, "hl"),
        None,
        "a refused add writes nothing"
    );

    let created = api.handle(add("hyperliquid", agent)).await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(created.body())
    );
    assert_eq!(body(&created)["bot"]["exchange"], json!("hyperliquid"));
    assert_eq!(
        h.api_keys.get(USER, "hl"),
        Some((account.to_string(), agent.to_string()))
    );
    let listed = String::from_utf8_lossy(api.handle(get("/bots")).await.body()).to_string();
    assert!(!listed.contains(&agent[2..]), "the listing leaked the key");
}

#[tokio::test]
async fn a_same_name_add_is_refused_until_the_caller_says_overwrite() {
    let h = harness!();
    h.given_bot(a_bot(USER, "abot")).await;
    let api = h.http_api(TOKEN);
    let add = |overwrite: bool| {
        request(
            "POST",
            "/bots",
            Some(TOKEN),
            Some(json!({
                "name": "abot",
                "api_key": "rotated-key",
                "secret_key": "rotated-secret",
                "overwrite": overwrite,
            })),
        )
    };

    let refused = api.handle(add(false)).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(body(&refused)["status"], json!("already_exists"));
    let id = a_bot(USER, "abot").id;
    assert_eq!(
        h.api_keys.get(USER, &id),
        None,
        "a refused add must write nothing"
    );

    let overwritten = api.handle(add(true)).await;
    assert_eq!(overwritten.status(), StatusCode::OK);
    assert_eq!(body(&overwritten)["status"], json!("overwritten"));
    assert_eq!(
        h.api_keys.get(USER, &id),
        Some(("rotated-key".to_string(), "rotated-secret".to_string()))
    );
}

#[tokio::test]
async fn deleting_needs_the_id_named_twice() {
    let h = harness!();
    let bot = a_bot(USER, "abot");
    h.given_bot(bot.clone()).await;
    let api = h.http_api(TOKEN);
    let path = format!("/bots/{}", bot.id);

    let unconfirmed = api
        .handle(request("DELETE", &path, Some(TOKEN), Some(json!({}))))
        .await;
    assert_eq!(unconfirmed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(api.handle(get(&path)).await.status(), StatusCode::OK);

    let confirmed = api
        .handle(request(
            "DELETE",
            &path,
            Some(TOKEN),
            Some(json!({ "confirm": bot.id })),
        ))
        .await;
    assert_eq!(confirmed.status(), StatusCode::OK);
    assert_eq!(api.handle(get(&path)).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_start_claims_the_same_lock_a_button_does() {
    let h = harness!();
    let bot = a_bot(USER, "abot");
    h.given_bot(bot.clone()).await;
    h.configs.put(
        pbtb_rust::domain::botconfig::BotConfig::from_template(
            USER.to_string(),
            bot.id.clone(),
            &a_template("v7-template"),
            NOW,
        )
        .expect("a config from the template"),
    );
    let api = h.http_api(TOKEN);
    let start = || {
        request(
            "POST",
            &format!("/bots/{}/start", bot.id),
            Some(TOKEN),
            None,
        )
    };

    let first = api.handle(start()).await;
    assert_eq!(
        first.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(first.body())
    );
    assert_eq!(body(&first)["status"], json!("started"));

    let second = api.handle(start()).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert_ne!(
        body(&second)["status"],
        json!("started"),
        "a second start while a task is up must launch nothing"
    );
    assert_eq!(h.ecs.launches().len(), 1);
}

#[tokio::test]
async fn the_bot_detail_describes_the_config_without_dumping_it() {
    let h = harness!();
    let bot = a_bot(USER, "abot");
    h.given_bot(bot.clone()).await;
    h.configs.put(
        pbtb_rust::domain::botconfig::BotConfig::from_template(
            USER.to_string(),
            bot.id.clone(),
            &a_template("v7-template"),
            NOW,
        )
        .expect("a config from the template"),
    );
    let api = h.http_api(TOKEN);

    let detail = api.handle(get(&format!("/bots/{}", bot.id))).await;
    assert_eq!(detail.status(), StatusCode::OK);
    let detail = body(&detail);
    assert_eq!(detail["config"]["template_name"], json!("v7-template"));
    assert_eq!(detail["config"]["sides"]["long"], json!(true));
    assert_eq!(detail["config"]["coins"]["long"], json!(["XRP"]));
    assert_eq!(
        detail["config"]["exposure_caps"],
        json!([{ "side": "long", "limit": 1.5, "usdt": null, "implied": false }])
    );
    // The strategy's parameters are the whole value of a template and never
    // leave the server: no `bot` section, no grid or trailing values.
    let text = detail.to_string();
    assert!(
        !text.contains("entry_grid_spacing") && !text.contains("\"bot\""),
        "the detail leaked strategy parameters: {text}"
    );
}

// ---------------------------------------------------------------- return curves

#[tokio::test]
async fn a_return_curve_is_read_under_the_callers_own_tenant() {
    let h = harness!();
    h.given_bot(a_bot(USER, "abot")).await;
    h.given_bot(a_bot(USER, "quiet")).await;
    h.given_bot(a_bot(SOMEONE_ELSE, "abot")).await;
    let mine = json!({ "id": "abot", "name": "abot", "points": [{ "ts": 1, "index": 100.0 }] });
    h.curves.put(USER, "abot", mine.clone());
    h.curves.put(
        SOMEONE_ELSE,
        "abot",
        json!({ "id": "abot", "name": "THEIRS" }),
    );
    let api = h.http_api(TOKEN);

    let curve = api.handle(get("/bots/abot/returns")).await;
    assert_eq!(curve.status(), StatusCode::OK);
    assert_eq!(
        body(&curve),
        mine,
        "the series comes back as the collector wrote it, and it is the caller's"
    );

    let none_yet = api.handle(get("/bots/quiet/returns")).await;
    assert_eq!(
        none_yet.status(),
        StatusCode::NOT_FOUND,
        "a bot the collector has not written is an absence, not a fault"
    );

    let not_mine = api.handle(get("/bots/no-such/returns")).await;
    assert_eq!(not_mine.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_overview_carries_each_bots_config_and_curve_for_the_caller_alone() {
    let h = harness!();
    h.given_bot(a_bot(USER, "abot")).await;
    h.configs.put(
        pbtb_rust::domain::botconfig::BotConfig::from_template(
            USER.to_string(),
            "abot".to_string(),
            &a_template("v7-template"),
            NOW,
        )
        .expect("a config from the template"),
    );
    h.given_bot(a_bot(USER, "quiet")).await;
    h.given_bot(a_bot(SOMEONE_ELSE, "theirs")).await;
    let curve = json!({ "id": "abot", "points": [{ "ts": 1, "index": 100.0 }] });
    h.curves.put(USER, "abot", curve.clone());
    h.curves
        .put(SOMEONE_ELSE, "theirs", json!({ "id": "theirs" }));
    let api = h.http_api(TOKEN);

    let response = api.handle(get("/overview")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let overview = body(&response);
    let listing = body(&api.handle(get("/bots")).await);
    let detail = body(&api.handle(get("/bots/abot")).await);

    let rows = overview["bots"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "the caller's bots, and no one else's");
    for (row, listed) in rows.iter().zip(listing["bots"].as_array().unwrap()) {
        for (key, value) in listed.as_object().unwrap() {
            assert_eq!(&row[key], value, "{key} reads as the listing has it");
        }
    }
    let row = |id: &str| rows.iter().find(|r| r["bot_id"] == id).unwrap();
    assert_eq!(row("abot")["returns"], curve);
    assert!(row("abot")["config"].is_object());
    assert_eq!(row("abot")["config"], detail["config"]);
    assert_eq!(row("quiet")["returns"], Value::Null);
    assert_eq!(row("quiet")["config"], Value::Null);

    let text = overview.to_string();
    assert!(
        !text.contains("entry_grid_spacing")
            && !text.contains("\"bot\"")
            && !text.contains("secret-of-the-bot")
            && !text.contains("key-of-the-bot"),
        "the overview leaked: {text}"
    );
}

// ---------------------------------------------------------------- paper fills

fn a_paper_bot(user_id: &str, name: &str) -> Bot {
    Bot::create(
        user_id.to_string(),
        Exchange::Bybit,
        name.to_string(),
        "paper".to_string(),
        "1000".to_string(),
        NOW,
    )
}

/// `given` on a new live bot, unless it names an existing one.
fn go_live(bot_id: &str, given: Value) -> Request<Bytes> {
    let mut given = given;
    let existing = given.get("bot_id").is_some();
    for (field, value) in [
        ("name", "live"),
        ("api_key", "AKIA-live"),
        ("secret_key", "live-secret"),
    ] {
        if !existing && given.get(field).is_none() {
            given[field] = json!(value);
        }
    }
    request(
        "POST",
        &format!("/bots/{bot_id}/go-live"),
        Some(TOKEN),
        Some(given),
    )
}

fn put_config(h: &Harness, bot: &Bot, config_data: Value) {
    let mut template = a_template("tpl");
    template.config_data = config_data;
    h.configs.put(
        BotConfig::from_template(bot.user_id.clone(), bot.id.clone(), &template, NOW)
            .expect("a config from the template"),
    );
}

#[tokio::test]
async fn going_live_copies_the_paper_bot_and_starts_nothing() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    h.given_bot(paper.clone()).await;
    let mut edited = a_template("tpl").config_data;
    edited["live"]["forced_mode_short"] = json!("");
    put_config(&h, &paper, edited.clone());
    let api = h.http_api(TOKEN);

    let created = api.handle(go_live("pp", json!({}))).await;
    let text = String::from_utf8_lossy(created.body()).to_string();
    assert_eq!(created.status(), StatusCode::CREATED, "{text}");
    assert!(!text.contains("AKIA-live") && !text.contains("live-secret"));
    let created = body(&created);
    assert_eq!(created["status"], json!("created"));
    assert_eq!(created["bot"]["bot_id"], json!("live"));
    assert_eq!(created["bot"]["paper"], json!(false));
    assert_eq!(created["bot"]["enabled"], json!(false));

    assert_eq!(
        h.api_keys.get(USER, "live"),
        Some(("AKIA-live".to_string(), "live-secret".to_string()))
    );
    let copied = h.configs.get(USER, "live").await.expect("a config");
    edited["live"]["user"] = json!("live");
    assert_eq!(copied.config_data, edited, "the paper bot's own edits too");
    assert!(h.ecs.launches().is_empty(), "real money starts with a Run");

    let source = BotRepository::find(h.bots.as_ref(), USER, "pp")
        .await
        .expect("read")
        .expect("the paper bot stays");
    assert!(source.is_paper());
    let kept = h.configs.get(USER, "pp").await.expect("its config");
    assert_eq!(kept.config_data["live"]["user"], json!("pp"));
}

#[tokio::test]
async fn going_live_is_refused_before_anything_is_written() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    h.given_bot(paper.clone()).await;
    h.given_bot(a_paper_bot(USER, "bare")).await;
    h.given_bot(a_bot(USER, "real")).await;
    let mut renamed = a_bot(USER, "renamed");
    renamed.id = "452425891".into();
    renamed.api_key = "another-key".into();
    h.given_bot(renamed).await;
    h.given_bot(a_paper_bot(SOMEONE_ELSE, "theirs")).await;
    put_config(&h, &paper, a_template("tpl").config_data);
    let api = h.http_api(TOKEN);

    for (source, given, status) in [
        ("theirs", json!({}), StatusCode::NOT_FOUND),
        ("real", json!({}), StatusCode::CONFLICT),
        ("pp", json!({ "name": "real" }), StatusCode::CONFLICT),
        ("pp", json!({ "name": "452425891" }), StatusCode::CONFLICT),
        ("pp", json!({ "name": "a#b" }), StatusCode::BAD_REQUEST),
        (
            "pp",
            json!({ "api_key": " paper " }),
            StatusCode::BAD_REQUEST,
        ),
        ("pp", json!({ "secret_key": " " }), StatusCode::BAD_REQUEST),
        (
            "pp",
            json!({ "api_key": "key-of-the-bot" }),
            StatusCode::BAD_REQUEST,
        ),
        ("pp", json!({ "leverage": 5 }), StatusCode::BAD_REQUEST),
        ("bare", json!({}), StatusCode::BAD_REQUEST),
    ] {
        let label = format!("{source} {given}");
        let refused = api.handle(go_live(source, given)).await;
        assert_eq!(refused.status(), status, "{label}");
        if label.contains(" paper ") {
            let text = String::from_utf8_lossy(refused.body()).to_string();
            assert!(text.contains("paper key"), "{text}");
        }
    }
    assert_eq!(h.api_keys.get(USER, "live"), None);
    assert!(h.configs.get(USER, "live").await.is_err());
    assert!(h.configs.get(USER, "452425891").await.is_err());

    let read_only = h.http_api_with(read_only(USER));
    let refused = read_only.handle(go_live("pp", json!({}))).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

async fn seen(h: &Harness, runtime: &BotRuntime) {
    use pbtb_rust::domain::runtime::BotRuntimeRepository;
    h.bots.record(runtime).await.expect("seed the runtime");
}

#[tokio::test]
async fn going_live_on_an_existing_bot_keeps_its_key_and_leaves_it_off() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    h.given_bot(paper.clone()).await;
    let mut old = a_bot(USER, "old");
    old.enabled = true;
    old.runtime = Runtime::Rs;
    h.given_bot(old.clone()).await;
    let wanted = a_template("tpl").config_data;
    put_config(&h, &paper, wanted.clone());
    put_config(&h, &old, json!({ "config_version": "v8.1.0", "live": {} }));
    let stopped = BotRuntime::stopped(USER.into(), "old".into(), 3, NOW);
    seen(&h, &stopped).await;

    let api = h.http_api(TOKEN);
    let moved = api.handle(go_live("pp", json!({ "bot_id": "old" }))).await;
    assert_eq!(moved.status(), StatusCode::OK);
    let text = String::from_utf8_lossy(moved.body()).to_string();
    assert!(!text.contains("key-of-the-bot"), "{text}");
    assert_eq!(body(&moved)["status"], json!("replaced"));
    assert_eq!(body(&moved)["bot"]["enabled"], json!(false));

    let live = BotRepository::find(h.bots.as_ref(), USER, "old")
        .await
        .expect("read")
        .expect("the same bot");
    assert_eq!(live.api_key, old.api_key);
    assert_eq!(live.secret_key, old.secret_key);
    assert_eq!(live.runtime, Runtime::Py, "the paper bot's runtime");
    assert!(!live.enabled, "a bot whose task died is still switched on");
    let config = h.configs.get(USER, "old").await.expect("a config");
    let mut expected = wanted;
    expected["live"]["user"] = json!("old");
    assert_eq!(config.config_data, expected);
    assert!(h.ecs.launches().is_empty(), "real money starts with a Run");

    let run = request("POST", "/bots/old/start", Some(TOKEN), None);
    assert_eq!(api.handle(run).await.status(), StatusCode::OK);
    assert_eq!(h.ecs.launches().len(), 1, "the start lock is released");
}

#[tokio::test]
async fn going_live_on_an_existing_bot_is_refused_before_anything_is_written() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    h.given_bot(paper.clone()).await;
    h.given_bot(a_paper_bot(USER, "other-paper")).await;
    put_config(&h, &paper, a_template("tpl").config_data);
    let before = json!({ "config_version": "v8.1.0", "live": { "user": "" } });
    let seed = async |user: &str, name: &str, key: &str| {
        let mut bot = a_bot(user, name);
        bot.enabled = true;
        bot.api_key = key.to_string();
        h.given_bot(bot.clone()).await;
        put_config(&h, &bot, before.clone());
    };
    for name in ["running", "starting", "stopping"] {
        seed(USER, name, name).await;
        let mut row = BotRuntime::running(USER.into(), name.into(), "task".into(), 1, NOW);
        if name == "stopping" {
            // Only a running task's row can be marked as stopping.
            seen(&h, &row).await;
        }
        row.phase = RuntimePhase::from_str(name).expect("a phase");
        seen(&h, &row).await;
    }
    seed(USER, "twin-a", "shared").await;
    seed(USER, "twin-b", "shared").await;
    seed(USER, "idle", "idle").await;
    seed(SOMEONE_ELSE, "theirs", "theirs").await;

    let api = h.http_api(TOKEN);
    for (given, status) in [
        (json!({ "bot_id": "running" }), StatusCode::CONFLICT),
        (json!({ "bot_id": "starting" }), StatusCode::CONFLICT),
        (json!({ "bot_id": "stopping" }), StatusCode::CONFLICT),
        (json!({ "bot_id": "twin-a" }), StatusCode::BAD_REQUEST),
        (json!({ "bot_id": "pp" }), StatusCode::BAD_REQUEST),
        (json!({ "bot_id": "other-paper" }), StatusCode::BAD_REQUEST),
        (json!({ "bot_id": "theirs" }), StatusCode::NOT_FOUND),
        (json!({ "bot_id": "none" }), StatusCode::NOT_FOUND),
        (
            json!({ "bot_id": "idle", "api_key": "k" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "bot_id": "idle", "leverage": 5 }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let label = given.to_string();
        let refused = api.handle(go_live("pp", given)).await;
        assert_eq!(refused.status(), status, "{label}");
    }
    let run = request("POST", "/bots/idle/start", Some(TOKEN), None);
    assert_eq!(api.handle(run).await.status(), StatusCode::OK);
    assert_eq!(
        h.ecs.launches().len(),
        1,
        "a refusal releases the start lock"
    );
    for name in ["running", "starting", "stopping", "twin-a", "idle"] {
        let config = h.configs.get(USER, name).await.expect("its config");
        assert_eq!(config.config_data["config_version"], json!("v8.1.0"));
        let bot = BotRepository::find(h.bots.as_ref(), USER, name)
            .await
            .expect("read")
            .expect("the bot");
        assert!(bot.enabled, "{name}");
    }
}

#[tokio::test]
async fn a_self_built_engine_bot_goes_live_only_with_a_leverage() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    h.given_bot(paper.clone()).await;
    put_config(
        &h,
        &paper,
        json!({
            "engine": { "name": "pbtb", "major": 1 },
            "pbtb": { "name": "tpl", "exchange": "bybit" },
            "live": { "user": "" },
            "strategy": { "side": "long" },
        }),
    );
    let api = h.http_api(TOKEN);

    let refused = api.handle(go_live("pp", json!({}))).await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(&refused)["error"]
            .as_str()
            .unwrap()
            .contains("leverage")
    );

    let created = api.handle(go_live("pp", json!({ "leverage": 20 }))).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let live = h.configs.get(USER, "live").await.expect("a config");
    assert_eq!(
        live.config_data["live"],
        json!({ "user": "live", "real_money": { "leverage": 20 } })
    );
    let kept = h.configs.get(USER, "pp").await.expect("its config");
    assert!(kept.config_data["live"].get("real_money").is_none());

    // The template it came from is a paper one, so the live bot refuses it and
    // keeps the config it can start with.
    let mut template = a_template("paper-only");
    template.config_data = kept.config_data;
    h.templates.add(template);
    let apply = |bot: &str| {
        request(
            "POST",
            &format!("/bots/{bot}/template"),
            Some(TOKEN),
            Some(json!({ "name": "paper-only" })),
        )
    };
    assert_eq!(
        api.handle(apply("live")).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(api.handle(apply("pp")).await.status(), StatusCode::OK);
    let live = h.configs.get(USER, "live").await.expect("a config");
    assert_eq!(
        live.config_data["live"]["real_money"]["leverage"],
        json!(20)
    );
}

#[tokio::test]
async fn a_line_9_paper_bot_on_rs_goes_live_on_rs() {
    let h = harness!();
    let mut paper = a_paper_bot(USER, "pp");
    paper.runtime = Runtime::Rs;
    h.given_bot(paper.clone()).await;
    put_config(
        &h,
        &paper,
        json!({
            "config_version": "v9.0.0",
            "pbtb": { "name": "tpl", "exchange": "bybit" },
            "live": { "account": { "user": "", "leverage": 5 } },
        }),
    );
    let created = h.http_api(TOKEN).handle(go_live("pp", json!({}))).await;
    let text = String::from_utf8_lossy(created.body()).to_string();
    assert_eq!(created.status(), StatusCode::CREATED, "{text}");

    let live = BotRepository::find(h.bots.as_ref(), USER, "live")
        .await
        .expect("read")
        .expect("the live bot");
    assert_eq!(live.runtime, Runtime::Rs);
    assert!(!live.is_paper() && !live.enabled);
    assert!(h.ecs.launches().is_empty(), "real money starts with a Run");
}

fn a_fill(ts_ms: i64, pnl: f64, fee: f64) -> PaperFill {
    PaperFill {
        ts_ms,
        symbol: "BTC/USDT:USDT".into(),
        side: "sell".into(),
        position_side: "long".into(),
        qty: 0.01,
        price: 100_000.0,
        fee,
        pnl: Some(pnl),
        funding_rate: None,
        reason: "close_grid_long".into(),
        maker: Some(true),
        source: "rs",
    }
}

#[tokio::test]
async fn paper_fills_are_read_for_the_callers_own_paper_bot_only() {
    let h = harness!();
    h.given_bot(a_paper_bot(USER, "pp")).await;
    h.given_bot(a_bot(USER, "real")).await;
    h.given_bot(a_paper_bot(SOMEONE_ELSE, "theirs")).await;
    h.paper_fills
        .put(USER, "pp", vec![a_fill(1, 0.0, 0.5), a_fill(2, 10.0, 0.5)]);
    h.paper_fills
        .put(SOMEONE_ELSE, "theirs", vec![a_fill(1, 99.0, 0.0)]);
    let api = h.http_api(TOKEN);

    let fills = api.handle(get("/bots/pp/paper-fills")).await;
    assert_eq!(fills.status(), StatusCode::OK);
    let fills = body(&fills);
    assert_eq!(fills["total"], json!(2));
    assert_eq!(fills["truncated"], json!(false));
    assert_eq!(fills["fees"], json!(1.0));
    assert_eq!(fills["realized_pnl"], json!(10.0));
    assert_eq!(fills["fills"][1]["reason"], json!("close_grid_long"));
    assert_eq!(fills["fills"][1]["ts_ms"], json!(2));

    let real = api.handle(get("/bots/real/paper-fills")).await;
    assert_eq!(real.status(), StatusCode::CONFLICT);
    assert_eq!(body(&real)["error"], json!("not_paper"));

    let not_mine = api.handle(get("/bots/theirs/paper-fills")).await;
    assert_eq!(
        not_mine.status(),
        StatusCode::NOT_FOUND,
        "another tenant's paper bot is indistinguishable from none"
    );
}

#[tokio::test]
async fn live_fills_are_read_for_the_callers_own_real_bot_only() {
    let h = harness!();
    h.given_bot(a_bot(USER, "real")).await;
    h.given_bot(a_bot(USER, "fresh")).await;
    h.given_bot(a_paper_bot(USER, "pp")).await;
    h.given_bot(a_bot(SOMEONE_ELSE, "theirs")).await;
    let history = LiveHistory {
        through_ms: 5,
        total: 3,
        totals: PaperTotals {
            trades: 3,
            fees: 1.5,
            realized_pnl: Some(12.0),
            funding: 0.0,
        },
        period: PeriodTotals {
            since_ms: 0,
            total: 1,
            totals: PaperTotals {
                trades: 1,
                fees: 0.5,
                realized_pnl: Some(10.0),
                funding: 0.0,
            },
        },
        fills: vec![a_fill(1, 0.0, 0.5), a_fill(2, 10.0, 0.5)],
    };
    h.live_fills.put(USER, "real", history.clone());
    h.live_fills.put(SOMEONE_ELSE, "theirs", history);
    let api = h.http_api(TOKEN);

    let mine = api.handle(get("/bots/real/live-fills")).await;
    assert_eq!(mine.status(), StatusCode::OK);
    let mine = body(&mine);
    assert_eq!(mine["through_ms"], json!(5));
    assert_eq!(mine["total"], json!(3));
    assert_eq!(mine["truncated"], json!(true));
    assert_eq!(mine["realized_pnl"], json!(12.0));
    assert_eq!(mine["fills"].as_array().unwrap().len(), 2);
    assert_eq!(mine["current"]["switched"], json!(false));
    assert_eq!(mine["current"]["realized_pnl"], json!(10.0));

    for (template, applied_at) in [("tpl-old", 100), ("tpl-now", 200)] {
        let event = ConfigSwitchEvent::template(
            USER.into(),
            "real".into(),
            template.into(),
            None,
            applied_at,
        );
        pbtb_rust::domain::ConfigSwitchRepository::record(&*h.bots, &event)
            .await
            .unwrap();
    }
    let switched = body(&api.handle(get("/bots/real/live-fills")).await);
    assert_eq!(switched["current"]["switched"], json!(true));
    assert_eq!(
        switched["current"]["since_ms"],
        json!(200_000),
        "the last switch opens the period"
    );

    h.curves
        .put(USER, "real", json!({"capital_resets": [50, 100]}));
    let refunded = body(&api.handle(get("/bots/real/live-fills")).await);
    assert_eq!(refunded["current"]["refunded"], json!(true));
    assert_eq!(refunded["current"]["switched"], json!(false));
    assert_eq!(
        refunded["current"]["since_ms"],
        json!(100_000),
        "a config switch after the re-funding does not start the count over"
    );

    let fresh = api.handle(get("/bots/fresh/live-fills")).await;
    assert_eq!(fresh.status(), StatusCode::OK, "not read yet is no fault");
    assert_eq!(body(&fresh)["through_ms"], Value::Null);
    assert_eq!(body(&fresh)["fills"], json!([]));

    let paper = api.handle(get("/bots/pp/live-fills")).await;
    assert_eq!(paper.status(), StatusCode::CONFLICT);
    assert_eq!(body(&paper)["error"], json!("paper"));

    let not_mine = api.handle(get("/bots/theirs/live-fills")).await;
    assert_eq!(not_mine.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_accounts_are_the_callers_own_with_what_each_made() {
    let h = harness!();
    h.given_bot(a_bot(USER, "real")).await;
    h.given_bot(a_bot(USER, "unread")).await;
    h.given_bot(a_paper_bot(USER, "pp")).await;
    h.given_bot(a_bot(SOMEONE_ELSE, "theirs")).await;
    let account = |balance, source| PaperAccount {
        saved_ms: 7,
        balance,
        starting_balance: (source == "rs").then_some(1090.0),
        positions: vec![PaperPosition {
            symbol: "SOLUSDT".into(),
            position_side: "long".into(),
            qty: 2.0,
            entry_price: 100.0,
        }],
        orders: None,
        source,
    };
    let totals = PaperTotals {
        trades: 2,
        fees: 1.5,
        realized_pnl: Some(12.0),
        funding: -0.5,
    };
    for (user, bot) in [(USER, "real"), (SOMEONE_ELSE, "theirs")] {
        h.live_fills.put_account(user, bot, account(500.0, "bybit"));
        h.live_fills.put(
            user,
            bot,
            LiveHistory {
                through_ms: 7,
                total: 9,
                totals: totals.clone(),
                period: PeriodTotals {
                    since_ms: 0,
                    total: 2,
                    totals: totals.clone(),
                },
                fills: vec![],
            },
        );
    }
    h.paper_fills.put_account(USER, "pp", account(1100.0, "rs"));
    h.curves.put(
        USER,
        "real",
        json!({"paid_in": [{"ts": 0, "usdt": 700.0}], "total_realized_usdt": 10.0}),
    );

    let response = h.http_api(TOKEN).handle(get("/accounts")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let answer = body(&response);
    let rows = answer["accounts"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "another tenant's account is not listed");
    let row = |id: &str| rows.iter().find(|r| r["bot_id"] == json!(id)).unwrap();

    assert_eq!(row("real")["account"]["balance"], json!(500.0));
    assert_eq!(row("real")["account"]["saved_ms"], json!(7));
    assert_eq!(row("real")["realized"]["net"], json!(10.0));
    assert_eq!(row("real")["realized"]["switched"], json!(false));
    assert!(row("real")["realized"]["since_ms"].is_i64());
    assert_eq!(row("real")["realized"]["put_in"], json!(700.0));

    assert_eq!(
        row("pp")["realized"]["net"],
        json!(10.0),
        "a paper account counts from what it opened with, not the row's balance"
    );
    assert_eq!(row("pp")["realized"]["since_ms"], Value::Null);

    assert_eq!(row("unread")["account"], Value::Null);
    assert_eq!(row("unread")["realized"], Value::Null);
}

#[tokio::test]
async fn candles_are_asked_for_by_symbol_and_interval() {
    let h = harness!();
    let candle = Kline {
        start_ms: 900_000,
        open: 1.0,
        high: 3.0,
        low: 0.5,
        close: 2.0,
        volume: 40.0,
        turnover: 60.0,
    };
    for symbol in ["SOLUSDT", "币安人生USDT"] {
        let mut listed = h.klines.listed.lock().unwrap();
        listed.insert(symbol.into(), vec![candle]);
    }
    let api = h.http_api(TOKEN);
    let ask = async |query: &str| api.handle(get(&format!("/market/klines?{query}"))).await;

    let answer = ask("symbol=SOLUSDT&interval=15&end=1000000&limit=9999").await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        body(&answer),
        json!({"klines": [[900_000, 1.0, 3.0, 0.5, 2.0, 40.0, 60.0]]})
    );
    let asked = h.klines.asked.lock().unwrap().remove(0);
    assert_eq!(asked.interval, KlineInterval::M15);
    assert_eq!((asked.end_ms, asked.limit), (Some(1_000_000), 1000));

    let chinese = "symbol=%E5%B8%81%E5%AE%89%E4%BA%BA%E7%94%9FUSDT&interval=D";
    assert_eq!(ask(chinese).await.status(), StatusCode::OK);
    h.klines.asked.lock().unwrap().clear();

    let absent = ask("symbol=NOPEUSDT&interval=1").await;
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
    h.klines.asked.lock().unwrap().clear();
    for (query, status) in [
        ("symbol=SOLUSDT%26category%3Dspot&interval=1", 404),
        ("symbol=SOLUSDT&interval=7", 400),
        ("symbol=SOLUSDT&interval=1&end=x", 400),
        ("interval=1", 400),
    ] {
        assert_eq!(ask(query).await.status(), status, "{query}");
    }
    assert!(h.klines.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_ticker_is_asked_for_by_symbol() {
    let h = harness!();
    let ticker = Ticker {
        last: 0.135,
        mark: 0.134,
        index: Some(0.1345),
        change_24h: Some(0.35),
        high_24h: Some(0.14),
        low_24h: Some(0.09),
        volume_24h: Some(2000.0),
        turnover_24h: Some(250.5),
        spot_turnover_24h: Some(80.5),
        open_interest: Some(1000.0),
        open_interest_value: Some(134.0),
        bid: None,
        ask: Some(0.1351),
        funding: Some(Funding {
            rate: -0.031,
            next_ms: 9,
            interval_hours: None,
        }),
    };
    let dated = Ticker {
        funding: None,
        ..ticker
    };
    for (symbol, ticker) in [("REDUSDT", ticker), ("DATEDUSDT", dated)] {
        let mut tickers = h.klines.tickers.lock().unwrap();
        tickers.insert(symbol.into(), ticker);
    }
    let api = h.http_api(TOKEN);
    let ask = async |query: &str| api.handle(get(&format!("/market/ticker{query}"))).await;
    let answer = ask("?symbol=REDUSDT").await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(
        body(&answer),
        json!({
            "last": 0.135, "mark": 0.134, "index": 0.1345, "change_24h": 0.35,
            "high_24h": 0.14, "low_24h": 0.09, "volume_24h": 2000.0, "turnover_24h": 250.5,
            "spot_turnover_24h": 80.5,
            "open_interest": 1000.0, "open_interest_value": 134.0, "bid": null, "ask": 0.1351,
            "funding": {"rate": -0.031, "next_ms": 9, "interval_hours": null},
        })
    );
    assert_eq!(
        body(&ask("?symbol=DATEDUSDT").await)["funding"],
        Value::Null
    );
    for (query, status) in [("?symbol=NOPEUSDT", 404), ("?symbol=a%2Fb", 404), ("", 400)] {
        assert_eq!(ask(query).await.status(), status, "{query}");
    }
}

#[tokio::test]
async fn a_paper_account_is_read_for_the_callers_own_paper_bot_only() {
    let h = harness!();
    h.given_bot(a_paper_bot(USER, "pp")).await;
    h.given_bot(a_paper_bot(USER, "fresh")).await;
    h.given_bot(a_bot(USER, "real")).await;
    h.given_bot(a_paper_bot(SOMEONE_ELSE, "theirs")).await;
    let account = PaperAccount {
        saved_ms: 5,
        balance: 990.5,
        starting_balance: None,
        positions: vec![PaperPosition {
            symbol: "HYPEUSDT".into(),
            position_side: "long".into(),
            qty: 2.0,
            entry_price: 60.0,
        }],
        orders: Some(vec![AccountOrder {
            symbol: "HYPEUSDT".into(),
            side: "sell".into(),
            position_side: "long".into(),
            qty: 2.0,
            price: 66.0,
            conditional: false,
            reason: "take_profit".into(),
        }]),
        source: "pbtb1",
    };
    h.paper_fills.put_account(USER, "pp", account.clone());
    h.paper_fills.put_account(SOMEONE_ELSE, "theirs", account);
    let api = h.http_api(TOKEN);

    let mine = api.handle(get("/bots/pp/paper-account")).await;
    assert_eq!(mine.status(), StatusCode::OK);
    assert_eq!(
        body(&mine),
        json!({"bot_id": "pp", "account": {
            "saved_ms": 5, "balance": 990.5, "source": "pbtb1",
            "positions": [{"symbol": "HYPEUSDT", "position_side": "long", "qty": 2.0, "entry_price": 60.0}],
            "orders": [{"symbol": "HYPEUSDT", "side": "sell", "position_side": "long", "qty": 2.0,
                "price": 66.0, "conditional": false, "reason": "take_profit"}],
        }})
    );

    let fresh = api.handle(get("/bots/fresh/paper-account")).await;
    assert_eq!(fresh.status(), StatusCode::OK);
    assert!(body(&fresh)["account"].is_null());

    let real = api.handle(get("/bots/real/paper-account")).await;
    assert_eq!(real.status(), StatusCode::CONFLICT);
    assert_eq!(body(&real)["error"], json!("not_paper"));

    let not_mine = api.handle(get("/bots/theirs/paper-account")).await;
    assert_eq!(not_mine.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_paper_bot_carries_the_page_of_the_leader_it_replicates() {
    let h = harness!();
    let link = "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=a%2Fb%3D%3D";
    h.given_bot(a_paper_bot(USER, "pp")).await;
    h.given_bot(a_bot(USER, "real")).await;
    h.given_bot(a_paper_bot(SOMEONE_ELSE, "theirs")).await;
    let set = |bot: &str, url: Value| {
        request(
            "PUT",
            &format!("/bots/{bot}/leader"),
            Some(TOKEN),
            Some(json!({ "url": url })),
        )
    };
    let api = h.http_api(TOKEN);
    let shown = async || body(&api.handle(get("/bots/pp")).await)["leader_url"].clone();

    assert_eq!(shown().await, Value::Null, "a fresh bot replicates no one");
    let updated = api.handle(set("pp", json!(link))).await;
    assert_eq!(body(&updated), json!({ "status": "updated" }));
    assert_eq!(shown().await, json!(link), "stored and read back as given");
    let again = api.handle(set("pp", json!(link))).await;
    assert_eq!(body(&again), json!({ "status": "unchanged" }));

    let off_site = api
        .handle(set("pp", json!("https://bybit.com.evil.example/x")))
        .await;
    assert_eq!(off_site.status(), StatusCode::BAD_REQUEST);
    assert_eq!(shown().await, json!(link), "a refused link changes nothing");

    let real = api.handle(set("real", json!(link))).await;
    assert_eq!(real.status(), StatusCode::CONFLICT);
    assert_eq!(body(&real)["error"], json!("not_paper"));
    let not_mine = api.handle(set("theirs", json!(link))).await;
    assert_eq!(not_mine.status(), StatusCode::NOT_FOUND);

    let cleared = api.handle(set("pp", Value::Null)).await;
    assert_eq!(body(&cleared), json!({ "status": "updated" }));
    assert_eq!(shown().await, Value::Null);
}

// ---------------------------------------------------------------- templates

#[tokio::test]
async fn a_template_is_described_never_dumped() {
    let h = harness!();
    h.templates.add(a_template("v7-template"));
    let api = h.http_api_with(at_level(USER, 0));

    let listing = api.handle(get("/templates")).await;
    assert_eq!(
        body(&listing)["templates"],
        json!([{
            "name": "v7-template",
            "title": "10-coin basket · Balanced · $1k",
            "title_zh": "十币组合 · 平衡 · $1k",
            "engine": "v7",
            "exchange": "bybit",
            "min_vip_level": 0,
            "audience": "everyone"
        }])
    );

    let one = api.handle(get("/templates/v7-template")).await;
    assert_eq!(
        one.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(one.body())
    );
    let one = body(&one);
    assert_eq!(one["name"], json!("v7-template"));
    assert_eq!(one["description"], json!("a strategy"));
    assert_eq!(one.get("exposure_caps"), None, "a bot's, not a template's");
    assert_eq!(one["min_vip_level"], json!(0));
    assert_eq!(one["title"], json!("10-coin basket · Balanced · $1k"));
    assert_eq!(one["title_zh"], json!("十币组合 · 平衡 · $1k"));
    assert_eq!(one["coins"]["long"], json!(["XRP"]));
    let text = one.to_string();
    assert!(
        !text.contains("entry_grid_spacing") && !text.contains("\"bot\""),
        "the template answer leaked strategy parameters: {text}"
    );

    let missing = api.handle(get("/templates/no-such")).await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_template_above_the_callers_level_is_refused_but_never_hidden() {
    let h = harness!();
    let mut gated = a_template("gated");
    gated.config_data["pbtb"]["min_vip_level"] = json!(3);
    h.templates.add(gated);
    h.given_bot(a_bot(USER, "abot")).await;
    let api = h.http_api_with(at_level(USER, 2));

    let listing = api.handle(get("/templates")).await;
    assert_eq!(
        body(&listing)["templates"],
        json!([{
            "name": "gated",
            "title": "10-coin basket · Balanced · $1k",
            "title_zh": "十币组合 · 平衡 · $1k",
            "engine": "v7",
            "exchange": "bybit",
            "min_vip_level": 3,
            "audience": "everyone"
        }]),
        "the catalogue shows what a higher level unlocks"
    );
    let described = api.handle(get("/templates/gated")).await;
    assert_eq!(described.status(), StatusCode::OK, "a level gates applying");
    assert_eq!(body(&described)["min_vip_level"], json!(3));

    let refused = api
        .handle(request(
            "POST",
            "/bots/abot/template",
            Some(TOKEN),
            Some(json!({ "name": "gated" })),
        ))
        .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let refused = body(&refused);
    assert_eq!(refused["error"], json!("insufficient_level"));
    assert_eq!(refused["required"], json!(3));
    assert_eq!(refused["current"], json!(2));
    assert!(
        h.configs.get_saved(USER, "abot").is_none(),
        "a refused apply leaves no config behind"
    );

    let allowed = h.http_api_with(at_level(USER, 3));
    let applied = allowed
        .handle(request(
            "POST",
            "/bots/abot/template",
            Some(TOKEN),
            Some(json!({ "name": "gated" })),
        ))
        .await;
    assert_eq!(
        applied.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(applied.body())
    );
}

#[tokio::test]
async fn the_templates_listing_offers_an_operator_only_template_to_the_operator_alone() {
    let h = harness!();
    let mut internal = a_template("internal");
    internal.config_data["pbtb"]["audience"] = json!("operator");
    h.templates.add(internal);
    h.templates.add(a_template("open"));
    h.given_bot(a_bot(USER, "abot")).await;
    let apply = || {
        request(
            "POST",
            "/bots/abot/template",
            Some(TOKEN),
            Some(json!({ "name": "internal" })),
        )
    };

    let member = h.http_api_with(at_level(USER, 9));
    assert_eq!(
        body(&member.handle(get("/me")).await)["role"],
        json!("member")
    );
    let listed = body(&member.handle(get("/templates")).await);
    assert_eq!(
        listed["templates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].clone())
            .collect::<Vec<_>>(),
        vec![json!("open")],
        "the top level is still a member: {listed}"
    );
    let described = member.handle(get("/templates/internal")).await;
    assert_eq!(described.status(), StatusCode::NOT_FOUND);
    let unknown = member.handle(get("/templates/no-such")).await;
    assert_eq!(body(&described), body(&unknown), "no telling the two apart");
    let refused = member.handle(apply()).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(&refused)["error"], json!("operator_only"));
    assert!(
        h.configs.get_saved(USER, "abot").is_none(),
        "a refused apply leaves no config behind"
    );

    // The shared bearer stands for the deployment's own account.
    let operator = h.http_api(TOKEN);
    assert_eq!(
        body(&operator.handle(get("/me")).await)["role"],
        json!("operator")
    );
    let listed = body(&operator.handle(get("/templates")).await);
    assert_eq!(
        listed["templates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (t["name"].clone(), t["audience"].clone()))
            .collect::<Vec<_>>(),
        vec![
            (json!("internal"), json!("operator")),
            (json!("open"), json!("everyone")),
        ]
    );
    let described = operator.handle(get("/templates/internal")).await;
    assert_eq!(described.status(), StatusCode::OK);
    let applied = operator.handle(apply()).await;
    assert_eq!(
        applied.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(applied.body())
    );
    assert!(h.configs.get_saved(USER, "abot").is_some());
}

#[tokio::test]
async fn a_templates_internal_record_reaches_the_operator_alone() {
    let h = harness!();
    let parent = a_template("main");
    let mut child = a_template("child");
    child.config_data["bot"]["long"]["n_positions"] = json!(2);
    child.config_data["lab"] = json!({
        "label": "two positions",
        "notes": "why",
        "fork": { "parent": "main", "kind": "variant", "parent_sha": parent.fingerprint(), "at": 1 }
    });
    h.templates.add(parent);
    h.templates.add(child);
    let of = |v: Value, name: &str| {
        let rows = v["templates"].as_array().unwrap().clone();
        rows.into_iter().find(|t| t["name"] == name).unwrap()
    };

    let operator = h.http_api(TOKEN);
    let seen = of(body(&operator.handle(get("/templates")).await), "child");
    let internal = &seen["internal"];
    assert_eq!(internal["label"], json!("two positions"));
    assert_eq!(internal["notes"], json!("why"));
    assert_eq!(internal["fork"]["parent"], json!("main"));
    assert_eq!(internal["parent_moved"], json!(false));
    assert_eq!(
        internal["changes"],
        json!([{ "path": "bot.long.n_positions", "from": 1, "to": 2 }])
    );
    assert_eq!(internal["rules"], Value::Null, "not a spike strategy");

    let member = h.http_api_with(at_level(USER, 9));
    let listed = body(&member.handle(get("/templates")).await);
    assert_eq!(of(listed.clone(), "child").get("internal"), None);
    let described = body(&member.handle(get("/templates/child")).await);
    for answer in [listed, described] {
        assert!(!answer.to_string().contains("two positions"), "{answer}");
    }
}

/// A spike template of the self-built engine, as the family routes meet one.
fn a_spike_template(name: &str) -> ConfigTemplate {
    ConfigTemplate {
        name: name.to_string(),
        description: None,
        version: Some("v1".to_string()),
        config_data: json!({
            "engine": { "name": "pbtb", "major": 1 },
            "pbtb": { "name": name, "title": "Spikes", "exchange": "bybit" },
            "strategy": {
                "side": "short",
                "entry": { "spike": { "rise": 0.30000000000000004, "days": 3 } },
                "exit": { "steps": [1, 2] },
            },
        }),
    }
}

fn write_template(method: &str, path: &str, send: Value) -> Request<Bytes> {
    request(
        method,
        &format!("/templates/{path}"),
        Some(TOKEN),
        Some(send),
    )
}

fn fork_of(parent: &str, kind: &str, spike: Value) -> Request<Bytes> {
    write_template(
        "POST",
        &format!("{parent}/fork"),
        json!({
            "kind": kind,
            "label": "tighter",
            "patch": { "strategy": { "entry": { "spike": spike } } },
        }),
    )
}

#[tokio::test]
async fn a_fork_is_a_new_operator_only_template_and_leaves_its_parent_alone() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;

    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let api = h.http_api(TOKEN);

    let made = api
        .handle(fork_of("main", "variant", json!({ "guard": {"x": 1} })))
        .await;
    assert_eq!(made.status(), StatusCode::CREATED);
    let made = body(&made);
    assert_eq!(
        made["changes"],
        json!([{ "path": "strategy.entry.spike.guard", "to": { "x": 1 } }])
    );
    assert_eq!(made["fork"]["parent"], json!("main"));
    assert_eq!(made["fork"]["parent_version"], json!("v1"));
    assert_eq!(made["fork"]["at"], json!(NOW));

    let child = h
        .templates
        .get(made["name"].as_str().unwrap())
        .await
        .unwrap();
    assert!(child.is_operator_only());
    assert_eq!(child.label(), Some("tighter"));
    assert_eq!(made["fingerprint"], json!(child.fingerprint()));
    let mut expected = a_spike_template("main").config_data;
    expected["strategy"]["entry"]["spike"]["guard"] = json!({ "x": 1 });
    assert_eq!(child.config_data["strategy"], expected["strategy"]);
    assert_eq!(
        h.templates.get("main").await.unwrap().config_data,
        a_spike_template("main").config_data
    );
}

#[tokio::test]
async fn a_fork_that_is_none_is_refused_and_writes_nothing() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;

    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let api = h.http_api(TOKEN);
    let next = api
        .handle(fork_of("main", "next", json!({ "days": 4 })))
        .await;
    assert_eq!(next.status(), StatusCode::CREATED);

    let patched = |patch: Value| {
        write_template(
            "POST",
            "main/fork",
            json!({ "kind": "variant", "label": "x", "patch": patch }),
        )
    };
    for (send, status) in [
        (fork_of("main", "variant", json!({ "days": 3.0 })), 400),
        (fork_of("main", "next", json!({ "days": 5 })), 400),
        (fork_of("main", "sideways", json!({ "days": 5 })), 400),
        (fork_of("no-such", "variant", json!({ "days": 5 })), 404),
        (patched(json!({ "pbtb": { "min_vip_level": 0 } })), 400),
        (patched(json!({ "live": { "user": "bot" } })), 400),
        (patched(json!({ "engine": { "major": 0 } })), 400),
        (patched(json!("strategy")), 400),
        (
            write_template(
                "POST",
                "main/fork",
                json!({ "kind": "variant", "label": " ", "patch": { "strategy": { "exit": null } } }),
            ),
            400,
        ),
    ] {
        let what = format!("{:?}", send.body());
        assert_eq!(api.handle(send).await.status().as_u16(), status, "{what}");
    }
    assert_eq!(h.templates.list().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_parent_is_named_after_the_fact_and_taken_away_again() {
    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let mut other = a_spike_template("other");
    other.config_data["strategy"]["entry"]["spike"]["days"] = json!(5);
    h.templates.add(other);
    let api = h.http_api(TOKEN);
    let parent = |name: &str, send: Value| write_template("PUT", &format!("{name}/parent"), send);

    let named = api
        .handle(parent(
            "other",
            json!({ "parent": "main", "kind": "variant" }),
        ))
        .await;
    assert_eq!(named.status(), StatusCode::OK);
    let named = body(&named);
    assert_eq!(named["fork"]["adopted"], json!(true));
    assert_eq!(
        named["changes"],
        json!([{ "path": "strategy.entry.spike.days", "from": 3, "to": 5 }])
    );

    for (name, send, status) in [
        ("main", json!({ "parent": "other", "kind": "variant" }), 400),
        ("main", json!({ "parent": "main", "kind": "variant" }), 400),
        ("other", json!({ "parent": "no-such", "kind": "next" }), 400),
        ("other", json!({ "parent": "main" }), 400),
        ("other", json!({}), 400),
        ("no-such", json!({ "parent": null }), 404),
    ] {
        let what = format!("{name} {send}");
        let answer = api.handle(parent(name, send)).await;
        assert_eq!(answer.status().as_u16(), status, "{what}");
    }

    let cleared = body(&api.handle(parent("other", json!({ "parent": null }))).await);
    assert_eq!(cleared["fork"], Value::Null);
    assert_eq!(cleared["changes"], json!([]));
}

#[tokio::test]
async fn an_experiment_joins_the_main_line_itself_or_as_its_change_on_a_newer_version() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;

    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let api = h.http_api(TOKEN);
    let mut made = Vec::new();
    for spike in [
        json!({ "floor": 1 }),
        json!({ "guard": { "x": 1.5 } }),
        json!({ "floor": 2 }),
    ] {
        let answer = body(&api.handle(fork_of("main", "variant", spike)).await);
        made.push(answer["name"].as_str().unwrap().to_string());
    }
    let promote = |name: &str| write_template("POST", &format!("{name}/promote"), json!({}));

    let first = body(&api.handle(promote(&made[0])).await);
    assert_eq!(first["name"], json!(made[0]), "the config that ran");
    assert_eq!(first["fork"]["kind"], json!("next"));
    assert_eq!(h.templates.list().await.unwrap().len(), 4);

    let second = body(&api.handle(promote(&made[1])).await);
    assert_eq!(second["fork"]["parent"], json!(made[0]));
    assert_eq!(second["fork"]["merged_from"], json!(made[1]));
    assert_eq!(
        second["changes"],
        json!([{ "path": "strategy.entry.spike.guard", "to": { "x": 1.5 } }])
    );
    let merged = h
        .templates
        .get(second["name"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(
        merged.config_data["strategy"]["entry"]["spike"],
        json!({ "rise": 0.30000000000000004, "days": 3, "floor": 1, "guard": { "x": 1.5 } })
    );

    let clash = api.handle(promote(&made[2])).await;
    assert_eq!(clash.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(&clash)
            .to_string()
            .contains("strategy.entry.spike.floor")
    );
    for name in ["main", made[0].as_str()] {
        let refused = api.handle(promote(name)).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "no experiment");
    }
    assert_eq!(h.templates.list().await.unwrap().len(), 5);
}

#[tokio::test]
async fn a_new_title_of_a_published_template_reaches_the_public_catalogue() {
    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let api = h.http_api(TOKEN);
    let labels = |send: Value| write_template("PUT", "main/labels", send);

    let named = api
        .handle(labels(json!({ "label": "floor", "notes": "why" })))
        .await;
    assert_eq!(
        body(&named),
        json!({ "label": "floor", "notes": "why", "title": "Spikes", "title_zh": null })
    );
    assert!(h.template_audiences.published().is_empty());

    let titled = api
        .handle(labels(json!({ "title_zh": "急涨", "notes": "" })))
        .await;
    assert_eq!(
        body(&titled),
        json!({ "label": "floor", "notes": null, "title": "Spikes", "title_zh": "急涨" })
    );
    let overlay = h.template_audiences.published().pop().unwrap();
    assert_eq!(overlay.templates[0].title_zh.as_deref(), Some("急涨"));

    for (send, status) in [
        (labels(json!({ "title": " " })), 400),
        (labels(json!({ "lable": "typo" })), 400),
        (write_template("PUT", "no-such/labels", json!({})), 404),
    ] {
        assert_eq!(api.handle(send).await.status().as_u16(), status);
    }
}

#[tokio::test]
async fn a_templates_family_is_written_by_the_operator_alone() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;

    let h = harness!();
    h.templates.add(a_spike_template("main"));
    let member = h.http_api_with(at_level(USER, 9));
    for name in ["main", "no-such"] {
        for send in [
            fork_of(name, "variant", json!({ "days": 4 })),
            write_template("PUT", &format!("{name}/labels"), json!({ "label": "x" })),
            write_template("PUT", &format!("{name}/parent"), json!({ "parent": null })),
            write_template("POST", &format!("{name}/promote"), json!({})),
        ] {
            let path = send.uri().to_string();
            let refused = member.handle(send).await;
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{path}");
            assert_eq!(body(&refused)["error"], json!("operator_only"));
        }
    }
    assert_eq!(h.templates.list().await.unwrap(), ["main"]);
    assert_eq!(
        h.templates.get("main").await.unwrap().config_data,
        a_spike_template("main").config_data
    );
}

#[tokio::test]
async fn the_operator_retires_and_publishes_a_template() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;

    let h = harness!();
    h.templates.add(a_template("tpl-a"));
    let set = |audience: &str| {
        request(
            "PUT",
            "/templates/tpl-a/audience",
            Some(TOKEN),
            Some(json!({ "audience": audience })),
        )
    };
    let names = |listed: Value| {
        listed["templates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].clone())
            .collect::<Vec<_>>()
    };
    let member = h.http_api_with(at_level(USER, 9));
    let operator = h.http_api(TOKEN);

    let refused = member.handle(set("operator")).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(&refused)["error"], json!("operator_only"));
    assert!(!h.templates.get("tpl-a").await.unwrap().is_operator_only());

    let retired = operator.handle(set("operator")).await;
    assert_eq!(retired.status(), StatusCode::OK);
    assert_eq!(
        body(&retired),
        json!({ "status": "updated", "audience": "operator" })
    );
    let saved = h.templates.get("tpl-a").await.unwrap();
    assert!(saved.is_operator_only());
    assert_eq!(
        saved.config_data["bot"],
        a_template("tpl-a").config_data["bot"],
        "the strategy is written back as read"
    );
    assert!(names(body(&member.handle(get("/templates")).await)).is_empty());

    assert_eq!(
        body(&operator.handle(set("operator")).await)["status"],
        json!("unchanged")
    );
    assert_eq!(
        body(&operator.handle(set("everyone")).await),
        json!({ "status": "updated", "audience": "everyone" })
    );
    assert_eq!(
        names(body(&member.handle(get("/templates")).await)),
        vec![json!("tpl-a")]
    );

    let bad = operator.handle(set("members")).await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let missing = operator
        .handle(request(
            "PUT",
            "/templates/tpl-nope/audience",
            Some(TOKEN),
            Some(json!({ "audience": "operator" })),
        ))
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(
        !h.templates.exists("tpl-nope").await.unwrap(),
        "a write to an unlisted name creates nothing"
    );
}

#[tokio::test]
async fn an_operator_only_templates_backtest_reaches_the_operator_alone() {
    let h = harness!();
    let mut internal = a_template("internal");
    internal.config_data["pbtb"]["audience"] = json!("operator");
    h.templates.add(internal);
    h.templates.add(a_template("open"));
    h.templates.add(a_template("bare"));
    for name in ["internal", "open", "archived"] {
        h.backtests
            .put(name, json!({ "name": name, "points": [{ "ts": 1 }] }));
    }
    let names = |r: &http::Response<bytes::Bytes>| -> Vec<Value> {
        body(r)["backtests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["name"].clone())
            .collect()
    };

    let member = h.http_api_with(at_level(USER, 9));
    assert_eq!(
        names(&member.handle(get("/backtests")).await),
        vec![json!("open")]
    );
    let hidden = member.handle(get("/backtests/internal")).await;
    let none = member.handle(get("/backtests/bare")).await;
    assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        body(&hidden),
        body(&none),
        "a member cannot tell a hidden backtest from one that does not exist"
    );

    let operator = h.http_api(TOKEN);
    assert_eq!(
        names(&operator.handle(get("/backtests")).await),
        vec![json!("internal"), json!("open")],
        "a template no longer in the catalogue is left out"
    );
    let read = operator.handle(get("/backtests/internal")).await;
    assert_eq!(read.status(), StatusCode::OK);
    assert_eq!(body(&read)["points"], json!([{ "ts": 1 }]));
    let archived = operator.handle(get("/backtests/archived")).await;
    assert_eq!(archived.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_template_audience_switch_publishes_what_a_member_is_listed() {
    use pbtb_rust::domain::configtemplate::ConfigTemplateRepository;
    use pbtb_rust::domain::error::Retryability;

    let h = harness!();
    h.templates.add(a_template("tpl-a"));
    h.templates.add(a_template("tpl-b"));
    let set = |audience: &str| {
        request(
            "PUT",
            "/templates/tpl-a/audience",
            Some(TOKEN),
            Some(json!({ "audience": audience })),
        )
    };
    let last = || {
        h.template_audiences
            .published()
            .last()
            .map(|p| p.published.clone())
    };
    let member = h.http_api_with(at_level(USER, 9));
    let operator = h.http_api(TOKEN);

    assert_eq!(
        member.handle(set("operator")).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        h.template_audiences.published().is_empty(),
        "a refused switch publishes nothing"
    );

    assert_eq!(
        operator.handle(set("operator")).await.status(),
        StatusCode::OK
    );
    assert_eq!(last(), Some(vec!["tpl-b".to_string()]));
    assert_eq!(h.template_audiences.published()[0].generated_at, NOW);

    assert_eq!(
        body(&operator.handle(set("everyone")).await)["status"],
        json!("updated")
    );
    assert_eq!(last(), Some(vec!["tpl-a".to_string(), "tpl-b".to_string()]));
    let overlay = h.template_audiences.published().last().cloned().unwrap();
    assert_eq!(
        serde_json::to_value(&overlay.templates[0]).unwrap(),
        json!({
            "name": "tpl-a",
            "title": "10-coin basket · Balanced · $1k",
            "title_zh": "十币组合 · 平衡 · $1k",
            "engine": "v7",
            "exchange": "bybit",
        }),
        "the overlay lists each published template without a backtest of it"
    );

    h.template_audiences.fail_with(Retryability::Transient);
    let transient = operator.handle(set("operator")).await;
    assert_eq!(transient.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body(&transient)["retryable"], json!(true));
    assert!(
        h.templates.get("tpl-a").await.unwrap().is_operator_only(),
        "the audience is saved before the publish"
    );

    h.template_audiences.fail_with(Retryability::Permanent);
    let permanent = operator.handle(set("operator")).await;
    assert_eq!(permanent.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body(&permanent)["retryable"], json!(false));
    assert_eq!(
        h.template_audiences.published().len(),
        4,
        "an unchanged audience still republishes"
    );
}

#[tokio::test]
async fn the_showcase_switch_publishes_and_withdraws_and_keeps_the_link() {
    use pbtb_rust::domain::bot::BotRepository;

    let h = harness!();
    let link = "https://www.bybit.com/copyTrade/trade-center/detail?leaderMark=abc";
    let mut linked = a_bot(USER, "linked");
    linked.set_public_url(Some(link.to_string()), NOW).unwrap();
    h.given_bot(linked).await;
    h.given_bot(a_bot(USER, "plain")).await;
    h.given_bot(a_bot(SOMEONE_ELSE, "theirs")).await;
    h.showcase.add_curve(USER, "linked");
    let set = |bot: &str, public: bool| {
        request(
            "PUT",
            &format!("/bots/{bot}/showcase"),
            Some(TOKEN),
            Some(json!({ "public": public })),
        )
    };
    let operator = h.http_api(TOKEN);

    let listed = body(&operator.handle(get("/showcase")).await);
    let mut rows = listed["bots"].as_array().unwrap().clone();
    rows.sort_by_key(|b| b["bot_id"].as_str().unwrap().to_string());
    assert_eq!(
        rows,
        vec![
            json!({ "bot_id": "linked", "name": "linked", "exchange": "bybit", "public_url": link, "public": true }),
            json!({ "bot_id": "plain", "name": "plain", "exchange": "bybit", "public_url": null, "public": false }),
        ],
        "the operator's own bots, and no one else's"
    );

    assert_eq!(
        body(&operator.handle(set("linked", false)).await),
        json!({ "status": "updated", "public": false, "published": false })
    );
    let row = h.bots.find(USER, "linked").await.unwrap().unwrap();
    assert!(!row.on_showcase());
    assert_eq!(
        row.public_url.as_deref(),
        Some(link),
        "hiding keeps the link"
    );

    assert_eq!(
        body(&operator.handle(set("linked", true)).await),
        json!({ "status": "updated", "public": true, "published": true })
    );
    assert_eq!(
        body(&operator.handle(set("plain", true)).await),
        json!({ "status": "updated", "public": true, "published": false }),
        "no curve collected for it yet"
    );
    assert!(
        h.bots
            .find(USER, "plain")
            .await
            .unwrap()
            .unwrap()
            .on_showcase()
    );

    let elsewhere = operator.handle(set("theirs", true)).await;
    assert_eq!(elsewhere.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        h.bots
            .find(SOMEONE_ELSE, "theirs")
            .await
            .unwrap()
            .unwrap()
            .showcase,
        None
    );

    let member = h.http_api_with(at_level(USER, 9));
    for response in [
        member.handle(get("/showcase")).await,
        member.handle(set("plain", false)).await,
    ] {
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(body(&response)["error"], json!("operator_only"));
    }
    assert!(
        h.bots
            .find(USER, "plain")
            .await
            .unwrap()
            .unwrap()
            .on_showcase()
    );
    assert_eq!(
        h.showcase.calls(),
        ["withdraw linked", "publish linked", "publish plain"],
        "another tenant's bot and a member's refusal publish nothing"
    );
}

#[tokio::test]
async fn a_showcase_publish_fault_after_the_save_keeps_the_row_and_its_retryability() {
    use pbtb_rust::domain::bot::BotRepository;
    use pbtb_rust::domain::error::Retryability;

    let h = harness!();
    h.given_bot(a_bot(USER, "plain")).await;
    let show = || {
        request(
            "PUT",
            "/bots/plain/showcase",
            Some(TOKEN),
            Some(json!({ "public": true })),
        )
    };
    let operator = h.http_api(TOKEN);

    h.showcase.fail_with(Retryability::Transient);
    let transient = operator.handle(show()).await;
    assert_eq!(transient.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body(&transient)["retryable"], json!(true));
    assert_eq!(
        h.bots.find(USER, "plain").await.unwrap().unwrap().showcase,
        Some(true),
        "the choice is saved before the publish"
    );

    h.showcase.fail_with(Retryability::Permanent);
    let permanent = operator.handle(show()).await;
    assert_eq!(permanent.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body(&permanent)["retryable"], json!(false));
    assert_eq!(
        h.showcase.calls(),
        ["publish plain", "publish plain"],
        "an unchanged choice still reconciles"
    );
}

#[tokio::test]
async fn a_level_zero_account_runs_one_bot_at_a_time() {
    let h = harness!();
    for name in ["first", "second"] {
        let bot = a_bot(USER, name);
        h.given_bot(bot.clone()).await;
        h.configs.put(
            pbtb_rust::domain::botconfig::BotConfig::from_template(
                USER.to_string(),
                bot.id.clone(),
                &a_template("v7-template"),
                NOW,
            )
            .expect("a config from the template"),
        );
    }
    let api = h.http_api_with(at_level(USER, 0));
    let start = |id: &str| request("POST", &format!("/bots/{id}/start"), Some(TOKEN), None);

    let first = api.handle(start("first")).await;
    assert_eq!(
        first.status(),
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(first.body())
    );

    let second = api.handle(start("second")).await;
    assert_eq!(second.status(), StatusCode::FORBIDDEN);
    let refused = body(&second);
    assert_eq!(refused["error"], json!("quota_exceeded"));
    assert_eq!(refused["limit"], json!(1));
    assert_eq!(h.ecs.launches().len(), 1, "the ceiling never reached ECS");

    // The bot that is on may be run again: its slot is its own.
    let again = api.handle(start("first")).await;
    assert_eq!(again.status(), StatusCode::OK);
}

// ---------------------------------------------------------------- account

#[tokio::test]
async fn me_describes_the_account_and_its_telegram_binding() {
    let h = harness!();
    h.given_link("workos", "user_01SUBJECT", USER).await;
    let api = h.http_api(TOKEN);

    let me = api.handle(get("/me")).await;
    assert_eq!(me.status(), StatusCode::OK);
    let me = body(&me);
    assert_eq!(me["user_id"], json!(USER));
    assert_eq!(
        me["telegram"],
        json!(USER),
        "the harness binds the operator's own id"
    );
    assert!(me["vip_level"].is_number());
    assert_eq!(me["role"], json!("operator"));
    assert!(
        me["identities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it == &json!({ "provider": "workos", "subject": "user_01SUBJECT" }))
    );
}

#[tokio::test]
async fn a_bind_ticket_is_a_deep_link_the_bot_redeems_for_the_caller() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    // The operator already speaks through a Telegram id; release it first:
    // an account holds one.
    let released = api
        .handle(request("DELETE", "/me/telegram", Some(TOKEN), None))
        .await;
    assert_eq!(released.status(), StatusCode::OK);
    assert_eq!(body(&released)["released"], json!(1));
    assert_eq!(body(&api.handle(get("/me")).await)["telegram"], Value::Null);

    let ticket = api
        .handle(request(
            "POST",
            "/me/telegram/bind-ticket",
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(ticket.status(), StatusCode::OK);
    let ticket = body(&ticket);
    let token = ticket["token"].as_str().expect("a token").to_string();
    assert_eq!(token.len(), 64);
    assert_eq!(
        ticket["url"],
        json!(format!("https://t.me/{BOT_USERNAME}?start={token}"))
    );

    // Whoever opens it in the bot is bound to the caller — the ticket named the
    // account; nothing in the bot's message does.
    let bind = BindTelegramUseCase::new(
        h.bots.clone(),
        h.bots.clone(),
        Arc::new(common::fakes::FixedClock(NOW)),
    );
    assert_eq!(
        bind.execute(&token, &STRANGER_ID.to_string())
            .await
            .expect("bind"),
        BindOutcome::Bound {
            user_id: USER.to_string()
        }
    );
    let identities: &dyn IdentityRepository = h.bots.as_ref();
    assert_eq!(
        identities
            .find_link(PROVIDER_TELEGRAM, &STRANGER_ID.to_string())
            .await
            .expect("find")
            .expect("bound")
            .user_id,
        USER
    );
    assert_eq!(
        body(&api.handle(get("/me")).await)["telegram"],
        json!(STRANGER_ID.to_string())
    );

    // A read-only token can look at the account but not change what it speaks
    // through.
    let api = h.http_api_with(read_only(USER));
    assert_eq!(
        api.handle(request(
            "POST",
            "/me/telegram/bind-ticket",
            Some(TOKEN),
            None
        ))
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn signup_creates_the_account_a_verified_subject_lacks_and_only_that() {
    let h = harness!();
    let issuer = FakeIssuer::start().await;
    let api = h.http_api_with(h.oauth_verifier(&issuer.issuer()).await);

    let mut claims = issuer.claims("user_01NEWCOMER", "bots:read bots:write", RESOURCE);
    claims["email"] = json!("newcomer@example.com");
    let token = issuer.token(claims);

    // Before signing up, a verified subject is nobody here.
    let refused = api
        .handle(request("GET", "/bots", Some(&token), None))
        .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let created = api
        .handle(request("POST", "/signup", Some(&token), None))
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(created.body())
    );
    let created = body(&created);
    assert_eq!(created["status"], json!("created"));
    assert_eq!(created["vip_level"], json!(0));
    let user_id = created["user_id"].as_str().expect("an id").to_string();
    assert_ne!(
        user_id, "user_01NEWCOMER",
        "the account id is not the subject"
    );

    // The same token now reaches an empty tenant of its own.
    let bots = api
        .handle(request("GET", "/bots", Some(&token), None))
        .await;
    assert_eq!(bots.status(), StatusCode::OK);
    assert_eq!(body(&bots)["bots"], json!([]));
    let me = body(&api.handle(request("GET", "/me", Some(&token), None)).await);
    assert_eq!(me["user_id"], json!(user_id));
    assert_eq!(me["telegram"], Value::Null);

    // Signing up again is the same account, not a second one.
    let again = api
        .handle(request("POST", "/signup", Some(&token), None))
        .await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(body(&again)["status"], json!("existing"));
    assert_eq!(body(&again)["user_id"], json!(user_id));

    // Signup needs a verified token like everything else.
    assert_eq!(
        api.handle(request("POST", "/signup", None, None))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let stale =
        issuer.token(issuer.claims("user_01OTHER", "bots:read", "https://elsewhere.example/"));
    assert_eq!(
        api.handle(request("POST", "/signup", Some(&stale), None))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_shared_bearer_cannot_sign_anyone_up() {
    let h = harness!();
    let api = h.http_api(TOKEN);
    // A deployment-wide token names no subject; there is nobody to create an
    // account for.
    assert_eq!(
        api.handle(request("POST", "/signup", Some(TOKEN), None))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn the_placeholders_say_so() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    let balance = api.handle(get("/bots/any/balance")).await;
    assert_eq!(balance.status(), StatusCode::NOT_IMPLEMENTED);
}

/// A v7-shaped template with one long coin and the grid parameters a real one
/// carries, so a test can assert those never come back.
fn a_template(name: &str) -> ConfigTemplate {
    ConfigTemplate {
        name: name.to_string(),
        description: Some("a strategy".to_string()),
        version: Some("1".to_string()),
        config_data: json!({
            "config_version": "v7.12.0",
            "pbtb": {
                "name": name,
                "title": "10-coin basket · Balanced · $1k",
                "title_zh": "十币组合 · 平衡 · $1k",
                "exchange": "bybit",
                "description": "a strategy",
                "strategies": [{ "name": name, "side": "long" }],
            },
            "live": {
                "user": "",
                "leverage": 3.0,
                "approved_coins": { "long": ["XRP"], "short": [] },
                "forced_mode_long": "",
                "forced_mode_short": "graceful_stop",
            },
            "bot": {
                "long": {
                    "total_wallet_exposure_limit": 1.5,
                    "entry_grid_spacing_pct": 0.06,
                    "n_positions": 1,
                },
                "short": {
                    "total_wallet_exposure_limit": 0.0,
                    "entry_grid_spacing_pct": 0.06,
                    "n_positions": 0,
                },
            },
        }),
    }
}

#[tokio::test]
async fn a_ladder_in_usdt_is_read_against_a_paper_bots_starting_balance() {
    let h = harness!();
    let paper = a_paper_bot(USER, "pp");
    let real = a_bot(USER, "real");
    for bot in [&paper, &real] {
        h.given_bot(bot.clone()).await;
        put_config(
            &h,
            bot,
            json!({
                "engine": { "name": "pbtb", "major": 1 },
                "pbtb": { "name": "tpl", "exchange": "bybit" },
                "live": { "user": "" },
                "strategy": {
                    "side": "short",
                    "ladder": { "initial": { "quote": 60.0 }, "max_legs": 1 },
                    "risk": { "max_positions": 5 }
                },
            }),
        );
    }
    let api = h.http_api(TOKEN);
    let caps = |detail: Value| detail["config"]["exposure_caps"].clone();

    let of_paper = caps(body(&api.handle(get("/bots/pp")).await));
    let funds = paper.paper_balance().expect("a paper bot has a balance");
    assert_eq!(
        of_paper,
        json!([{ "side": "short", "limit": 300.0 / funds, "usdt": null, "implied": true }])
    );
    let of_real = caps(body(&api.handle(get("/bots/real")).await));
    assert_eq!(
        of_real,
        json!([{ "side": "short", "limit": null, "usdt": 300.0, "implied": true }])
    );
}

#[tokio::test]
async fn a_spike_strategys_rules_reach_the_operator_alone() {
    let h = harness!();
    let bot = a_paper_bot(USER, "pp");
    h.given_bot(bot.clone()).await;
    put_config(
        &h,
        &bot,
        json!({
            "engine": { "name": "pbtb", "major": 1 },
            "pbtb": { "name": "tpl", "exchange": "bybit" },
            "live": { "user": "" },
            "strategy": {
                "side": "short",
                "entry": { "spike": { "rise": 0.5 } },
                "exit": { "stop_loss": 2.0 },
                "ladder": { "initial": { "balance_fraction": 0.5 }, "max_legs": 1 },
                "risk": { "max_positions": 2 }
            },
        }),
    );

    let operator = h.http_api(TOKEN);
    let member = h.http_api_with(at_level(USER, 9));
    for path in ["/bots/pp", "/overview"] {
        let config = |v: Value| match path {
            "/overview" => v["bots"][0]["config"].clone(),
            _ => v["config"].clone(),
        };
        let seen = config(body(&operator.handle(get(path)).await));
        assert_eq!(seen["rules"]["spike"]["rise"], json!(0.5), "{path}");
        assert_eq!(seen["rules"]["exit"]["stop_loss"], json!(2.0), "{path}");
        assert_eq!(seen["rules"]["risk"]["max_positions"], json!(2), "{path}");
        assert_eq!(seen["rules"]["ladder"]["max_legs"], json!(1), "{path}");
        assert!(seen["fingerprint"].is_string(), "{path}");
        let withheld = config(body(&member.handle(get(path)).await));
        assert!(withheld.is_object(), "{path}");
        assert_eq!(withheld.get("rules"), None, "{path}");
        assert_eq!(withheld.get("fingerprint"), None, "{path}");
    }
}

// ---------------------------------------------------------------- alerts

fn confirm_alert(id: &Value) -> Request<Bytes> {
    request(
        "POST",
        "/alerts/confirm",
        Some(TOKEN),
        Some(json!({ "id": id })),
    )
}

/// A check of yesterday's close, whose spell began `days` closes ago.
fn above_average(days: u32) -> MarketTrend {
    let last_day = NOW / DAY_SECS - 1;
    MarketTrend {
        last_day,
        close: 110.0,
        average: 100.0,
        spells: vec![Spell {
            first_day: last_day + 1 - i64::from(days),
            days,
            ended: false,
        }],
    }
}

#[tokio::test]
async fn a_market_alert_stays_until_confirmed_and_the_review_comes_as_another() {
    let h = harness!();
    let api = h.http_api(TOKEN);
    *h.market_trend.0.lock().unwrap() = Some(above_average(3));

    let first = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(first.as_array().map(Vec::len), Some(1), "{first}");
    assert_eq!(first[0]["kind"], json!("btc_above_average"));
    assert_eq!(first[0]["review"], json!(false));
    assert_eq!(first[0]["days"], json!(3));
    assert_eq!(body(&api.handle(get("/alerts")).await)["alerts"], first);

    let confirmed = api.handle(confirm_alert(&first[0]["id"])).await;
    assert_eq!(confirmed.status(), StatusCode::OK);
    assert_eq!(body(&api.handle(get("/alerts")).await)["alerts"], json!([]));

    *h.market_trend.0.lock().unwrap() = Some(above_average(14));
    let review = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(review[0]["review"], json!(true));

    // The confirmations sit beside the bots without being read as any.
    assert_eq!(body(&api.handle(get("/bots")).await)["bots"], json!([]));
}

#[tokio::test]
async fn a_check_that_was_not_made_is_shown_and_cannot_be_confirmed() {
    let h = harness!();
    let api = h.http_api(TOKEN);

    let never = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(
        never,
        json!([{ "kind": "check_missing", "id": null, "last_day": null }])
    );

    let mut late = above_average(3);
    late.last_day -= 3;
    late.spells.clear();
    let day = late.last_day * DAY_SECS;
    *h.market_trend.0.lock().unwrap() = Some(late);
    let overdue = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(overdue[0]["last_day"], json!(day));

    let refused = api.handle(confirm_alert(&json!("check_missing"))).await;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_member_is_told_of_their_own_stopped_bot_and_nothing_else() {
    let h = harness!();
    let mut down = a_bot(USER, "down");
    down.enabled = true;
    let mut off = a_bot(USER, "off");
    off.enabled = false;
    let mut theirs = a_bot(SOMEONE_ELSE, "theirs");
    theirs.enabled = true;
    for bot in [&down, &off, &theirs] {
        h.given_bot(bot.clone()).await;
        let row = BotRuntime::stopped(bot.user_id.clone(), bot.id.clone(), 1, NOW - 60);
        seen(&h, &row).await;
    }
    let api = h.http_api_with(at_level(USER, 0));

    let alerts = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(alerts.as_array().map(Vec::len), Some(1), "{alerts}");
    assert_eq!(alerts[0]["kind"], json!("bot_down"));
    assert_eq!(alerts[0]["bot_id"], json!(down.id));
    assert_eq!(alerts[0]["since"], json!(NOW - 60));

    let confirmed = api.handle(confirm_alert(&alerts[0]["id"])).await;
    assert_eq!(confirmed.status(), StatusCode::OK);
    assert_eq!(body(&api.handle(get("/alerts")).await)["alerts"], json!([]));

    // Stopping again is news again.
    let again = BotRuntime::stopped(USER.into(), down.id.clone(), 2, NOW);
    seen(&h, &again).await;
    let alerts = body(&api.handle(get("/alerts")).await)["alerts"].clone();
    assert_eq!(alerts[0]["since"], json!(NOW));
}

#[tokio::test]
async fn confirming_an_alert_needs_the_write_scope() {
    let h = harness!();
    let api = h.http_api_with(read_only(USER));
    let refused = api.handle(confirm_alert(&json!("x"))).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}
