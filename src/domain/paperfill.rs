//! The trades of a paper bot's simulated account. They reach no exchange, so
//! the account's own record is the only place they can be read back from.

use crate::domain::error::DomainError;
use async_trait::async_trait;
use serde::Serialize;

/// The [`PaperFill::reason`] of a funding settlement.
pub const FUNDING: &str = "funding";
/// The [`PaperFill::reason`] of a fill that liquidated a position, or closed a
/// liquidated paper account.
pub const LIQUIDATION: &str = "liquidation";

/// One fill, simulated by a runtime or read from a real account
/// ([`crate::domain::livefill`]), in one shape; or, with the
/// reason [`FUNDING`], one funding settlement, which moves the balance as a
/// fill does but trades nothing: `qty` is the position it was paid on,
/// `price` the price that valued it, and `pnl` what the position received,
/// negative when it paid.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaperFill {
    /// Fill time, Unix milliseconds (UTC).
    pub ts_ms: i64,
    pub symbol: String,
    /// The order's side: `buy` or `sell`; empty on a funding settlement.
    pub side: String,
    /// The position it trades: `long` or `short`.
    pub position_side: String,
    pub qty: f64,
    pub price: f64,
    /// In the settlement coin (USDT).
    pub fee: f64,
    /// Realized PnL of a closing fill, before the fee; zero on an opening
    /// one. `None` where it cannot be told.
    pub pnl: Option<f64>,
    /// The rate of a funding settlement; `None` on a fill.
    pub funding_rate: Option<f64>,
    /// Why the order was placed: passivbot's order type (`entry_grid_normal_long`,
    /// `close_unstuck_short`, ...) or the self-built engine's reason
    /// (`entry`, `take_profit`, ...), [`FUNDING`] or [`LIQUIDATION`] on both;
    /// `adl` or `delivery` where a real exchange closed the position;
    /// `unknown` when it cannot be told.
    pub reason: String,
    /// Resting order filled as maker (`true`) or crossing order as taker.
    /// `None` where the runtime does not record it.
    pub maker: Option<bool>,
    /// The runtime whose simulated account made the fill, `rs`, `py` or
    /// `pbtb1` (a bot moved between runtimes keeps one account per runtime), or
    /// the exchange a real account's was read from, `bybit`.
    pub source: &'static str,
}

impl PaperFill {
    pub fn is_funding(&self) -> bool {
        self.reason == FUNDING
    }
}

/// Sums over an account's history. Funding is in `funding` alone: it is
/// neither a trade nor realized PnL.
#[derive(Debug, Clone, PartialEq)]
pub struct PaperTotals {
    pub trades: usize,
    pub fees: f64,
    /// Before fees; `None` when any fill lacks its PnL, so it is never a
    /// partial sum.
    pub realized_pnl: Option<f64>,
    /// Net funding received; negative when the account paid.
    pub funding: f64,
}

impl PaperTotals {
    pub fn of(fills: &[PaperFill]) -> Self {
        let mut totals = Self {
            trades: 0,
            fees: 0.0,
            realized_pnl: Some(0.0),
            funding: 0.0,
        };
        for f in fills {
            if f.is_funding() {
                totals.funding += f.pnl.unwrap_or(0.0);
                continue;
            }
            totals.trades += 1;
            totals.fees += f.fee;
            totals.realized_pnl = totals.realized_pnl.zip(f.pnl).map(|(sum, pnl)| sum + pnl);
        }
        totals
    }

    /// Realized PnL after fees and funding; `None` where it cannot be told.
    pub fn net(&self) -> Option<f64> {
        self.realized_pnl.map(|pnl| pnl - self.fees + self.funding)
    }
}

/// A simulated account that was closed when the bot was started over, kept
/// for its history. Its money has nothing to do with the running account's.
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedPaperAccount {
    pub started_ms: i64,
    pub starting_balance: f64,
    /// Every fill and funding settlement it recorded, oldest first.
    pub fills: Vec<PaperFill>,
}

/// A simulated account as its runtime last saved it, or a real one as the
/// collector last read it ([`crate::domain::livefill`]). Unrealized PnL is left to
/// the reader: the record holds no market price.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaperAccount {
    /// When it was last saved or read, Unix milliseconds (UTC).
    pub saved_ms: i64,
    /// Realized balance in the settlement coin (USDT): the starting balance
    /// plus realized PnL less fees and, on `rs` and `pbtb1`, net funding paid.
    /// Of a real account, its worth in the settlement coin without open PnL,
    /// other coins included.
    pub balance: f64,
    /// What a simulated account opened with; `None` where its record does not
    /// say, and on a real account.
    #[serde(skip)]
    pub starting_balance: Option<f64>,
    pub positions: Vec<PaperPosition>,
    /// The orders waiting to fill; `None` where they were not read.
    pub orders: Option<Vec<AccountOrder>>,
    /// The runtime that keeps it, as in [`PaperFill::source`].
    pub source: &'static str,
}

impl PaperAccount {
    /// What the account has realized since it opened, after fees and funding.
    /// `opened_with` stands in for a starting balance the record lacks: a
    /// bot's settings can name another one while its account runs on.
    pub fn net_since_opening(&self, opened_with: Option<f64>) -> Option<f64> {
        self.starting_balance
            .or(opened_with)
            .map(|start| self.balance - start)
    }
}

/// One open position of a [`PaperAccount`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaperPosition {
    pub symbol: String,
    /// `long` or `short`.
    pub position_side: String,
    /// Base quantity, always positive.
    pub qty: f64,
    /// Average entry price.
    pub entry_price: f64,
}

/// One order of a [`PaperAccount`] that waits for its price.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountOrder {
    pub symbol: String,
    /// `buy` or `sell`.
    pub side: String,
    /// The position it opens, adds to or closes: `long` or `short`.
    pub position_side: String,
    /// What is left to fill, in the base coin; zero where the exchange closes
    /// the whole position whatever its size.
    pub qty: f64,
    /// The limit price, or of a conditional order the price that triggers it.
    pub price: f64,
    /// Whether it waits for a trigger instead of resting in the book.
    pub conditional: bool,
    /// Why it was placed, as in [`PaperFill::reason`].
    pub reason: String,
}

/// Read access to what a paper bot's simulated account has recorded (its
/// fills, balance, open positions and orders), keyed by tenant and bot.
#[async_trait]
pub trait PaperFillRepository: Send + Sync {
    /// Every recorded fill and funding settlement, oldest first. Empty when the bot has not traded.
    async fn list(&self, user_id: &str, bot_id: &str) -> Result<Vec<PaperFill>, DomainError>;

    /// The running account: of a bot that was moved between runtimes, the one
    /// saved last. `None` when no runtime has saved one.
    async fn account(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Option<PaperAccount>, DomainError>;

    /// The accounts the bot had before the running one, oldest first.
    async fn list_closed(
        &self,
        user_id: &str,
        bot_id: &str,
    ) -> Result<Vec<ClosedPaperAccount>, DomainError>;
}
