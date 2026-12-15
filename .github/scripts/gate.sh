#!/usr/bin/env bash
# Verification gate for pbtb-rust. Every step is guarded explicitly: in this
# harness `set -e` does not stop a multi-step command, and a pipeline hides the
# exit code of its first stage. Prints one `GATE <name>: ok|FAIL` line per gate
# and exits non-zero if any failed.
#
#   bash .github/scripts/gate.sh            # auto: container if up, else host
#   bash .github/scripts/gate.sh --host     # host toolchain only
#   bash .github/scripts/gate.sh --container
#   bash .github/scripts/gate.sh --full     # cargo even when no Rust file changed
#
# The cargo gates (check, clippy, test: ten minutes, most of it the
# DynamoDB-local suites) run only when the branch touches something cargo
# reads; a docs-only branch cannot change their result. CI passes --full, and
# the script itself falls back to full when it cannot tell what changed.
set -u
MODE=auto; FULL=0
for arg in "$@"; do case "$arg" in --host) MODE=host;; --container) MODE=container;; --full) FULL=1;; esac; done

cd "$(git rev-parse --show-toplevel)" || exit 2
FAILS=0
gate() { # name, exit code
  if [ "$2" -eq 0 ]; then echo "GATE $1: ok"; else echo "GATE $1: FAIL"; FAILS=$((FAILS+1)); fi
}

# Print why a gate failed. The matching lines when there are any, and the tail
# regardless: a tool that dies before it can emit a diagnostic (a missing
# component, an unreadable manifest) produces no match, and a FAIL with no
# output at all is a gate nobody can act on.
show() { # output, [grep pattern]
  local pattern="${2:-^error}"
  echo "$1" | grep -E "$pattern" -A8 | head -60
  echo "  --- last 20 lines ---"
  echo "$1" | tail -20 | sed 's/^/  /'
}

container_up() { docker exec app-node true >/dev/null 2>&1; }
if [ "$MODE" = auto ]; then
  if container_up; then MODE=container; else MODE=host; echo "(docker/app-node not reachable -> host toolchain; re-run --container before merging)"; fi
fi
if [ "$MODE" = container ] && ! container_up; then echo "app-node container is not running"; exit 2; fi

# The container mounts the MAIN checkout at /app. A worktree under
# .claude/worktrees/<name> is visible there as /app/.claude/worktrees/<name> and
# gets a target dir of its own, so two sessions' builds do not overwrite each
# other's test binaries. A checkout outside the main root is not visible in the
# container at all, and the cargo gates would silently verify someone else's tree.
CDIR=/app; CTARGET=/app/target
if [ "$MODE" = container ]; then
  MAIN_ROOT=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
  TOP=$(git rev-parse --show-toplevel)
  if [ "$TOP" != "$MAIN_ROOT" ]; then
    REL=${TOP#"$MAIN_ROOT"/}
    if [ "$REL" = "$TOP" ]; then
      echo "this checkout ($TOP) is outside the container's /app mount: work under .claude/worktrees/ or run --host"; exit 2
    fi
    CDIR="/app/$REL"; CTARGET="/app/target/worktrees/$(basename "$TOP")"
  fi
fi

run_cargo() { # runs a cargo command in the chosen toolchain, returns its exit code
  if [ "$MODE" = container ]; then
    MSYS_NO_PATHCONV=1 docker exec -e CARGO_TERM_COLOR=never -e CARGO_TARGET_DIR="$CTARGET" app-node bash -lc "cd '$CDIR' && $*" ; return $?
  else
    CARGO_TERM_COLOR=never bash -lc "$*" ; return $?
  fi
}

echo "== toolchain: $MODE$([ "$CDIR" != /app ] && echo " ($CDIR, target $CTARGET)") =="

# What the branch and the working tree change, against origin/main: commits,
# unstaged and staged edits, and untracked files, since the gate runs before
# `git add` and a new test file is exactly what cargo would compile. Without a
# main to diff (no remote, a shallow clone) the list is unusable and the
# decisions below fall back to running everything.
CHANGED=$(git diff --name-only origin/main...HEAD 2>/dev/null; git diff --name-only; git diff --name-only --cached
          git ls-files --others --exclude-standard)
git rev-parse -q --verify origin/main >/dev/null 2>&1 || FULL=1
[ -z "$CHANGED" ] && FULL=1
RUST_CHANGED=$(echo "$CHANGED" | grep -E '^(src/|tests/|examples/|benches/|Cargo\.|rust-toolchain\.toml|rustfmt\.toml|clippy\.toml|build\.rs|\.cargo/|\.devcontainer/)')

# 1. fmt (always on the host: pure formatter, same rustfmt.toml)
CARGO_TERM_COLOR=never cargo fmt --check >/dev/null 2>&1; gate fmt $?

if [ "$FULL" -eq 0 ] && [ -z "$RUST_CHANGED" ]; then
  echo "GATE cargo: skipped (no Rust change; CI runs it, --full runs it here)"
else
# 2. check incl. test targets
OUT=$(run_cargo cargo check --workspace --all-targets 2>&1); RC=$?
gate check-all-targets $RC; [ $RC -ne 0 ] && show "$OUT"

# 3. clippy gate
OUT=$(run_cargo cargo clippy --workspace --all-targets --all-features -- -D warnings 2>&1); RC=$?
gate clippy-D-warnings $RC; [ $RC -ne 0 ] && show "$OUT"

# 4. tests
OUT=$(run_cargo cargo test --workspace 2>&1); RC=$?
if echo "$OUT" | grep -qE "FAILED|panicked"; then RC=1; fi
gate tests $RC
echo "$OUT" | grep -E "test result:" | sed 's/^/  /'
[ $RC -ne 0 ] && show "$OUT" "FAILED|panicked"
# The dynamodb-local suites skip themselves when no server is reachable, and a
# skip reads as a pass. app-node has no docker socket, so in the container they
# depend on APP__DYNAMODB__ENDPOINT_URL pointing at the compose service. The
# endpoint is printed so a slow or degraded shared instance reads as the
# instance, not as a slow branch.
if [ "$MODE" = container ]; then
  EP=$(docker exec app-node bash -lc 'printf %s "${APP__DYNAMODB__ENDPOINT_URL:-}"' 2>/dev/null)
  if [ -z "$EP" ]; then
    echo "  (app-node has no APP__DYNAMODB__ENDPOINT_URL: the dynamodb-local suites just self-skipped)"
  elif docker exec app-node bash -lc 'curl -s -m 5 -o /dev/null "$APP__DYNAMODB__ENDPOINT_URL"' >/dev/null 2>&1; then
    echo "  (dynamodb-local suites ran against $EP)"
  else
    echo "  ($EP does not answer from app-node: the dynamodb-local suites self-skipped)"
  fi
  # A dynamodb-local container whose command persists to disk keeps every test
  # table until it is recreated from the compose file.
  DCMD=$(docker inspect dynamodb-local --format '{{join .Config.Cmd " "}}' 2>/dev/null)
  case "$DCMD" in
    ""|*-inMemory*) ;;
    *) echo "  (dynamodb-local is not -inMemory: recreate it from .devcontainer/docker-compose.yaml)";;
  esac
else
  echo "  (host: dynamodb-local suites ran against ${APP__DYNAMODB__ENDPOINT_URL:-a testcontainers instance, or self-skipped without Docker})"
fi
fi

# 4b. runner/ (pb-runner, the `rs` trading image): its own cargo workspace
# with its own lock and toolchain (runner/AGENTS.md says why), so it has its
# own gates. They run when the branch touches runner/, or when there is no
# main to diff against. --full does not force them: it means the root crate,
# and a push to main has already run them on the PR. `--all-features` is left
# out on purpose: the engine-line features are mutually exclusive.
RUNNER_CHANGED=$(echo "$CHANGED" | grep -E '^runner/')
RUN_RUNNER=0
git rev-parse -q --verify origin/main >/dev/null 2>&1 || RUN_RUNNER=1
[ -n "$RUNNER_CHANGED" ] && RUN_RUNNER=1
if [ "$RUN_RUNNER" -eq 0 ]; then
  echo "GATE runner: skipped (no runner/ change)"
else
  # In the container the root's target dir is CARGO_TARGET_DIR; a different
  # toolchain building into it would invalidate the root's cache every time.
  RC_PRE="cd runner && { rustup toolchain install >/dev/null 2>&1 || true; }"
  [ "$MODE" = container ] && RC_PRE="$RC_PRE && export CARGO_TARGET_DIR='$CTARGET/runner'"
  OUT=$(run_cargo "$RC_PRE && cargo fmt --check" 2>&1); RC=$?
  gate runner-fmt $RC; [ $RC -ne 0 ] && show "$OUT" "^Diff in"
  OUT=$(run_cargo "$RC_PRE && cargo clippy --locked --workspace --all-targets -- -D warnings" 2>&1); RC=$?
  gate runner-clippy-D-warnings $RC; [ $RC -ne 0 ] && show "$OUT"
  OUT=$(run_cargo "$RC_PRE && cargo test --locked --workspace" 2>&1); RC=$?
  if echo "$OUT" | grep -qE "FAILED|panicked"; then RC=1; fi
  gate runner-tests $RC
  echo "$OUT" | grep -E "test result:" | sed 's/^/  /'
  [ $RC -ne 0 ] && show "$OUT" "FAILED|panicked"
  # engine-v8 (default) and engine-v9 are exclusive, so line 9 needs its own
  # --no-default-features build.
  OUT=$(run_cargo "$RC_PRE && cargo clippy --locked -p pb-runner --no-default-features --features engine-v9 --all-targets -- -D warnings" 2>&1); RC=$?
  gate runner-v9-clippy-D-warnings $RC; [ $RC -ne 0 ] && show "$OUT"
  OUT=$(run_cargo "$RC_PRE && cargo test --locked -p pb-runner --no-default-features --features engine-v9" 2>&1); RC=$?
  if echo "$OUT" | grep -qE "FAILED|panicked"; then RC=1; fi
  gate runner-v9-tests $RC
  echo "$OUT" | grep -E "test result:" | sed 's/^/  /'
  [ $RC -ne 0 ] && show "$OUT" "FAILED|panicked"
  # Every committed recording set replays through the engine line it was
  # recorded on; a set whose path names v9 belongs to line 9. A set's
  # `rejected/` holds refused inputs and is replayed by the run on its parent.
  RC=0
  for d in $(find runner/tests/fixtures/recordings -name '*.in.json' -not -path '*/rejected/*' -printf '%h\n' | sort -u); do
    case "$d" in *v9*) FEAT=engine-v9;; *) FEAT=engine;; esac
    REL=${d#runner/}
    OUT=$(run_cargo "$RC_PRE && cargo run --locked -q --release -p pb-diffcheck --features $FEAT -- --dir '$REL'" 2>&1); R=$?
    SUMMARY=$(echo "$OUT" | grep -E '^(rejected: )?[0-9]+ ok, [0-9]+ failed')
    echo "$SUMMARY" | sed "s|^|  $REL: |"
    { [ -n "$SUMMARY" ] && ! echo "$SUMMARY" | grep -qvE ' 0 failed'; } || R=1
    [ $R -ne 0 ] && { RC=1; show "$OUT" "FAIL|error"; }
  done
  gate runner-diffcheck $RC
fi

# 4c. engine/ (the self-built trading engine): its own cargo workspace,
# gated when the branch touches it.
ENGINE_CHANGED=$(echo "$CHANGED" | grep -E '^engine/')
RUN_ENGINE=0
git rev-parse -q --verify origin/main >/dev/null 2>&1 || RUN_ENGINE=1
[ -n "$ENGINE_CHANGED" ] && RUN_ENGINE=1
if [ "$RUN_ENGINE" -eq 0 ]; then
  echo "GATE engine: skipped (no engine/ change)"
else
  EC_PRE="cd engine"
  [ "$MODE" = container ] && EC_PRE="$EC_PRE && export CARGO_TARGET_DIR='$CTARGET/engine'"
  OUT=$(run_cargo "$EC_PRE && cargo fmt --check" 2>&1); RC=$?
  gate engine-fmt $RC; [ $RC -ne 0 ] && show "$OUT" "^Diff in"
  OUT=$(run_cargo "$EC_PRE && cargo clippy --locked --workspace --all-targets -- -D warnings" 2>&1); RC=$?
  gate engine-clippy-D-warnings $RC; [ $RC -ne 0 ] && show "$OUT"
  OUT=$(run_cargo "$EC_PRE && cargo test --locked --workspace" 2>&1); RC=$?
  if echo "$OUT" | grep -qE "FAILED|panicked"; then RC=1; fi
  gate engine-tests $RC
  echo "$OUT" | grep -E "test result:" | sed 's/^/  /'
  [ $RC -ne 0 ] && show "$OUT" "FAILED|panicked"
fi

# 5. terraform, only when touched
if echo "$CHANGED" | grep -q '^terraform/'; then
  terraform fmt -check -recursive terraform/ >/dev/null 2>&1; gate terraform-fmt $?
  AWS_PROFILE="${AWS_PROFILE:-dev}" terraform -chdir=terraform/envs/dev validate >/dev/null 2>&1; gate terraform-validate $?
  echo "  (state moves / env changes: also run a read-only targeted plan and quote 'Plan: … to destroy')"
fi

# 6. the web console, only when it exists (site/package.json) — lint (tsc +
# eslint), the vitest unit tests, and the production build, which is what
# pages-publish runs.
if [ -f site/package.json ]; then
  if [ ! -d site/node_modules ]; then
    OUT=$(cd site && npm ci 2>&1); RC=$?
    [ $RC -ne 0 ] && { gate site-npm-ci $RC; show "$OUT" "ERR!|error"; }
  fi
  if [ -d site/node_modules ]; then
    OUT=$(cd site && npm run lint 2>&1); RC=$?
    gate site-lint $RC; [ $RC -ne 0 ] && show "$OUT" "error|✖"
    OUT=$(cd site && npm test 2>&1); RC=$?
    gate site-test $RC; [ $RC -ne 0 ] && show "$OUT" "FAIL|Error|×"
    OUT=$(cd site && npm run build 2>&1); RC=$?
    gate site-build $RC; [ $RC -ne 0 ] && show "$OUT" "error|Error"
  fi
fi

# 7. workflows, only when touched
if echo "$CHANGED" | grep -q '^\.github/workflows/'; then
  RC=0
  for f in $(echo "$CHANGED" | grep '^\.github/workflows/.*\.ya\?ml$' | sort -u); do
    [ -f "$f" ] || continue
    python -P - "$f" <<'PY' || RC=1
import sys
try:
    import yaml
except ImportError:
    sys.exit(0)  # no pyyaml on this host: cannot check, do not fail
yaml.safe_load(open(sys.argv[1], encoding="utf-8"))
PY
  done
  gate workflow-yaml $RC
fi

# 8. the shell guard's cases: a hook that silently stopped matching would
# let the commands it exists to refuse through, so its table runs every time.
OUT=$(python .claude/hooks/guard-shell.py --self-test 2>&1); RC=$?
gate hook-guard-shell $RC; [ $RC -ne 0 ] && show "$OUT" "^FAIL"

# 9. the ops scripts' offline tests (the fix agent's trust rule among them).
OUT=$(python -P -m unittest discover -s scripts/ops/tests 2>&1); RC=$?
gate ops-tests $RC; [ $RC -ne 0 ] && show "$OUT" "^(FAIL|ERROR)"

# 9b. branch name (docs/conventions.md § Branch Naming). In CI the PR's head
# branch, locally the checked-out one, so a session sees the fault while it
# can still `git branch -m`: renaming the branch behind an open PR closes it.
# A push to main, a detached HEAD, dependabot and the names GitHub generates
# (the Revert button, a web edit) are not named by an agent. The type list is
# also BRANCH_TYPES in scripts/ops/harness_metrics.py and .claude/hooks/guard-shell.py.
BRANCH_NAME=${GITHUB_HEAD_REF:-$(git branch --show-current 2>/dev/null)}
BRANCH_TYPES='feat|fix|refactor|perf|test|chore|docs|infra|revert'
BRANCH_SKIP=0
case "$BRANCH_NAME" in ""|main|dependabot/*|revert-[0-9]*) BRANCH_SKIP=1 ;; esac
[[ "$BRANCH_NAME" != */* && "$BRANCH_NAME" == *-patch-[0-9]* ]] && BRANCH_SKIP=1
case "$BRANCH_SKIP" in
  1) echo "GATE branch-name: skipped (${BRANCH_NAME:-detached})" ;;
  *)
    if [[ "$BRANCH_NAME" =~ ^($BRANCH_TYPES)/[a-z0-9][a-z0-9.-]*$ || "$BRANCH_NAME" =~ ^claude/($BRANCH_TYPES)-[a-z0-9][a-z0-9.-]*$ ]]; then RC=0; else RC=1; fi
    gate branch-name $RC
    [ $RC -ne 0 ] && echo "  '$BRANCH_NAME' is not <type>/<kebab-summary> or claude/<type>-<kebab-summary>; rename it before the PR exists (git branch -m)"
    ;;
esac

# 10. knowledge budgets (docs/conventions.md § Knowledge placement): the files
# every session loads, the review policy (applied whole, so kept short) and
# every skill description have a byte ceiling; a file within a tenth of its
# ceiling gets a headroom line, the prompt to demote before the next
# promotion has to. A change to the row layout or the infra is a prompt to
# re-read the leaf that describes it.
python -P - <<'PY'; gate knowledge-budget $?
import glob, os, re, sys
bad = 0
for f, lim in [("AGENTS.md", 6144), (".claude/CLAUDE.md", 1536), ("REVIEW.md", 4096)]:
    n = os.path.getsize(f)
    if n > lim:
        print(f"  {f}: {n} bytes > {lim}"); bad = 1
    elif lim - n < lim // 10:
        print(f"  headroom {f}: {lim - n} bytes of {lim} (demote a fact before promoting one)")
for f in glob.glob(".claude/skills/*/SKILL.md"):
    m = re.search(r"^description:[ \t]*(.*?)\n(?=\S)", open(f, encoding="utf-8").read(), re.S | re.M)
    n = len(m.group(1).encode("utf-8")) if m else 0
    if n > 300:
        print(f"  {f}: description {n} bytes > 300"); bad = 1
    elif 300 - n < 30:
        print(f"  headroom {f}: description {300 - n} bytes of 300 (demote a fact before promoting one)")
sys.exit(bad)
PY
echo "$CHANGED" | grep -q '^src/infra/botrepository\.rs$' && echo "  (botrepository.rs changed: does docs/data-model.md still describe the rows?)"
echo "$CHANGED" | grep -q '^terraform/' && echo "  (terraform changed: do docs/deployment/*.md and the pbtb-deploy skill still match?)"

echo "== $([ $FAILS -eq 0 ] && echo ALL GATES GREEN || echo "$FAILS GATE(S) FAILED") =="
exit $FAILS
