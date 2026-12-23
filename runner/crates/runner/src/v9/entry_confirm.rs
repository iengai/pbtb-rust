//! Acknowledged entries that vanish from the open orders before their fill
//! reaches the account reads (passivbot #2521, `live/entry_confirmation.py`,
//! after v9.0.0).
//!
//! Planning on such reads would place the same entry again on top of a
//! position that is already larger. New entries on that symbol and side wait
//! until the order rests again, or it is complete (filled in full, or its
//! cancel acknowledged) and the position has its fills, and for at most
//! [`MAX_WAIT_MS`]. An order the exchange drops without a fill (a late
//! post-only rejection) waits the full time, as in passivbot. Closes and
//! cancels never wait.

use crate::execute::WaveReport;
use crate::reconcile::{OrderRec, Plan};
use pb_exchange_bybit::{Fill, OpenOrder, Position, PositionSide, Side};

pub const MAX_WAIT_MS: u64 = 300_000;

#[derive(Debug, Clone)]
struct Entry {
    id: String,
    symbol: String,
    pside: PositionSide,
    qty: f64,
    /// Position size in the reads the entry was planned on.
    before: f64,
    /// Time of the newest fill of its side in those reads.
    known_ms: u64,
    /// Quantity the open orders have shown as filled.
    seen_filled: f64,
    cancelled: bool,
    missing_since: Option<u64>,
}

#[derive(Debug, Default)]
pub struct EntryConfirmations {
    entries: Vec<Entry>,
}

impl EntryConfirmations {
    /// Follow what the executor sent for a plan made on `fills` and
    /// `positions`.
    pub fn record(&mut self, report: &WaveReport, fills: &[Fill], positions: &[Position]) {
        for id in &report.cancelled {
            self.cancelled(id);
        }
        for o in &report.created {
            self.acknowledged(o, fills, positions);
        }
    }

    /// Defer the planned entries of every side that must wait.
    pub fn defer(&self, plan: &mut Plan, hedge_mode: bool) {
        for o in std::mem::take(&mut plan.creates) {
            if !o.reduce_only && self.blocks(&o.symbol, o.pside, hedge_mode) {
                plan.deferred_orders.push((o, "entry_missing"));
            } else {
                plan.creates.push(o);
            }
        }
    }

    /// Follow an acknowledged create; closes and orders without an exchange
    /// id are ignored. `fills` and `positions` are the reads it was planned
    /// on.
    fn acknowledged(&mut self, order: &OrderRec, fills: &[Fill], positions: &[Position]) {
        let Some(id) = order.id.clone().filter(|id| !id.is_empty()) else {
            return;
        };
        if order.reduce_only {
            return;
        }
        self.entries.push(Entry {
            id,
            symbol: order.symbol.clone(),
            pside: order.pside,
            qty: order.qty,
            before: positions
                .iter()
                .find(|p| p.symbol == order.symbol && p.pside == order.pside)
                .map_or(0.0, |p| p.size.abs()),
            known_ms: fills
                .iter()
                .filter(|f| f.symbol == order.symbol && f.pside == order.pside)
                .map(|f| f.timestamp_ms)
                .max()
                .unwrap_or(0),
            seen_filled: 0.0,
            cancelled: false,
            missing_since: None,
        });
    }

    /// The exchange acknowledged the cancel of a resting order. An order it
    /// reported already gone is not one: that order may have filled.
    fn cancelled(&mut self, id: &str) {
        for e in self.entries.iter_mut().filter(|e| e.id == id) {
            e.cancelled = true;
        }
    }

    /// Compare the followed entries with one cycle's account reads.
    pub fn observe(
        &mut self,
        open: &[OpenOrder],
        fills: &[Fill],
        positions: &[Position],
        now: u64,
    ) {
        self.entries.retain_mut(|e| {
            if let Some(o) = open.iter().find(|o| o.id == e.id) {
                // An open order's `qty` is what is left of it.
                e.seen_filled = e.seen_filled.max(e.qty - o.qty);
                // A return after an absence disproves the cancel.
                if e.missing_since.take().is_some() {
                    e.cancelled = false;
                }
                return true;
            }
            if e.settled(fills, positions) {
                return false;
            }
            let since = *e.missing_since.get_or_insert_with(|| {
                tracing::info!(symbol = %e.symbol, pside = ?e.pside, id = %e.id, "[order] acknowledged entry missing; holding entries on this side until it is accounted for");
                now
            });
            let expired = now.saturating_sub(since) >= MAX_WAIT_MS;
            if expired {
                tracing::warn!(symbol = %e.symbol, pside = ?e.pside, id = %e.id, "[order] missing entry never accounted for; planning on the current account reads");
            }
            !expired
        });
    }

    /// Whether a new entry on this side must wait. In one-way mode both
    /// directions of the symbol share the position.
    fn blocks(&self, symbol: &str, pside: PositionSide, hedge_mode: bool) -> bool {
        self.entries.iter().any(|e| {
            e.missing_since.is_some() && e.symbol == symbol && (!hedge_mode || e.pside == pside)
        })
    }
}

impl Entry {
    /// Its execution is complete in the fills and the position has it. A
    /// cancelled entry may be filled in part or not at all.
    fn settled(&self, fills: &[Fill], positions: &[Position]) -> bool {
        let tolerance = (self.before + self.qty) * 1e-9;
        let (mut filled, mut net, mut last) = (0.0, 0.0, None);
        for f in fills {
            if f.symbol != self.symbol || f.pside != self.pside {
                continue;
            }
            if f.order_id == self.id {
                filled += f.qty.abs();
                last = last.max(Some(f.timestamp_ms));
            }
            if f.timestamp_ms > self.known_ms {
                let adds = (f.pside == PositionSide::Long) == (f.side == Side::Buy);
                net += if adds { f.qty.abs() } else { -f.qty.abs() };
            }
        }
        let complete = if self.cancelled {
            self.seen_filled
        } else {
            self.qty
        };
        if filled + tolerance < complete {
            return false;
        }
        let Some(last) = last else {
            return true;
        };
        let position = positions
            .iter()
            .find(|p| p.symbol == self.symbol && p.pside == self.pside);
        let size = position.map_or(0.0, |p| p.size.abs());
        position
            .and_then(|p| p.updated_ms)
            .is_some_and(|t| t >= last)
            || (size - self.before - net).abs() <= tolerance
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(id: &str, reduce_only: bool) -> OrderRec {
        OrderRec {
            symbol: "A".into(),
            side: Side::Buy,
            pside: PositionSide::Long,
            qty: 2.0,
            price: 1.0,
            reduce_only,
            limit: true,
            pb_order_type: "entry_grid_normal_long".into(),
            risk_critical: false,
            churn_evidenced: false,
            market_distance: None,
            id: Some(id.into()),
            custom_id: None,
        }
    }

    fn open(id: &str) -> OpenOrder {
        OpenOrder {
            id: id.into(),
            client_id: None,
            symbol: "A".into(),
            side: Side::Buy,
            pside: PositionSide::Long,
            qty: 2.0,
            price: 1.0,
            reduce_only: false,
            created_ms: None,
        }
    }

    fn fill(order_id: &str, side: Side, qty: f64, at: u64) -> Fill {
        Fill {
            id: format!("{order_id}-{at}"),
            order_id: order_id.into(),
            client_id: None,
            symbol: "A".into(),
            side,
            pside: PositionSide::Long,
            qty,
            price: 1.0,
            fee: 0.0,
            is_maker: true,
            timestamp_ms: at,
        }
    }

    fn position(size: f64, updated_ms: u64) -> Position {
        Position {
            symbol: "A".into(),
            pside: PositionSide::Long,
            size,
            entry_price: 1.0,
            leverage: None,
            margin_mode: None,
            updated_ms: Some(updated_ms),
        }
    }

    fn followed(before: f64) -> EntryConfirmations {
        let mut c = EntryConfirmations::default();
        let positions = [position(before, 5)];
        c.acknowledged(
            &order("x", false),
            &[fill("old", Side::Buy, 1.0, 5)],
            &positions,
        );
        c
    }

    fn held(c: &EntryConfirmations) -> bool {
        c.blocks("A", PositionSide::Long, true)
    }

    #[test]
    fn a_missing_entry_holds_its_side_until_fill_and_position_agree() {
        let mut c = followed(1.0);
        c.observe(&[open("x")], &[], &[position(1.0, 5)], 10);
        assert!(!held(&c));
        // Gone, with neither the fill nor the position yet.
        c.observe(&[], &[], &[position(1.0, 5)], 20);
        assert!(held(&c));
        assert!(!c.blocks("A", PositionSide::Short, true));
        assert!(c.blocks("A", PositionSide::Short, false));
        assert!(!c.blocks("B", PositionSide::Long, true));
        // The fill arrives before the position does.
        let fills = [fill("x", Side::Buy, 2.0, 15)];
        c.observe(&[], &fills, &[position(1.0, 5)], 30);
        assert!(held(&c));
        c.observe(&[], &fills, &[position(3.0, 15)], 40);
        assert!(!held(&c) && c.entries.is_empty());
    }

    #[test]
    fn a_partial_fill_does_not_settle_a_missing_entry() {
        let mut c = followed(0.0);
        c.observe(
            &[],
            &[fill("x", Side::Buy, 1.0, 15)],
            &[position(1.0, 15)],
            20,
        );
        assert!(held(&c));
        c.cancelled("x");
        c.observe(
            &[],
            &[fill("x", Side::Buy, 1.0, 15)],
            &[position(1.0, 15)],
            30,
        );
        assert!(!held(&c));
    }

    /// The open orders showed half of it filled before the cancel; that half
    /// is not in the fills yet.
    #[test]
    fn a_cancelled_entry_waits_for_the_fill_its_order_showed() {
        let mut c = followed(0.0);
        let half = OpenOrder {
            qty: 1.0,
            ..open("x")
        };
        c.observe(&[half], &[], &[], 10);
        assert!(!held(&c));
        c.cancelled("x");
        c.observe(&[], &[], &[], 20);
        assert!(held(&c));
        let fills = [fill("x", Side::Buy, 1.0, 9)];
        c.observe(&[], &fills, &[], 30);
        assert!(held(&c));
        c.observe(&[], &fills, &[position(1.0, 9)], 40);
        assert!(!held(&c));
    }

    #[test]
    fn a_sent_wave_is_followed_and_only_its_sides_entries_are_deferred() {
        let mut c = EntryConfirmations::default();
        let sent = WaveReport {
            created: vec![order("x", false)],
            ..Default::default()
        };
        c.record(&sent, &[], &[]);
        c.observe(&[], &[], &[], 10);
        let other = OrderRec {
            symbol: "B".into(),
            ..order("b", false)
        };
        let planned = || Plan {
            creates: vec![order("n", false), order("tp", true), other.clone()],
            ..Default::default()
        };
        let mut plan = planned();
        c.defer(&mut plan, true);
        assert_eq!(plan.creates, vec![order("tp", true), other.clone()]);
        assert_eq!(
            plan.deferred_orders,
            vec![(order("n", false), "entry_missing")]
        );
        let cancel = WaveReport {
            cancelled: vec!["x".into()],
            ..Default::default()
        };
        c.record(&cancel, &[], &[]);
        c.observe(&[], &[], &[], 20);
        let mut plan = planned();
        c.defer(&mut plan, true);
        assert_eq!(plan.creates.len(), 3);
    }

    #[test]
    fn an_acknowledged_cancel_without_fills_settles_at_once() {
        let mut c = followed(0.0);
        c.cancelled("x");
        c.observe(&[], &[], &[], 20);
        assert!(!held(&c) && c.entries.is_empty());
    }

    #[test]
    fn a_position_opened_and_closed_again_settles() {
        let mut c = followed(1.0);
        let fills = [
            fill("old", Side::Buy, 1.0, 5),
            fill("x", Side::Buy, 2.0, 15),
            fill("tp", Side::Sell, 3.0, 18),
        ];
        c.observe(&[], &fills[..2], &[], 17);
        assert!(held(&c));
        c.observe(&[], &fills, &[], 20);
        assert!(!held(&c));
    }

    #[test]
    fn the_wait_ends_when_the_order_returns_or_after_the_limit() {
        let mut c = followed(0.0);
        c.observe(&[], &[], &[], 1_000);
        assert!(held(&c));
        c.observe(&[open("x")], &[], &[], 2_000);
        assert!(!held(&c));
        // The limit counts from the latest disappearance.
        c.observe(&[], &[], &[], 10_000);
        c.observe(&[], &[], &[], 10_000 + MAX_WAIT_MS - 1);
        assert!(held(&c));
        c.observe(&[], &[], &[], 10_000 + MAX_WAIT_MS);
        assert!(!held(&c) && c.entries.is_empty());
    }

    /// Another entry's fill does not stand in for this one's.
    #[test]
    fn a_position_grown_by_another_entry_does_not_settle() {
        let mut c = followed(1.0);
        let fills = [
            fill("other", Side::Buy, 2.0, 14),
            fill("x", Side::Buy, 2.0, 15),
        ];
        c.observe(&[], &fills, &[position(3.0, 14)], 20);
        assert!(held(&c));
        c.observe(&[], &fills, &[position(5.0, 14)], 30);
        assert!(!held(&c));
    }

    #[test]
    fn closes_are_not_followed() {
        let mut c = EntryConfirmations::default();
        c.acknowledged(&order("x", true), &[], &[]);
        c.observe(&[], &[], &[], 10);
        assert!(!held(&c));
    }
}
