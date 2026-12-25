//! What a self-built engine strategy holds with every slot open and every add
//! filled, for a config that states no total cap of its own.

use crate::domain::bot::MAX_PAPER_BALANCE;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// The fields of the engine's `StrategyConfig`
/// (`engine/crates/engine-core/src/domain/strategy.rs`) that size a position;
/// the rest are ignored.
#[derive(Deserialize)]
struct Strategy {
    side: Side,
    #[serde(default)]
    universe: Universe,
    ladder: Ladder,
    risk: Risk,
    #[serde(default)]
    symbols: BTreeMap<String, SymbolOverride>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Long,
    Short,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Universe {
    include: Option<Vec<String>>,
    exclude: Vec<String>,
}

#[derive(Deserialize)]
struct Ladder {
    initial: Sizing,
    #[serde(default)]
    legs: Vec<Leg>,
    repeat: Option<Leg>,
    max_legs: u32,
    #[serde(default)]
    add_mode: AddMode,
    max_cost_to_add: Option<f64>,
    max_add_distance: Option<f64>,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AddMode {
    #[default]
    Resting,
    Scan,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Sizing {
    EquityFraction(f64),
    BalanceFraction(f64),
    Quote(f64),
}

#[derive(Deserialize)]
struct Leg {
    distance: f64,
    from: Anchor,
    qty_mult: f64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Anchor {
    AvgPrice,
    LastFill,
    FirstFill,
    FirstFillAbsolute,
}

#[derive(Deserialize)]
struct Risk {
    max_positions: usize,
    max_symbol_exposure: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SymbolOverride {
    initial: Option<Sizing>,
    leg_distance: Option<f64>,
    leg_distances: Option<Vec<f64>>,
}

/// The highest leverage Bybit grants on any contract. A ladder that adds up to
/// more is refused for margin before it is full, so its sum is no cap.
const MOST_LEVERAGE: f64 = 100.0;

/// The cost of a strategy's full positions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FullSize {
    /// As a multiple of the account's funds.
    Times(f64),
    /// In USDT, where orders are sized in USDT and the funds are not known.
    Usdt(f64),
}

/// The largest cost `strategy` can reach at once: the `max_positions` costliest
/// symbols, each with its whole ladder filled at the prices the legs name.
/// `funds` is the account's size in USDT; a strategy sized only by fractions
/// needs none. Not counted: a first fill raised to the exchange's minimum
/// quantity, and what `exit.scale_out` buys back after a partial close.
/// `None` where the config is not readable or the figure depends on
/// funds that are not known, or is more than any account can hold.
pub(crate) fn full_size(strategy: &Value, funds: Option<f64>) -> Option<FullSize> {
    let s = Strategy::deserialize(strategy).ok()?;
    let funds = funds.filter(|f| f.is_finite() && *f > 0.0);
    let is_quote = |size: Sizing| matches!(size, Sizing::Quote(_));

    let excluded = |name: &str| s.universe.exclude.iter().any(|x| x == name);
    let symbols: Vec<Option<&SymbolOverride>> = match &s.universe.include {
        Some(include) => include
            .iter()
            .filter(|name| !excluded(name))
            .map(|name| s.symbols.get(name))
            .collect(),
        // Any listed symbol may trade: enough without an override to fill
        // every slot, beside those that have one.
        None => s
            .symbols
            .iter()
            .filter(|(name, _)| !excluded(name))
            .map(|(_, own)| Some(own))
            .chain(std::iter::repeat_n(None, s.risk.max_positions))
            .collect(),
    };
    let initial =
        |own: Option<&SymbolOverride>| own.and_then(|o| o.initial).unwrap_or(s.ladder.initial);
    let in_quote = symbols
        .iter()
        .filter(|own| is_quote(initial(**own)))
        .count();
    let (funds, unit): (f64, fn(f64) -> FullSize) = match funds {
        Some(f) => (f, FullSize::Times),
        None if in_quote == 0 && s.ladder.max_cost_to_add.is_none() => (1.0, FullSize::Times),
        None if in_quote == symbols.len() && s.risk.max_symbol_exposure.is_none() => {
            (1.0, FullSize::Usdt)
        }
        None => return None,
    };

    let mut costs: Vec<f64> = symbols
        .iter()
        .map(|own| s.full_position(*own, initial(*own), funds))
        .collect();
    costs.sort_by(|a, b| b.total_cmp(a));
    let total: f64 = costs.iter().take(s.risk.max_positions).sum::<f64>() / funds;
    let full = unit(total);
    let most = match full {
        FullSize::Times(_) => MOST_LEVERAGE,
        FullSize::Usdt(_) => MOST_LEVERAGE * MAX_PAPER_BALANCE,
    };
    (total > 0.0 && total <= most).then_some(full)
}

impl Strategy {
    /// The cost of one position with its ladder filled, by the engine's own
    /// rules for placing an add (`next_add` in its `decide.rs`), the first fill
    /// at a price of 1.
    fn full_position(&self, own: Option<&SymbolOverride>, initial: Sizing, funds: f64) -> f64 {
        let first = match initial {
            Sizing::EquityFraction(f) | Sizing::BalanceFraction(f) => f * funds,
            Sizing::Quote(q) => q,
        };
        let cap = self.risk.max_symbol_exposure.map(|c| c * funds);
        if cap.is_some_and(|c| first > c) {
            return 0.0;
        }
        let adverse = |price: f64, distance: f64| match self.side {
            Side::Long => price * (1.0 - distance),
            Side::Short => price * (1.0 + distance),
        };
        let (mut held, mut cost) = (first, first);
        let (mut last_qty, mut last_price) = (first, 1.0);
        for k in 1..self.ladder.max_legs {
            let n = k as usize - 1;
            let Some(leg) = self.ladder.legs.get(n).or(self.ladder.repeat.as_ref()) else {
                break;
            };
            // The adds of a resting grid are all on the book from the first
            // fill, so one candle can fill them past the cost limit.
            let rests = self.ladder.add_mode == AddMode::Resting
                && matches!(leg.from, Anchor::FirstFill | Anchor::FirstFillAbsolute);
            if !rests && self.ladder.max_cost_to_add.is_some_and(|c| cost >= c) {
                break;
            }
            let distance = own
                .and_then(|o| o.leg_distances.as_ref())
                .and_then(|d| d.get(n).or(d.last()).copied())
                .or(own.and_then(|o| o.leg_distance))
                .unwrap_or(leg.distance);
            let average = cost / held;
            let price = match leg.from {
                Anchor::AvgPrice => adverse(average, distance),
                Anchor::LastFill => adverse(last_price, distance),
                Anchor::FirstFill => adverse(1.0, distance * f64::from(k)),
                Anchor::FirstFillAbsolute => adverse(1.0, distance),
            };
            let too_far = self
                .ladder
                .max_add_distance
                .is_some_and(|d| (price / average - 1.0).abs() > d);
            // On every anchor an add is the fill before it times `qty_mult`.
            let qty = last_qty * leg.qty_mult;
            if price <= 0.0 || too_far || cap.is_some_and(|c| (held + qty) * price > c) {
                break;
            }
            held += qty;
            cost += qty * price;
            (last_qty, last_price) = (qty, price);
        }
        cost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn times(strategy: &Value, funds: Option<f64>) -> f64 {
        match full_size(strategy, funds) {
            Some(FullSize::Times(t)) => t,
            other => panic!("{other:?}"),
        }
    }

    fn near(got: f64, want: f64) {
        assert!((got - want).abs() < 1e-9, "{got} is not {want}");
    }

    #[test]
    fn a_single_entry_strategy_is_its_first_fill_in_every_slot() {
        let s = json!({
            "side": "short",
            "ladder": { "initial": { "balance_fraction": 0.1 }, "max_legs": 1 },
            "risk": { "max_positions": 8 }
        });
        near(times(&s, None), 0.8);
        near(times(&s, Some(250.0)), 0.8);
    }

    #[test]
    fn each_add_multiplies_the_fill_before_it_and_is_paid_at_its_own_price() {
        let ladder = |side: &str, from: &str| {
            json!({
                "side": side,
                "ladder": {
                    "initial": { "equity_fraction": 0.1 },
                    "repeat": { "distance": 0.1, "from": from, "qty_mult": 2.0 },
                    "max_legs": 3
                },
                "risk": { "max_positions": 1 }
            })
        };
        // 1 at 1, 2 at 0.9, 4 at the second trigger.
        near(
            times(&ladder("long", "first_fill"), None),
            0.1 * (1.0 + 1.8 + 4.0 * 0.8),
        );
        near(
            times(&ladder("long", "last_fill"), None),
            0.1 * (2.8 + 4.0 * 0.81),
        );
        near(
            times(&ladder("long", "avg_price"), None),
            0.1 * (2.8 + 4.0 * 0.9 * 2.8 / 3.0),
        );
        near(
            times(&ladder("short", "first_fill"), None),
            0.1 * (1.0 + 2.2 + 4.0 * 1.2),
        );
    }

    #[test]
    fn the_costliest_symbols_fill_the_slots() {
        let mut s = json!({
            "side": "long",
            "universe": { "include": ["A", "B", "C"], "exclude": ["C"] },
            "ladder": {
                "initial": { "equity_fraction": 0.1 },
                "legs": [{ "distance": 0.5, "from": "first_fill_absolute", "qty_mult": 1.0 }],
                "max_legs": 9
            },
            "risk": { "max_positions": 5 },
            "symbols": {
                "B": { "initial": { "equity_fraction": 0.2 }, "leg_distances": [0.25] },
                "C": { "initial": { "equity_fraction": 9.0 } }
            }
        });
        near(times(&s, None), 0.15 + 0.35);
        s["risk"]["max_positions"] = json!(1);
        near(times(&s, None), 0.35);
        s["risk"]["max_positions"] = json!(3);
        s["universe"] = json!({ "exclude": ["C"] });
        near(times(&s, None), 0.35 + 2.0 * 0.15);
    }

    #[test]
    fn a_ladder_in_usdt_needs_the_funds_to_be_a_multiple() {
        let mut s = json!({
            "side": "long",
            "ladder": {
                "initial": { "quote": 10.0 },
                "repeat": { "distance": 0.1, "from": "first_fill", "qty_mult": 1.0 },
                "max_legs": 3
            },
            "risk": { "max_positions": 2 }
        });
        near(times(&s, Some(100.0)), 0.54);
        match full_size(&s, None) {
            Some(FullSize::Usdt(u)) => near(u, 54.0),
            other => panic!("{other:?}"),
        }
        s["risk"]["max_symbol_exposure"] = json!(0.2);
        assert_eq!(full_size(&s, None), None, "the cap is a share of the funds");
        near(times(&s, Some(100.0)), 2.0 * 0.19);
    }

    #[test]
    fn the_ladders_own_limits_end_it() {
        let base = json!({
            "side": "short",
            "ladder": {
                "initial": { "equity_fraction": 0.1 },
                "repeat": { "distance": 0.1, "from": "last_fill", "qty_mult": 1.0 },
                "max_legs": 50
            },
            "risk": { "max_positions": 1 }
        });
        let mut far = base.clone();
        far["ladder"]["max_add_distance"] = json!(0.12);
        near(times(&far, None), 0.21);
        let mut costly = base.clone();
        costly["ladder"]["max_cost_to_add"] = json!(20.0);
        near(times(&costly, Some(100.0)), 0.21);
        assert_eq!(full_size(&costly, None), None);
        costly["ladder"]["max_legs"] = json!(4);
        costly["ladder"]["repeat"]["from"] = json!("first_fill");
        near(times(&costly, Some(100.0)), 0.1 * (1.0 + 1.1 + 1.2 + 1.3));
        costly["ladder"]["add_mode"] = json!("scan");
        near(times(&costly, Some(100.0)), 0.21);
    }

    #[test]
    fn a_ladder_no_margin_covers_is_no_cap() {
        let mut s = json!({
            "side": "long",
            "ladder": {
                "initial": { "equity_fraction": 0.01 },
                "repeat": { "distance": 0.01, "from": "first_fill", "qty_mult": 1.5 },
                "max_legs": 60
            },
            "risk": { "max_positions": 1 }
        });
        assert_eq!(full_size(&s, None), None);
        s["ladder"]["initial"] = json!({ "quote": 1.0 });
        assert_eq!(full_size(&s, None), None);
    }

    #[test]
    fn an_unreadable_strategy_has_no_figure() {
        assert_eq!(full_size(&json!({ "side": "long" }), Some(100.0)), None);
    }
}
