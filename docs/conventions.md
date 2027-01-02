# Code & Contribution Conventions

## Code Style & Conventions

- Rust 2024 edition
- Prefer `anyhow::Result` in application code, `thiserror` for domain errors
- Use `async-trait` for async trait definitions
- Avoid `panic!`, `unwrap()`, `expect()`; use `?` + context
- Keep domain layer free of external dependencies
- Domain fallibility uses the `DomainError` enum (`thiserror`), not `Result<_, String>`. How errors cross layers and reach the user is specified in [Error Handling](#error-handling)
- Value objects validate on construction: `RiskLevel::new`/`Leverage::new` return `Result`, so any instance is guaranteed in-range
- Keep business rules inside the entity. `BotConfig` owns its invariants: `apply_risk_level` sets the risk and derives leverage (`= max(long, short) + 1`) atomically; `set_live_user` binds `live.user`; `from_template` is fallible and binds `live.user` on construction. Do not re-implement the leverage-derivation rule in the use-case layer.

### Comments

Comments describe the code as it is, for a reader who never saw the diff. Do not narrate the change or the act of writing it: no "previously/now/no longer", "not just the first", "this replaces…", and do not frame new code by its pairing ("the counterpart to X", "together they…"). That is commit-message material. Keep comments for the non-obvious *why* — invariants, gotchas, ordering rules, external constraints — and cut anything that merely restates the code or only parses if you watched it being written. A declaration added beside a documented one goes above that one's doc comment, never between the comment and what it describes, a block of `site/src/i18n/` included. The `comment-reviewer` agent enforces this on the diff.

A comment citing lab evidence names the document and section that hold each cited result.

## Error Handling

One line: **classify errors by what the *reader* must do, not by which layer produced them.** Three readers, three duties — propagate, record, redact.

### Two error classes

- **Business errors** — domain construct/validation failures (`DomainError::{RiskOutOfRange, LeverageOutOfRange, MissingConfigPath, InvalidConfig}`) and the expected branches of a use case. Expected use-case branches are **outcome enums** (`StartClaim`, `StartOutcome`, `ReconcileOutcome`, …), **not** `Err` — reserve `Err` for genuine faults. Business errors are the user's own domain: safe and useful to expose with specifics.
- **Technical / infra faults** — throttle, timeout, network, permission, serialization. They belong to infra and are opaque to the user. They cross the port boundary as `DomainError::Repository`, carrying the underlying error (e.g. the `SdkError`) as a `#[source]` so the chain survives.

### Don't mirror the layers with error types

- Repository traits are **domain-owned**, so a port's error type is part of the **domain contract**: ports return `Result<_, DomainError>`. Never put an infra-defined error type in a port signature — that inverts the dependency rule. Infra may use its own error type internally, but maps it into `DomainError::Repository` at the trait boundary.
- There is **no `UsecaseError`**. Use cases express expected branches as outcome enums and propagate genuine faults via `?` (`anyhow` at the app boundary, or the `DomainError` itself). A per-layer error tower buys ceremony, not safety — nothing branches on error *origin*.

### Absence is not failure

- Read ports return `Result<Option<T>, DomainError>`: `Ok(None)` = the row genuinely does not exist; `Err` = the read failed. **Never collapse a fault into `None` / empty `Vec` / `.ok()?`.** A swallowed read error that reads back as "not found" has silently abandoned a live bot's OOM restart — this is the rule that bug taught.

### Three readers, three duties

- **Propagate** (to the caller / policy owner): the *occurrence* of a fault always surfaces, as an opaque signal carrying its `source`. Infra owns the error's *taxonomy* and *mechanical retry* (the SDK already retries transients); the **caller owns the consequence** — only it knows whether this read was a money-critical reconcile (fail → let EventBridge redeliver) or a best-effort status fetch (degrade). So the fault must reach the layer that holds the policy.
- **Record** (to operators): mandatory on every error path. Log the full chain with `tracing` (`{e:#}` for `anyhow`) and `user_id` / `bot_id` / `task_id` fields. Best-effort side-effects that drop a `Result` use `if let Err(e) = … { tracing::warn!(…) }` — never a silent `let _ =`.
- **Redact** (to the user): at the interface edge, hide the *cause*, keep the *consequence*. Map to a small closed category plus a correlation id; the full detail lives only in logs.

### The user-facing contract (categories)

A small, stable, closed set — like HTTP status classes — keyed on **what the user does**, not why it failed. Exposure is inversely proportional to how internal the error is: validation is shown with specifics; everything internal collapses to one opaque category plus a ref. The contract is transport-agnostic — here the edge is Telegram, not HTTP, so a category renders as message + keyboard + ref, not a status code.

| Category | Telegram rendering |
|----------|--------------------|
| `Validation` | echo the constraint — "risk must be in [0, 10]" |
| `NotFound` | "bot not found" |
| `Conflict` | the business-outcome copy — "already running / stopping" |
| `Transient` | "temporarily unavailable, please retry" (+ a retry affordance) |
| `Internal` | "something went wrong, it's been logged (ref: …)" — no detail, no retry |

### Retryability is the axis that matters

Whether a fault is **transient** (throttle/timeout/network → retry / redeliver) or **permanent** (permission/validation → fail-fast, alarm, DLQ) cuts across all layers and drives the real decisions. Permission errors are the one infra fault that must surface *loudest* — retrying never fixes a missing IAM grant. If you add typing to an error, add it on this axis, not on package structure.

### Secrets

`api_key` / `secret_key` never appear in an error, a log line, or a user-facing message (see the tenant-isolation invariant in `AGENTS.md`). Keep them out of any `Debug`/`Display` that can reach a sink.

### Current state

Every repository port returns `Result<_, DomainError>` — `BotRepository` (including `delete`), the S3 ports (`ApiKeyRepository`, `BotConfigRepository`, `ConfigTemplateRepository`), and the runtime/lock ports. `DomainError::Repository` carries the de-masked source chain as `context` **and** the underlying error as a `#[source]`, built via `infra::aws_error::repo_err` (which replaced the string-returning `fmt_sdk_err`); a present-but-unparseable row is a `CorruptRecord` fault, never collapsed into `None` or silently dropped from a `Vec`. Use cases propagate the typed error with `?` (`anyhow` only at the Lambda boundary) instead of `e.to_string()` / `{:?}` flattening, and best-effort side-effects log on a dropped `Result` rather than `let _ =`. The Telegram edge redacts every fault through `interface::telegram::redaction`: validation echoes the constraint, everything internal collapses to one opaque line plus a correlation id (full chain logged under that id). Retryability is typed: `DomainError::Repository` carries a `Retryability`, classified in infra (`infra::aws_error::sdk_err`) from the SDK's own error code and transport variant, and read back anywhere via `DomainError::retryability()`. `sdk_err` is deliberately separate from `repo_err`: only a call that reached the network can be classified, and a serialize/parse failure is permanent by construction. Everything unclassifiable is `Permanent` -- including a fault that arrives through an `anyhow` chain, where the SDK's code is already gone -- because that only over-redacts, while the reverse promises a retry that can never work. The Telegram edge renders `Transient` and `Internal` differently in what the user should *do*, while hiding the cause and logging the full chain identically for both.

## Git Workflow

Run `cargo fmt && cargo clippy` before committing.

### Review before a PR

`REVIEW.md` at the repo root is the review policy: three passes (bugs, security, compliance), what is Important and what is a Nit, what to skip, the evidence a finding needs. The `pbtb-ship` skill runs the passes through the reviewer agents before the PR is opened, and the PR's Review section carries the tally. An open Important keeps a local agent PR from merging itself: the `Review-verdict` line the `contract` check reads passes only at 0 important ([governance.md](governance.md) § What GitHub enforces).

### Branch Naming

A branch name says what the change is, so the branch list and the PR list read
without opening anything. Use `<type>/<kebab-summary>`: `<type>` is one of the
commit types below (plus `perf` and `infra`), and the summary is two to five
lowercase words naming the change, not the session that made it. Examples:
`fix/devcontainer-bind-mount`, `refactor/rich-domain-and-status-split`,
`infra/line-8-paper-task-def`; `issue-fix` opens `fix/issue-<n>`.

A cloud session (Claude Code on the web) keeps the `claude/` prefix, which
`contract` and the harness metrics read as its marker, and puts the type and
summary after it: `claude/<type>-<kebab-summary>`, such as
`claude/fix-v9-ohlcv-rate-limit`. Its environment checks out a random
`claude/project-thread-…` name; rename it with `git branch -m` before the first
push, because renaming the branch behind an open PR closes that PR. A thread's
next change gets a new branch named for that change, cut from `origin/main`,
not the thread's earlier branch.

A PR already open on a wrong name stays as it is; the fix is a new branch and a
new PR carrying the same body, and the owner deletes the old branch (a cloud
session cannot delete a remote branch). `main`, `dependabot/…` and the names
GitHub generates (`revert-<n>-…` from the Revert button, `<login>-patch-<n>`
from a web edit) are exempt.

The `guard-shell` hook refuses a `git push` of a misnamed branch in a local
session, and the verify gate's `branch-name` step fails it locally and in CI;
a cloud session runs no repository hook, so the gate is its check.

### Commit Message Format

```
<type>: <short summary>

[optional body]
```

**Types:**
- `feat` — new feature
- `fix` — bug fix
- `refactor` — code change that neither fixes a bug nor adds a feature
- `test` — adding or updating tests
- `chore` — build, config, dependency updates
- `docs` — documentation only
- `revert` — undoes a merged PR; the subject is the one `pbtb_ops.py rollback-plan` prints

**Rules:**
- Summary line: lowercase, imperative mood, no period, ≤72 chars
- Body: explain *why*, not *what* (the diff shows what)
- Reference issues with `closes #123` or `refs #123` in the body

**Examples:**
```
feat: add risk level update via telegram dialogue

fix: handle missing bot_id in ecs task stopped event

refactor: extract bot selection logic into BotContext helper
```

## Knowledge placement

Knowledge is filed by *how it reaches an agent's context*, not by topic. Each fact has exactly one home; every other place links to it.

| Layer | Home | Reaches context | Admit when | Leave when |
|-------|------|-----------------|------------|------------|
| Always loaded | `AGENTS.md` (every agent) and `.claude/CLAUDE.md` (imports it; Claude Code harness notes only) | Every session | An irreversible or trading-impacting invariant, or a mistake made twice in this repo | A hook or the code structure enforces it: shrink to one pointer |
| Pulled per task | `docs/*.md` | The "Working on… → Read" table in `AGENTS.md` | Needed for one kind of task; one leaf per task kind, self-contained | The code moved: update in the same PR or delete |
| Triggered by situation | `.claude/skills/<name>/` (`SKILL.md` + `references/`) | The skill's `description` matches | A procedure that must run the same way every time; an operational trap that has already cost time | The skill stops triggering, or drifts from what the code does |
| Isolated | `.claude/agents/`, and `REVIEW.md` at the root (the review policy the reviewer agents and Claude Code Review load) | Explicit dispatch | A review or investigation that would flood the main context | — |
| Zero context | `.claude/hooks/` (`guard-shell.py` refuses an unscoped `terraform apply`, an apply that re-registers a passivbot line without every engine-table consumer, an unchecked `aws ecs deregister-task-definition`, any destroy, `aws ecs run-task`/`stop-task` (a dry-run shadow's run-task excepted), a `git push` of a misnamed branch, and what would reach around the local agent identity, [agents.md](agents.md) § Local agents; `rustfmt-on-edit.sh`), `gate.sh` | Tool calls and the verify gate | Any rule a script can decide | — |
| Records | PR descriptions (decisions), GitHub issues (open items) | Never automatically | Plans, post-mortems, status | Closed when done; no plan files in the tree |

A change to an input that a bootstrap script, a terraform comment or an ops script describes or reads (an AMI, a volume, a metrics setting, a log group) greps `terraform/`, `scripts/ops/` and `.claude/skills/` for the old input's name and every reader of what it produced, and fixes each in the same PR.

A change to a sizing value in `terraform.tfvars` (memory, cpu, instance type, or a line's `environment` that changes RSS) greps `terraform/envs/dev/RUNBOOK.md`, `docs/` and `.claude/skills/` for the old number, and for any check those files name to measure it, in the same PR.

A name or value scrub greps the whole tree (`src/`, `terraform/`, `site/`, `scripts/`, `engine/`, `runner/`, docs) for each name in its snake, kebab and joined forms and short ids, and its STATUS entry names the values it kept; dated STATUS entries stay as history.

A change to any other tuned constant (a rate, gap, timeout or limit) greps `docs/`, `engine/docs/`, `runner/docs/` and `.claude/skills/` for the old value and edits each mention in the same PR.

Budgets, checked by the verify gate: `AGENTS.md` ≤ 6 KB, `.claude/CLAUDE.md` ≤ 1.5 KB, `REVIEW.md` ≤ 4 KB, each skill `description` ≤ 300 bytes. A budget is met by demoting a fact to the next layer, never by raising the budget.

- A skill `description` says *when* to use the skill, not what it knows; the body's first paragraph says what the skill knows that the reader does not.
- A fact enters a layer only after the counterfactual: without this text, would the next session take the same detour? When a hook or the gate refuses the action, a test goes red, or the error text or the code itself says so, the answer is no, and the fact goes nowhere but the PR's `Lesson` line. Past that test, the always-loaded layer admits a fact on its second occurrence; the other layers on the first, when it cost more than half an hour or touched production.
- A review finding that is not a REPEAT is fixed in the file it cites and adds no line to a docs leaf, a skill or an agent definition unless the first-occurrence clause above holds, and none to an agent's `RULES` (docs/agents.md § Rules the model gets); its `Lesson` line is the record, and the second occurrence promotes.
- Pruning is demotion, verified by the repeat check. The gate prints a `headroom` line for a budgeted file within a tenth of its ceiling; that is the prompt to demote. The PR that demotes a fact lists it in its Knowledge section as `- [cat:<slug>] demoted <file:line> — <rule>`, so a later finding on that slug is a REPEAT and the correction returns with its evidence. A fact with no slug is deleted once the counterfactual says a hook, the gate or a test covers it.
- A leaf or skill that says when a script skips or refuses a run names every input the check reads, including the ones that switch the check off; a change to the check edits that sentence in the same PR.
- A change to a module constant, or to which one a code path reads, edits every script docstring and argparse help that names the constant in the same commit; a change that narrows or widens a code-owned or held path set greps the docstrings, messages and docs leaves for the phrase naming the old set.
- A Lambda that starts reading a store or object another component already reads is named in that object's `docs/data-model.md` row and in its own component-map row; an API route that starts serving a stored object is added to the routes that object's row names, a listing route to the row of every object it reads; a page that starts calling a route is added to the callers that route's `docs/web-api.md` row and client comment name, and one that takes a name from another field or source rewords the sentence there that says where it comes from; an exclusion added to a published set rewords every sentence that states the set. A route that reads one field of a stored object counts as a reader of it, and a change to how often an object is written greps `docs/`, `src/`, `.claude/skills/` and `site/src/i18n/` for the old frequency. A field added to a stored or served object greps `src/`, `site/`, `docs/` and `.claude/skills/` for the phrases that list what the object holds, and what it does not; a comment points at the object's type or doc row instead of listing its fields again.
- A change to a port's method set (a trait under `src/usecase/` or `src/domain/`) greps `docs/architecture.md` for the port and its adapters and edits each line in the same PR.
- A move of a file greps for its basename and for every partial path ending in it, not only its old full path, and rewords each layout or description that places it.
- A change to the window or cross-cycle state a runner module keeps rewords the module doc's state list and the doc comment of every function that computes or injects it, in the same commit.
- A change to how a config's engine line is classified, or to the engine table's key syntax or routing rule, greps the doc comments in `src/usecase/engine_routing.rs`, `src/domain/engine.rs` and `src/config/ecs.rs`, the RUNBOOK, `docs/deployment/`, the triage references and the terraform variable descriptions, validations and error messages for the old rule.
- A change to what a stored or published field means, or to the set of values it takes (a new task exit code, a new kind of row in an API result), greps `docs/architecture.md`, `docs/mcp.md` and the MCP tool descriptions too for the phrase stating the old meaning or value list and rewords every docstring, comment, facet table and user-facing label that carries it in the same PR.
- A change to how a name is shown covers every caller of the function that renders it.
- A leaf row that says where a property comes from covers every class of template that carries the property, the ones that predate the rule included.
- A leaf or docstring that describes a script's data table names the table's role, not a list of the kinds it holds today, unless it lists every kind.
- A PR that adds a deployable component (a Lambda, a workflow target, an incident-template option) adds its row to the `pbtb-triage` component map (`.claude/skills/pbtb-triage/references/component-map.md`) in the same PR; one that adds a trigger, schedule or store to an existing component updates that component's row.
- A PR that changes behaviour updates the leaf, skill, or invariant that described the old behaviour (the PR template asks). One that removes a user-facing surface (a button, route, tool, dialogue or displayed field), takes away its deployment, or replaces what a card's tag or a list's filter shows greps the root `README.md`, every `docs/` leaf, `terraform/envs/dev/`, `src/`, `tests/` and `site/src/i18n/` for the surface's name and rewords or removes each mention.
- A review-fix commit that changes behaviour which a decision record (`runner/docs/DECISIONS.md`) or status entry added on the same branch describes rewrites that entry in the same commit, not only the code.
- A change that adds a bundled asset, changes which pages poll the API, moves where a page shows a tag, a figure or a panel, or moves rows between a list's tabs greps `site/README.md`, the `docs/` leaves and the texts of `site/src/i18n/` in both languages and the comments of `src/` and `site/src/` (`styles.css` too) for the sentence that lists or places it, and rewords it in the same PR. So does a change to what a displayed figure is computed from, or to when it applies.
- A change that adds an exception to a rule a docs leaf states greps every `docs/` leaf, `.claude/skills/`, the RUNBOOK's procedures, the `terraform/` descriptions the `//!` docs of `src/` and `tests/` and the comments of `site/src/` for the rule's phrasing and rewords each mention in the same PR; a scope that starts to gate another field rewords its description in `docs/mcp.md` and `docs/workos.md`. A remedy a playbook gives covers each side that can hold the stale value.
- A change that adds an exception to a rule a module's `//!` doc states rewords that doc, the doc comment of the function that applies the rule, and every inline comment that says the rule has none (grep the Python name it cites), in the same PR.
- A change that enables or removes a run mode (dry run to live, a refused flag accepted) greps the touched modules' `//!` docs, their docs leaves, the crate README and the CLI arg doc comments (`--help`) for the old mode's description and rewords each one in the same PR. For the runner it also adds a `runner/docs/DECISIONS.md` entry that supersedes the one that set the old mode.
- A new S3 object a runtime writes, a new route or use case that writes an existing one, or a change to which engine lines, runtimes, engine-table keys or Lambda jobs read or write one (or which part of it), edits its `docs/data-model.md` tree entry and every bullet that names its readers in the same PR. A new schedule or stored object on an existing Lambda also rewords the `terraform/` comments and variable descriptions that give that Lambda's, or its bucket's, old cadence or contents, the bucket module's and the env file's headers and the bucket's opening sentence in `docs/data-model.md` included.
- A change that settles a point a spec lists as open or not traced greps that spec for the point and updates each mention in the same PR.
- A dependency version bump greps the root `README.md` and every `docs/` leaf for the crate's name and old version and edits each mention in the same PR, and rereads the `Cargo.toml` comment above the dependency for the users and features it names.
- A change to an engine line's image source (the checkout or the tag scheme) edits the build script's usage docstring and the line's RUNBOOK section in the same PR.
- A change that adds or removes a caller of a repository method, or changes one of its conditions, rereads that method's comments, its outcome enum's, its `docs/` bullets and the comments where the row is written for the callers and rules they name and for what losing the row costs, and rewords them in the same PR.
- A documented cost of a rule that refuses a write names the row state each listed case leaves, and what a writer landing after the refused write turns it into. A change that adds a writer able to land on that row after the refused write rereads the cost paragraph in the same PR.
- A change to the unit a page lists or selects (a run, a bot), to where the page reads it from (a path, a host), to how soon it follows a write, or to what a drawn curve counts from, greps every `docs/` leaf, the page's leaf, the triage references, both `site/src/i18n` locales (the empty states too) and the comments of the modules the page calls for the old noun, path or delay, and rewords them in the same PR.
- A change that wires an engine line into the template scripts (`ENGINE_VERSION`, the `--pb-v*` checkouts of `backtest_templates.py` and `stress_gate.py`) greps `docs/` and `site/README.md` for the old engine-line list (`--pb-v8` / `--pb-v7`, "v8 → … v7 →", "no checkout for") and rewords each mention in the same PR.
- A change to the field set of a published JSON under `site/templates/` or `site/data/`, of a public object on the showcase CDN's `public/` prefix, or of a block a docs leaf enumerates (a template's `pbtb`, `lab`), or to which surface reads such a block, greps `site/README.md`, every `docs/` leaf and the `scripts/` comments for that field list or reader, and edits it in the same PR.
- A change to the set of values a function returns that lands in a stamped or published field greps the `scripts/` docstrings and the `docs/` leaves that enumerate those values and edits them in the same PR.
- A change to *how* a committed artifact's derived block is computed bumps that block's staleness key in the same commit (`backtest_templates.FILL_SHARES_REV` in `capital_profile`'s `key`). The key says what the block was derived from, so a key that names only the inputs keeps a block the current code would not produce, and the next ordinary run writes it beside freshly derived fields in one file.
- A change that adds an attribute to a row, or a field the platform writes into a stored config, edits its mapping struct's item-shape comment and the `docs/data-model.md` row in the same PR, and states whether the whole-row writers keep or drop it.
- A trait method's doc that states a behaviour its default body does not perform names the implementations that perform it.
- A row description in `docs/data-model.md` states every value a writer can leave behind, not only the one a reader defaults to; an ops-script writer counts, since it skips the use case's checks.
- An ops write on a row under the tenant partition pins the row kind in its condition (a field only that kind carries), not only the partition: every row of the tenant shares the `pk`.
- A PR that adds or changes a template names its audience in the store's two words, published or retired ([config-transfer.md](config-transfer.md) § `audience`); "unpublished" is not a state the store holds, and a template with no `audience` is already offered to every member.
- A data-only commit under `site/templates/` states per-field counts taken from a structural diff of the artifacts (how many changed `audience`, `title`, `source_sha`), not the file count, gives each change its actual cause, and names every S3 object the run wrote (the audience overlay `annotate_templates.py --apply` republishes counts).
- A commit or PR body that quotes a figure from `site/templates` reads it off the artifacts over every template of the class it names, not off the examples that prompted the change.
- What makes a template script skip or refuse a template has one home, that script's docstring (`backtest_templates.py`, `describe_templates.py`); `site/README.md` and `docs/config-transfer.md` link to it and do not restate the list, so a refusal added to the script cannot leave a leaf naming only the older ones.
- A PR that adds a file to a `deploy/` image directory rereads every file count and file list in that directory's README and `.dockerignore` comment.
- A script that ships a directory's contents (a build source zip, an upload) applies the secret-file filter to every source it reads, the repo's own directories included.
- A commit body that names a failure mode (an exception, a refusal) states the one read off the code path, with the call site; "raised KeyError" for a lookup the caller catches is a guess.
- A PR that lists, withholds or archives a template on a criterion [config-transfer.md](config-transfer.md) § Archiving one does not state edits that leaf in the same PR.

### Issues and autonomy

The issue templates, the autonomy tiers and what GitHub enforces before an agent's PR merges itself: [governance.md](governance.md).

## Do Not

- Do not commit `.env` files or secrets
- Do not skip clippy warnings
- Do not introduce hardcoded credentials
- Do not rely on `set -e` inside `$(...)` in a workflow or script: bash drops it there, so a function called in a command substitution checks every command's status itself and the caller rejects an empty result

## AI Agent Expectations

- Keep changes minimal and targeted
- Avoid scanning unrelated directories
- Ask before running long or destructive commands
- When changing behavior, add or update tests
