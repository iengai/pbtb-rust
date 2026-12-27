//! Market data recorder (`pbtb-rec`): keeps the Bybit and Hyperliquid data
//! that cannot be downloaded later, as gzip JSON lines in S3.

pub mod bybit;
pub mod dedup;
pub mod depth;
pub mod health;
pub mod hl;
pub mod sink;
pub mod store;

/// Dataset names; each is a key prefix under the recorder's root.
pub mod dataset {
    pub const BYBIT_LIQUIDATION: &str = "bybit/liquidation";
    pub const BYBIT_TICKERS: &str = "bybit/tickers";
    pub const BYBIT_INSTRUMENTS: &str = "bybit/instruments";
    /// Depth summary of every perpetual (`depth::summary`).
    pub const BYBIT_DEPTH: &str = "bybit/depth";
    /// Whole books of the symbols that are moving hard (`depth::Hot`).
    pub const BYBIT_ORDERBOOK: &str = "bybit/orderbook";
    pub const HL_ASSET_CTXS: &str = "hl/asset_ctxs";
    pub const HL_LEADERBOARD: &str = "hl/leaderboard";
    pub const HL_POSITIONS: &str = "hl/positions";
    /// When a stream dropped and why, so a reader can tell a gap from a
    /// quiet market.
    pub const GAPS: &str = "gaps";
}
