# Behaviour-cloning scorer (`pbtb-bc`)

`pbtb-bc serve` scores strategy parameters by how closely a strategy reproduces
a copy-trade leader's recorded trades, one stage at a time. A searcher (for
example `pbtb-opt`) keeps it running and talks to it over stdin/stdout, one JSON
object per line. The data loads once, at start.

```
pbtb-bc serve --spec spec.json --store <1h store> --instruments <instruments.json> \
    [--passivbot-root <passivbot>] --minutes <1m store>
pbtb-bc segments --leader leader_events.jsonl [--min-len 15] [--penalty P]
```

Results count only with `--minutes`, and only when the reply's `missing_minutes` is 0. Fill the 1m store with `pbtb-bt fill-1m` first.

## Inputs

**`leader_events.jsonl`** has one fill per line:

```
{"leader":"pi","pos_id":"p17","symbol":"ARIAUSDT","side":"short","kind":"entry",
 "ts_ms":1760000000000,"price":0.123,"qty":250,"leg_idx":0,"regime_id":2,"source":"history"}
```

- `kind` is `entry`, `add` or `exit`.
- `pos_id` is a string or a number.
- Legs are renumbered from fill order, so `leg_idx`, `leader`, `regime_id` and `source` are informational.

**Spec** (`--spec`):

| Field | Meaning |
|---|---|
| `leader_events`, `base_config` | Paths. `base_config` is a strategy config the trials patch. |
| `balance` | Starting balance of every run. |
| `sim` | Extra `SimParams`, e.g. `{"slippage": 0.0005}`. |
| `replay_first_notional` | The notional the leader's first leg is scaled to when it is injected. Later legs keep their ratio to the first. |
| `splits` | Name -> `[start, end)` (`YYYY-MM-DD` or epoch ms). A position belongs to the split its entry falls in. |
| `entry_tau_hours` | Entry match window. Default 6. |
| `add_tol`, `exit_tol` | `{price, time, hold_frac}`. Defaults are 1% and 1 h. Exits also get a tenth of the leader's hold. |
| `placebo_days` | Shifts of the leader's entries for the entry placebo. Default ±2, 5, 8, 11, 14. |
| `warmup_days`, `tail_days` | Indicator warm-up (default 45), and how long the add and exit stages run past a split's end (default 14). |
| `perf_windows` | Name -> `[start, end)` of history the `perf` stage may run on besides the splits, loaded when a trial first names it (one window cached at a time). Each must end `perf_buffer_days` (default 60) before the leader's first event (data from then on is his record and its tracking) and may not share a split's name; the scorer refuses to start otherwise. |

## Trials

The searcher sends a request line, and the scorer answers with a reply line.

Request:

```
{"trial_id": 7, "split": "fit", "stage": "entry|add|exit|perf",
 "params": {"/exit/take_profit": 0.077, "/ladder/legs/0/distance": 0.24},
 "fidelity": 1.0, "seed": 3}
```

- `params` maps JSON pointers into the base config to values. Missing objects are created. In a `pbtb-opt` space, name each parameter by its pointer, e.g. `/exit/take_profit`. An invalid value is answered with an error, and the scorer keeps serving.
- `fidelity` runs the first share of the split. `null` or absent means the whole split.
- `stage` comes from the study's `request_extra`. Use one study per stage.
- `seed` replaces `entry.sessions.seed`.

What each stage runs:

- **entry**: our own strategy over the split. Our entries are matched one-to-one with his, per symbol and side, within `entry_tau_hours`. `skill.entry` rescales F1 against the mean F1 of all his entries shifted by `placebo_days`.
- **add**: his entries in the split are injected, and our entries are blocked. Our adds are compared with his by leg index, within `add_tol`.
- **exit**: his entries and adds are injected, and our entries and adds are blocked. Our exits are compared with his, within `exit_tol`.
  - A leader position still open at the run's end is censored.
  - If he exited and we did not, that position is a miss.
- **perf**: our own strategy alone on a split or a `perf_windows` window; no leader events are used. It is the second layer of the two-layer method below. Fidelity must be 1 or absent. A window with no bars is an error.

Reply:

```
{"trial_id": 7, "stage": "exit", "split": "fit",
 "objectives": {"skill": {"exit": ..}, "exit": {"p": .., "r": .., "f1": ..},
                "time_err_h": .., "price_err": ..},
 "baseline": {"skill": {"exit": 0}}, "n_events": 41,
 "counts": {"ours": .., "his": .., "positions": ..}, "dropped": 0,
 "hits": [1, 0, null, ...], "replay_skipped": 0, "liquidated": false,
 "minutes": true, "minute_hours": 5120, "missing_minutes": 0,
 "wall_ms": 812, "data_hash": "…", "code_version": "0.1.0"}
```

- The objective for the search is `skill.<stage>`, maximised with `minus_baseline` false.
  - At the entry stage it is the F1 rescaled against the placebo, `(F1 - placebo) / (1 - placebo)`. `baseline.skill.entry` is the placebo F1.
  - At the add and exit stages it is the F1, and the baseline is 0. Here our side is conditioned on his real positions, so a time-shifted placebo has no meaning.
- `n_events` is the leader's event count for the stage, which is what the searcher's `min_events` checks.
- An entry reply also carries `our_entries`: `[ts, matched]` for each of our entries, so precision can be resampled by week like `hits` resamples recall.
- A result counts only when `minutes` is true and `missing_minutes` is 0.

- `hits` has one entry per leader position, for counting effective sample size:
  - entry stage: 0 or 1;
  - add stage: the share of his adds we matched;
  - exit stage: 0 or 1;
  - `null` means the position was censored or had no adds.
- A trial that fails returns `{"trial_id", "error"}`, and the scorer keeps serving.
- `dropped` counts his positions whose entry hour the data does not cover. These are left out of every stage and of the placebo.
- A stage whose leader data has fewer events than the study's `min_events` cannot be identified; for example, the add stage for a leader who never adds. Don't create a study for that stage.

A `perf` reply has no leader fields:

```
{"trial_id": 9, "objectives": {"perf": {"ret": 0.21, "max_dd": 0.08, "intrabar_dd": 0.11,
   "calmar": 2.6, "entries": 140, "entries_per_week": 5.4}},
 "covered_end": 1672531200000, "n_events": 140, "liquidated": false, "minutes": true, "minute_hours": 9120,
 "missing_minutes": 0, "wall_ms": 2310, "data_hash": "…", "code_version": "0.1.0"}
```

- `covered_end` is where the data ends inside the window; `entries_per_week` counts up to it.
- `ret` is the run's multiple minus 1; `max_dd` the largest fall of hourly closing equity; `intrabar_dd` the same with every position at its bar's adverse extreme; `calmar` is `ret / max_dd`, `null` when `max_dd` is 0.
- The candidate's own drawdown inside the record, which caps it elsewhere, is a `perf` trial on a split.

## Two-layer method

Every leader is replicated in two layers. The numbers are starting values, not measured ones.

1. **Align.** On the validation split, a candidate is aligned when each stage clears its floor (`skill.entry` 0.50, add and exit F1 0.60) and is within one bootstrap standard error (at most 0.05) of the best candidate. Resample by calendar week: `hits` for recall, `our_entries` for precision. Candidates are plateau representatives, not single trials. Nothing aligned: stop here.
2. **Narrow.** At most 10 aligned candidates run `perf` on windows outside the record, each labelled bear or not before any run.
   - Rejected: liquidation in any window (equity at the bars' adverse extremes down to the maintenance margin, scorer 0.2.0 and later; with `--minutes` also checked at each minute's extremes, 0.2.11 and later; tested before the bar's take-profits, so a take-profit no longer rescues a liquidating bar, 0.2.22 and later), or `max_dd` above 1.5 times the candidate's own `max_dd` on the record split.
   - The rest rank by the lower quartile of `calmar` over bear windows; the worst bear window breaks ties. Non-bear windows only reject.
   - One bear window is held out and run once on the pick (pass = no liquidation, drawdown under the cap), then the BC `test` split once; the pick must still be inside the band.
   - Rank by BC skill instead, and say so, when the candidates' differences are smaller than the spread between windows, or a window has fewer than 30 entries, or `entries_per_week` is more than 3 times or under a third of the rate on the record.
   - Ranking across windows is `pbtb-opt rerank` (`docs/OPTIMIZER.md`, section Rerank); choosing BC skill instead stays a researcher's call. Report the pick's BC skill beside the best aligned skill.

A good backtest never replaces a rule that does not align; layer 2 only chooses among aligned candidates, and never between segment versions (the newest segment decides the version).

## Segments

`segments` splits the leader's closed positions where their profit, hold, leg count or first-leg notional changes in mean. The output gives each segment's start time and means. Fit each segment as its own strategy version. A new breakpoint in daily tracking data means he changed strategy.
