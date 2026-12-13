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
- **Rust for what runs live, Python for what runs once** (owner, 2026-12-13):
  decisions, simulation loop and live execution in Rust; data preparation,
  backtest orchestration, tuning and analysis in Python through the
  `pbtb_engine_rs` module.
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
cargo test --locked --workspace --exclude engine-py
# Python (inside a venv with maturin, numpy, pandas, pytest):
maturin develop --release -m crates/engine-py/Cargo.toml && (cd python && python -m pytest -q tests)
python -m pbtb_engine backtest --config configs/passive_income.json --npy-dir <dir> --instruments <instruments.json> \
    --start 2026-08-16 --end 2026-12-13 --balance 3000 --warmup-days 32 --out <out>   # run from python/
# Top up the 1h store; hours passivbot's caches already hold are not downloaded:
python -m pbtb_engine fill --npy-dir <dir> --instruments <instruments.json> --passivbot-root <passivbot> --start 2021-11-01 --end <now>
```
