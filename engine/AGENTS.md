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

Every change follows these. The ones marked *(checked)* fail `cargo test`
through `crates/engine-core/tests/architecture.rs` when broken; the others are
checked in review. To change a rule, change this file first (with the owner's
decision), then the check.

### Layers and dependency direction

| Layer | Where | May depend on |
|---|---|---|
| domain | `engine-core/src/domain/`: market types, indicators, strategy config, account, orders | nothing else in the engine |
| usecase | `engine-core/src/usecase/`: `decide()`, `match_bar()` and future steps | domain |
| ports | `engine-core/src/ports.rs`: `MarketData`, `Broker`, `HourlySource`, `MinuteSource`, `IntrabarSource` | domain |
| infra | `engine-backtest`, `engine-data`, `engine-live` (paper and real accounts): implement ports, do I/O | `engine-core` only; `engine-live` also `runner/crates/exchange-bybit` |
| interface | `engine-cli` (`pbtb-bt`), `engine-bc` (`pbtb-bc`), future live binaries: parse input, wire infra into usecases | any of the above |
| interface (standalone) | `engine-opt` (`pbtb-opt`): parameter search over resident scorer processes (`docs/OPTIMIZER.md`) | no engine crate; it reaches strategies only through a scorer process |
| interface (research) | `engine-lab` (`pbtb-lab`): factor-lab tools such as the TM-lite label panel (`docs/LAB.md`); never feeds `decide()` | `engine-data` |
| infra (standalone) | `engine-recorder` (`pbtb-rec`): market data recorder, a service of its own | no engine crate |

- Dependencies point inward only. A crate depends on another workspace crate
  only as the `LAYERS` table allows; a new crate is added to that table on
  purpose. *(checked)*
- `domain` never uses `usecase` or `ports`; `usecase` never uses `ports`;
  `ports` never uses `usecase`. *(checked)*
- `engine-core` does no I/O: no files, network, env, processes, threads or
  clock, and depends on `serde`, `serde_json`, `thiserror` only. Time and
  data come in as arguments. *(checked)*
- An interface an outer layer needs is a trait in `ports`, implemented in an
  infra crate. Infra crates never depend on each other *(checked)*; the
  interface layer wires them together.
- Infra errors cross a port as `PortError` (`Transient` = worth retrying,
  `Permanent` = not).

### Behaviour

- **One decision path.** Backtest, paper and live call `decide()` and
  `Account::apply_fill`; never copy or fork that logic in a caller.
  A filter on which step may enter applies to backtest and paper alike.
- **One matching model.** How resting orders fill against a candle (adverse
  path first, a gapped limit fills at its price, an order already past
  the placement price fills at the placement price as taker, no
  take-profit in a bar that filled an adverse order, a scale-out's later
  parts, resting or planned at the fill, matching in the same candle) lives in
  `usecase::matching` (`match_bar`, `further_parts`) and is shared by the 1h backtest, the 1m
  refinement and paper trading; only the bar size differs. `engine-lab`'s
  TM-lite models passivbot, not this engine: it labels research data only
  and never produces engine results. Paper fills on
  live 1m data or better, never on the 1h bars the backtest uses, so paper
  can audit the backtest.
- **Results come from 1m matching** (owner, 2026-12-13). A 1h-only run is a
  screen; a result reported as a result is a `--minutes` run with
  `missing_minutes` 0. A first-passage record (`docs/FIRST_PASSAGE.md`) may
  hold hours on the 1h bar: it counts them in `hourly_hours` and is then
  `provisional`, which the report prints.
- **No look-ahead.** A decision at `t` sees only bars closed by `t`; data
  stores never keep a candle that was still open when fetched.
- **Config schema is versioned** (`CONFIG_VERSION`). Adding an optional field
  is compatible; renaming or changing a field's meaning bumps the version.
  An indicator's bar alignment is part of its `bar_hours` meaning.
- **Docs follow timing.** A change to when backtest, paper or live starts
  to watch, decides, enters or matches, or to how orders are sized, updates `docs/DESIGN.md`
  (Decision step, Known limits) in the same PR: every sentence there, and
  in the docs of `Plan` and the brokers, that states the old rule or lists
  the exit and entry reasons. A field added to the saved account updates
  the lists of what the state files hold: `docs/DESIGN.md`, `LiveState` in
  `engine-live/src/store.rs`, and `docs/data-model.md` at the repo root.
  A change to when or how a run is liquidated bumps the workspace version
  and updates the veto line in `docs/BC_SCORER.md` too.
- **Generic risk caps** (stop, exposure, per-symbol loss) are config items
  with their own on/off, never hard-coded per strategy.

### Language

- **Rust by default** (owner, 2026-12-13). Choose by overall efficiency, not
  convenience: one-off tools are Rust too when that is more efficient, and
  everything that runs live is Rust. Python only for what only Python does
  well and would be costly to replace, such as interactive pandas analysis or
  plots of `pbtb-bt` outputs (CSV/JSON); such scripts stay out of this
  directory.

### Boundaries and safety

- No dependency on the root crate or on `runner/`'s passivbot engine. Reusing
  `runner/crates/exchange-bybit` is allowed only inside an infra crate that
  implements a port.
- Data from other tools (passivbot caches) is read-only; map its names from
  the exchange's instrument list, never from a directory listing.
- Never trade from here without an explicit instruction in the current
  session. `engine-live` trades a real Bybit account only when the bot has a
  real key and its config sets `live.real_money`; an agent never adds that
  field to a bot, or starts one that has it.
- The Bybit client cuts the signed string an error quotes (API key included)
  before it becomes an error; keep it there, since callers log errors.
- Every S3 object an engine runtime writes gets its entry in pbtb-rust's
  `docs/data-model.md` in the same PR.

## Commands

```
cargo fmt && cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --release -p engine-cli            # binary target/release/pbtb-bt
pbtb-bt backtest --config configs/example_short_ladder.json --store <1h store> --instruments <instruments.json> \
    [--passivbot-root <passivbot>] --start 2026-08-16 --end 2026-12-13 --balance 300 --balance 1000 \
    --warmup-days 32 --params '{"slippage": 0.0005}' --out <out>   # or --params @params.json
# Minute-level matching: alternate until summary.json shows missing_minutes 0
pbtb-bt backtest ... --minutes <1m store> --out <out>
pbtb-bt fill-1m --minutes <1m store> --passivbot-root <passivbot> --instruments <instruments.json> \
    --need <out>/1000/missing_1m.csv
# Session Monte Carlo: outputs and missing_1m.csv go to <out>/<balance>/seed<k>; pass each as --need
pbtb-bt backtest ... --minutes <1m store> --seeds 1-200 --out <out>
# Parameter search over a resident scorer (docs/OPTIMIZER.md)
pbtb-opt run --study <dir> --config <study.json>
# Behaviour-cloning scorer (docs/BC_SCORER.md): JSONL trials on stdin, results on stdout
pbtb-bc serve --spec <spec.json> --store <1h store> --instruments <instruments.json> --minutes <1m store>
# Record live-only market data into a directory (the container writes to S3 via BUCKET/PREFIX)
pbtb-rec <dir>
# Funding history and today's risk-limit tiers for backtests (--funding F --risk-limits P):
pbtb-bt fill-funding --funding <funding dir> --instruments <instruments.json> --start 2021-11-01
pbtb-bt fetch-risk-limits --out <risk_limits.json>
# fp1 run records of one config over Monday starts and jitter seeds (max_leverage required):
pbtb-bt fp-run --config <cfg.json> --store <1h store> --instruments <instruments.json> --minutes <1m store> \
    --starts 2024-07-01..2026-11-30 --seeds 0-9 --coins ENAUSDT --params '{"max_leverage": 5}' \
    [--funding F] [--risk-limits P] [--triggers <triggers.csv>] --out <dir>   # --triggers for entry.spike
# Resident first-passage scorer for pbtb-opt: JSONL trials on stdin (FIRST_PASSAGE section 10):
pbtb-bt fp-serve --spec <fp_spec.json>
# Doubling-vs-liquidation report over fp1 run records (docs/FIRST_PASSAGE.md):
pbtb-bt report --runs <runs.csv.gz> [--runs <more>] --labels <regime_labels.csv> [--config ids] [--coins c] [--pair A,B] [--pool-coins] [--json]
pbtb-bt regime-labels --store <1h store> --instruments <instruments.json> --start 2022-01-03 --end <last Monday> \
    --out <regime_labels.csv>
# Top up the 1h store; hours passivbot's caches already hold are not downloaded:
pbtb-bt fill --store <1h store> --instruments <instruments.json> --passivbot-root <passivbot> --start 2021-11-01
```
