# AGENTS.md — the self-built trading engine (`engine/`)

`engine/` is a trading engine of our own, independent of passivbot: strategies
are configs (plus optional plugins), and backtest, paper and live trading run
the same decision code. It lives in pbtb-rust as its own cargo workspace so it
can move to a repository of its own by moving this directory. The root
`AGENTS.md` governs branches, commits, PRs and the verify gate; this file adds
only what is specific to the engine. Paths are relative to `engine/`.

Read `docs/DESIGN.md` before changing code and `docs/STATUS.md` for where the
work stands. Reply to the user in Chinese; docs and code comments in English.

## Rules

- **Layers talk through interfaces only.** `engine-core` holds the types,
  indicators (`Indicator`), strategy blocks, `decide()` and the ports
  (`MarketData`, `Broker`). It does no I/O: no network, files or clock.
  Anything environment-specific implements a port. Do not reach across a
  layer to a concrete type.
- **One decision path.** Backtest, paper and live call `decide()` and
  `Account::apply_fill`; never copy that logic into a caller.
- **Rust by default** (owner, 2026-12-13). Choose by overall efficiency,
  not convenience: one-off tools are Rust too when that is more efficient,
  and everything that runs live is Rust. Python only for what only Python
  does well and would be costly to replace, such as interactive pandas
  analysis or plots of `pbtb-bt` outputs (CSV/JSON); such scripts stay out of
  this directory.
- **Config schema is versioned** (`CONFIG_VERSION`). Adding an optional field
  is compatible; renaming or changing a field's meaning bumps the version.
- No dependency on the root crate or on `runner/`'s passivbot engine. Reusing
  `runner/crates/exchange-bybit` is allowed only inside a `Broker` /
  `MarketData` implementation.
- Never trade from here without an explicit instruction in the current
  session; there is no live `Broker`.

## Commands

```
cargo fmt && cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --release -p engine-cli            # binary target/release/pbtb-bt
pbtb-bt backtest --config configs/passive_income.json --store <1h store> --instruments <instruments.json> \
    [--passivbot-root <passivbot>] --start 2026-08-16 --end 2026-12-13 --balance 300 --balance 1000 \
    --warmup-days 32 --params '{"slippage": 0.0005}' --out <out>
# Top up the 1h store; hours passivbot's caches already hold are not downloaded:
pbtb-bt fill --store <1h store> --instruments <instruments.json> --passivbot-root <passivbot> --start 2021-11-01
```
