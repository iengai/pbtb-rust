use pbtb_rust::config::hyperliquid::HyperliquidConfig;
use pbtb_rust::config::s3::S3Config;
use serde::Deserialize;

/// Config for the daily market-data Lambda: the Hyperliquid 1m candles and the
/// Bybit turnover table. Populated from `APP__*` env vars by `pbtb_rust::config::configs::load_config`.
#[derive(Debug, Deserialize)]
pub struct HlCandleCollectorConfig {
    /// The bot-configs bucket, read for its `predefined/` templates only.
    pub s3: S3Config,
    /// Only `base_url` is read.
    #[serde(default)]
    pub hyperliquid: HyperliquidConfig,
    pub candles: CandlesConfig,
    #[serde(default)]
    pub turnover: TurnoverConfig,
}

#[derive(Debug, Deserialize)]
pub struct CandlesConfig {
    /// The private market-data bucket: it holds the candle day objects, the
    /// market recorder's tickers the turnover job reads and the table it writes.
    pub bucket_name: String,
    /// Key prefix above `<COIN>/<YYYY-MM-DD>.json`.
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,
    /// Pause after every candle request. A day of 1m candles weighs about 44
    /// against Hyperliquid's 1200 per minute per IP, so a catch-up run of
    /// several days per coin needs roughly 2.2 s between requests.
    #[serde(default = "default_request_interval_ms")]
    pub request_interval_ms: u64,
}

/// Where the turnover job reads and writes inside `candles.bucket_name`.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct TurnoverConfig {
    /// Key prefix above `dt=<YYYY-MM-DD>/`, the market recorder's Bybit tickers.
    pub tickers_prefix: String,
    /// Key of the table, rewritten by every run.
    pub key: String,
}

impl Default for TurnoverConfig {
    fn default() -> Self {
        Self {
            tickers_prefix: "live/bybit/tickers".to_string(),
            key: "derived/bybit/turnover_14d.json".to_string(),
        }
    }
}

fn default_key_prefix() -> String {
    "hyperliquid/1m".to_string()
}

fn default_request_interval_ms() -> u64 {
    2500
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_turnover_section_may_be_absent_or_partial() {
        let base = json!({
            "s3": {"endpoint_url": "", "region": "r", "bucket_name": "configs"},
            "candles": {"bucket_name": "market"},
        });
        let cfg: HlCandleCollectorConfig = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(cfg.turnover.tickers_prefix, "live/bybit/tickers");
        assert_eq!(cfg.turnover.key, "derived/bybit/turnover_14d.json");

        let mut partial = base;
        partial["turnover"] = json!({"key": "k.json"});
        let cfg: HlCandleCollectorConfig = serde_json::from_value(partial).unwrap();
        assert_eq!(cfg.turnover.key, "k.json");
        assert_eq!(cfg.turnover.tickers_prefix, "live/bybit/tickers");
    }
}
