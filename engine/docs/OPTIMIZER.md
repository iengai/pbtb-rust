# Optimizer (`pbtb-opt`)

`crates/engine-opt` is a parameter-search driver. It searches over any
*scorer*, which is a resident process that loads its data once and scores
one parameter set per request. The driver knows nothing about strategies.
The engine backtest and the behaviour-cloning scorer each plug in through a
small adapter.

The search runs on CPU cores. The candidates (path-dependent backtests and
the BC overlap scorer) are branchy, stateful, per-symbol walks, and a GPU
does not speed them up. GPU work in the factor program (permutation nulls,
GP fitness) is a separate offline batch job and is not part of this crate.

## Scorer protocol

The driver starts `scorer.workers` copies of `scorer.cmd` and talks to each
over stdin/stdout, one JSON object per line. A scorer exits when its stdin
closes.

Request:

```json
{"trial_id": 17, "params": {"a": 0.4, "n": 3}, "split": "fit", "fidelity": null, "seed": 17, "stage": "entry"}
```

- `split` is `fit` during the search, `val` for the plateau candidates
  re-scored after it, and `test` only through `pbtb-opt test`.
- The scorer maps each split to its own time window.
- Keys from `request_extra` in the study config (here `stage`) are merged
  in. They may not override the protocol keys.

Answer:

```json
{"trial_id": 17, "objectives": {"skill": {"entry": 0.31}}, "baseline": {"skill": {"entry": 0.05}},
 "n_events": 52, "wall_ms": 840, "data_hash": "…", "code_version": "…"}
```

- An answer `{"trial_id": 17, "error": "…"}` fails that trial.
- So do an answer for another trial, non-JSON output, or a scorer that dies.
  After a failure the worker restarts its scorer.
- Extra keys are kept in the log, for example a per-position `hits` vector
  for bootstrap.

## Study config

```json
{
  "name": "bc-entry-v1",
  "scorer": {"cmd": ["pbtb-bc", "serve", "--leader", "…"], "workers": 6},
  "space": [
    {"type": "float", "name": "ret24_floor", "lo": 0.05, "hi": 0.3},
    {"type": "float", "name": "tp", "lo": 0.005, "hi": 0.05, "log": true},
    {"type": "int", "name": "top_n", "lo": 1, "hi": 8},
    {"type": "cat", "name": "ma", "choices": ["ema", "sma"]}
  ],
  "objectives": [{"key": "skill.entry", "direction": "max", "minus_baseline": true}],
  "sampler": {"kind": "cmaes", "seed": 1},
  "budget": {"max_evals": 300, "max_wall_secs": 21600},
  "val_top_k": 5,
  "min_events": 30,
  "require": {"minutes": true, "missing_minutes": 0},
  "request_extra": {"stage": "entry"},
  "ledger": "…/factor_lab/ledger.jsonl"
}
```

- **Samplers.** All of them search the unit cube, and the space decodes
  points into values. Ints and categories get equal-width cells.
  - `sobol` (Owen-scrambled) is the baseline.
  - `cmaes` handles a single objective.
  - `nsga2` handles several objectives, for example BC entry/add/exit.
- **Objectives.** `key` is a dotted path into `objectives`.
  `minus_baseline` scores the lift over the same path in `baseline`.
  Failures and answers below `min_events` get an infinite loss.
- **Require.** `require` lists top-level answer fields that must equal the
  given values for a result to count. An example is
  `{"minutes": true, "missing_minutes": 0}` for scorers whose results count
  only with complete 1m matching. A mismatch fails the trial.
- **Workers.** Set `workers` so that the scorers stay under the owner PC's
  70% CPU limit.

## Rules the driver enforces

- **A study's config is frozen.** It is stored as `study.json` the first
  time. Running again with a different config is refused. A wider space,
  another objective or a bigger budget is a new study in a new directory,
  so every evaluation stays counted against the config it searched.
- **Budget cap.**
  - At most 2000 fit evaluations per study (`MAX_EVALS_CAP`). The factor
    plan uses at most 300 for BC studies and at most 2000 for engine
    studies.
  - `val_top_k` is at most 20.
  - `max_wall_secs` limits one run, not the study as a whole.
  - Requests have no timeout, so a scorer that hangs also hangs the run.
- **Resume.** `trials.jsonl` is append-only and logs each trial twice: a
  dispatch record when it is sent and a result record when it returns.
  - A rerun replays the log through the seeded sampler.
  - It re-sends trials that were dispatched but never answered, then
    continues.
  - A log that does not match the sampler is refused.
  - A torn last line, left by a crash mid-write, is cut off on open.
  - A scorer that cannot be started stops the run with nothing recorded.
  - A trial whose scorer dies before any scorer in the run has answered is
    held back, unrecorded. Once another trial gets an answer, held trials
    are re-sent, and a second death is recorded as that trial's failure.
  - When only held trials are left, the driver sends one unlogged probe. It
    uses the latest scored trial's params, or the centre of the space. If
    the probe is answered, the held trials are recorded as failures. If it
    is not, the run stops with nothing recorded, so a broken setup spends no
    budget.
  - A scorer that answers `error` fails only that trial.
  - On `val`, every answer and every death is recorded. A point is
    re-scored on later runs until it has a successful val result, and
    `summary` shows its latest successful one.
  - `test` has no such guard: check the scorer with a search run first.
- **Plateau, not peak.** `val` candidates and `summary` are ranked by the
  mean rank-loss of each trial's k nearest neighbours in the unit cube, with
  k = n/20 clamped to 3..20. Ranking by the best single trial would reward
  a lone lucky point.
- **Test once.** `pbtb-opt test --trial <id>` takes up to three searched
  trials.
  - It creates `test.lock` atomically and writes the ledger line before
    sending anything.
  - A second `test` on the same study is refused.
- **Ledger.** With `ledger` set, every run appends a `search` line and every
  test appends a `test` line. Each line holds the study name, the config
  hash and the evaluation counts.
  - Count a study's search evaluations from its last `search` line per
    config hash.
  - Count each tested trial once toward the program's multiple-testing
    threshold.

## Commands

```
cargo build --release -p engine-opt                 # target/release/pbtb-opt
pbtb-opt run --study <dir> --config <study.json>    # start or resume
pbtb-opt summary --study <dir> [--top 10]
pbtb-opt test --study <dir> --trial 412 [--trial 388]
pbtb-opt mock-scorer                                # protocol check: objective `sphere`
```

`summary.json` in the study directory holds the top plateaus with their
`val` and `test` results.
