use std::sync::Arc;

use aws_lambda_events::event::eventbridge::EventBridgeEvent;
use lambda_runtime::{Error, LambdaEvent, run, service_fn};

use crate::config::DailyPnlSnapshotConfig;
use pbtb_rust::config::configs::load_config;
use pbtb_rust::domain::SystemClock;
use pbtb_rust::infra::client::{create_dynamodb_client, create_s3_client};
use pbtb_rust::infra::{
    DynamoBotRepository, S3ApiKeyRepository, S3ExposureRepository, S3PaperFillRepository,
    S3ShowcaseStore,
};
use pbtb_rust::observability::Telemetry;

mod archive;
mod bybit;
mod config;
mod event_handler;
mod exposure;
mod hyperliquid;
mod model;
mod paper;
mod s3_writer;

/// Cold-start state, reused across warm invocations.
#[derive(Clone)]
pub struct AppState {
    configs: Arc<DailyPnlSnapshotConfig>,
    /// Concrete repo: `find_all` (bot enumeration) and `list_for_bot` (the
    /// config-switch timeline) are both read off it.
    bots: Arc<DynamoBotRepository>,
    /// Reads each bot's credentials from the encrypted S3 store: the Bybit
    /// key and secret, or the Hyperliquid account address (its API wallet key
    /// is never used here).
    api_keys: Arc<S3ApiKeyRepository>,
    paper_fills: Arc<S3PaperFillRepository>,
    /// Each tenant's current exposures, in the chart bucket.
    exposures: Arc<S3ExposureRepository>,
    /// Writes the per-bot chart JSON to the chart bucket and the raw history
    /// to the archive bucket (the client is shared with the config store
    /// above, the bucket names are not).
    s3: aws_sdk_s3::Client,
    /// The chart bucket's showcase halves, in the layout the API's showcase
    /// switch writes too.
    showcase: Arc<S3ShowcaseStore>,
    http: reqwest::Client,
}

pub(crate) fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let telemetry = Arc::new(Telemetry::init("daily-pnl-snapshot"));

    // Cold-start init: run once.
    let configs: DailyPnlSnapshotConfig =
        load_config().map_err(|e| Error::from(format!("Failed to load configs: {e:#}")))?;

    let dynamodb_client = create_dynamodb_client(&configs.dynamodb).await;
    let bots = Arc::new(DynamoBotRepository::new(
        dynamodb_client,
        configs.dynamodb.table_name.clone(),
    ));

    let s3_client = create_s3_client(&configs.s3).await;
    let api_keys = Arc::new(S3ApiKeyRepository::new(
        s3_client.clone(),
        configs.s3.bucket_name.clone(),
    ));

    let paper_fills = Arc::new(S3PaperFillRepository::new(
        s3_client.clone(),
        configs.s3.bucket_name.clone(),
    ));

    let showcase = Arc::new(S3ShowcaseStore::new(
        s3_client.clone(),
        &configs.chart,
        Arc::new(SystemClock),
    ));

    let exposures = Arc::new(S3ExposureRepository::new(
        s3_client.clone(),
        configs.chart.bucket_name.clone(),
        configs.chart.key_prefix.clone(),
    ));

    let http = reqwest::Client::builder()
        .build()
        .map_err(|e| Error::from(format!("Failed to build HTTP client: {e}")))?;

    let state = Arc::new(AppState {
        configs: Arc::new(configs),
        bots,
        api_keys,
        paper_fills,
        exposures,
        s3: s3_client,
        showcase,
        http,
    });

    run(service_fn(move |event: LambdaEvent<EventBridgeEvent>| {
        let state = state.clone();
        let telemetry = telemetry.clone();
        async move {
            let result = event_handler::function_handler(event, state).await;
            telemetry.flush();
            result
        }
    }))
    .await
}
