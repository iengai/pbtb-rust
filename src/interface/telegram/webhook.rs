//! The push entrance: Telegram POSTs each update here instead of the bot
//! polling for it.
//!
//! The URL is public, so the secret Telegram echoes in a header (set together
//! with the webhook) is what tells its requests from anyone else's. Without that
//! check a stranger could post an update naming any sender and drive that
//! account's bots.
use std::ops::ControlFlow;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use subtle::ConstantTimeEq;
use teloxide::dispatching::UpdateHandler;
use teloxide::prelude::*;
use teloxide::types::{Me, UpdateKind};

use super::router;
use crate::domain::clock::Clock;
use crate::domain::conversation::InboundUpdateRepository;

const SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";

/// How long a claimed update id is remembered. Telegram drops an undelivered
/// update after 24 hours, so no repeat arrives later than that.
const UPDATE_CLAIM_TTL: i64 = 48 * 60 * 60;

/// Builds the Bot API client one update is answered with.
///
/// Per update rather than shared: a function frozen between invocations keeps
/// pooled connections whose peer hung up meanwhile, and the first send on one
/// fails.
pub type BotFactory = Arc<dyn Fn() -> Bot + Send + Sync>;

pub struct Webhook {
    secret: String,
    updates: Arc<dyn InboundUpdateRepository>,
    clock: Arc<dyn Clock>,
    bot: BotFactory,
    schema: UpdateHandler<DependencyMap>,
    deps: DependencyMap,
}

impl Webhook {
    /// `deps` is [`router::deps_map`]'s. Panics when a handler extracts a value
    /// nothing provides, as building the polling dispatcher does, so a wiring
    /// mistake fails at startup rather than on the first tap that needs it.
    pub fn new(
        secret: String,
        updates: Arc<dyn InboundUpdateRepository>,
        clock: Arc<dyn Clock>,
        bot: BotFactory,
        me: Me,
        mut deps: DependencyMap,
        site_url: String,
    ) -> Self {
        let schema = router::schema(site_url);
        deps.insert(me);
        dptree::type_check(
            schema.sig(),
            &deps,
            &[dptree::Type::of::<Bot>(), dptree::Type::of::<Update>()],
        );
        Self {
            secret,
            updates,
            clock,
            bot,
            schema,
            deps,
        }
    }

    /// Answer one HTTP request, having carried the update out.
    ///
    /// Any status but 2xx makes Telegram send the update again, so everything
    /// past the claim is a 200 whatever became of it: a handler reports its own
    /// failure to the chat.
    pub async fn handle(&self, request: Request<Bytes>) -> Response<Bytes> {
        if !self.is_from_telegram(&request) {
            return status(StatusCode::UNAUTHORIZED);
        }
        if request.method() != Method::POST {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        // The body is never logged: a message can be an exchange secret key.
        let update: Update = match serde_json::from_slice(request.body()) {
            Ok(update) => update,
            Err(_) => {
                tracing::error!("an update from telegram did not parse; dropped");
                return status(StatusCode::OK);
            }
        };
        let update_id = update.id.0;
        if matches!(update.kind, UpdateKind::Error(_)) {
            tracing::error!(
                update_id,
                "an update is of a kind teloxide cannot read; dropped"
            );
            return status(StatusCode::OK);
        }

        let expires_at = self.clock.now() + UPDATE_CLAIM_TTL;
        match self.updates.claim_update(update_id, expires_at).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(update_id, "update delivered again; already taken up");
                return status(StatusCode::OK);
            }
            Err(e) => {
                tracing::error!(update_id, error = %e, "cannot claim an update; telegram will resend it");
                return status(StatusCode::INTERNAL_SERVER_ERROR);
            }
        }

        let mut deps = self.deps.clone();
        deps.insert((self.bot)());
        deps.insert(update);
        if let ControlFlow::Continue(_) = self.schema.dispatch(deps).await {
            tracing::warn!(update_id, "no handler took the update");
        }
        status(StatusCode::OK)
    }

    fn is_from_telegram(&self, request: &Request<Bytes>) -> bool {
        request
            .headers()
            .get(SECRET_HEADER)
            .is_some_and(|given| bool::from(given.as_bytes().ct_eq(self.secret.as_bytes())))
    }
}

fn status(code: StatusCode) -> Response<Bytes> {
    let mut response = Response::new(Bytes::new());
    *response.status_mut() = code;
    response
}
