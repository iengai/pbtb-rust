#!/usr/bin/env python3
"""PreToolUse hook: refuse the shell commands an agent may never run here.

Reads the tool-call JSON on stdin (tool_name, tool_input.command) and answers
with a `deny` decision when the command matches a rule below; anything else is
allowed without a word. The rules are the mechanical half of the invariants in
AGENTS.md and of the local agent identity (docs/agents.md § Local agents): a
rule that a script can decide lives here so no session has to remember it.

  terraform destroy, or apply -destroy         never from an agent
  terraform apply without -target              the NAT is the sole trading egress;
                                               an unscoped apply can rebuild it
  terraform apply targeting a passivbot line   the apply deregisters the old revision;
    or any engine-table consumer without       a launcher left out launches an
    every consumer                             inactive one (scripts/ops/engine_consumers.py)
  aws ecs deregister-task-definition of a      a launcher may still name that revision
    revision not checked earlier in its `&&`
    chain by `pbtb_ops.py engine-table-check
    --deregister <that revision>`
  aws ecs run-task / stop-task                 launching or stopping a live
    (except run-task of one dry-run shadow     trading task is a human's call; a
    family, without overrides, count 1)        shadow never sends orders and, run
                                               without overrides, no launcher sees it
  gh auth token|login|logout|switch|refresh|   the person's keyring, or a way to
    setup-git|git-credential, gh auth status   print or swap the agent's token
    --show-token, git credential, the agent's
    credential helper run by hand, a credential
    helper set with -c or git config
  gh secret, gh variable set|delete            the person's
  setting or unsetting GH_CONFIG_DIR,          reaches around the identity env
    GH_TOKEN, GITHUB_TOKEN, GIT_CONFIG_*,
    GIT_ASKPASS, or env -i / -u
  a path into ~/.config/pbtb-agent             the App key and its tokens
  gh, git push, git commit in a session        they would act as the person
    without the identity env
  git push of a branch not named for its       docs/conventions.md § Branch Naming;
    change                                     renaming it behind an open PR closes the PR

The match runs on the whole command string, so a command wrapped in
`docker exec … bash -lc '…'` or chained after `&&` is caught the same way.
Malformed input is allowed through: this hook guards against known commands,
it is not a parser of every shell. A script that runs `gh` itself is not
seen: with the identity env it acts as the App, and `nat_rebuild.py` refuses
to dispatch from a Claude Code session without it.

  python .claude/hooks/guard-shell.py --self-test     runs the cases below
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

TERRAFORM = r"\bterraform\b(?:\s+-\S+)*\s+"
ECS_TASK_REASON = (
    "aws ecs run-task / stop-task start or stop a live trading task; that stays with a human. "
    "Read state with describe-tasks / list-tasks or scripts/ops/pbtb_ops.py bot-status. "
    "Only a dry-run shadow (terraform/envs/dev/passivbot-shadow.tf) may be run here: "
    "--task-definition <prefix>-passivbot-v<major>-rs-shadow-<key>, --count 1, no --overrides."
)
GH = r"(?:^|[\s;&|('\"`])(?:[^\s'\"`]*[\\/])?gh(?:\.exe)?['\"`]?"
GIT = r"\bgit(?:\.exe)?(?:\s+-[Cc]\s+\S+)*"
IDENTITY_VARS = r"(?i:GH_CONFIG_DIR|GH_TOKEN|GITHUB_TOKEN|GH_ENTERPRISE_TOKEN|GIT_ASKPASS|GIT_CONFIG_\w+)"
RULES: list[tuple[re.Pattern[str], str]] = [
    (
        re.compile(TERRAFORM + r"destroy\b"),
        "terraform destroy is never run by an agent in this repo; hand the plan to a human.",
    ),
    (
        re.compile(TERRAFORM + r"apply\b(?=.*\s-destroy\b)"),
        "terraform apply -destroy is never run by an agent in this repo; hand the plan to a human.",
    ),
    (
        re.compile(TERRAFORM + r"apply\b(?!.*\s-target[= ])"),
        "terraform apply without -target can rebuild the NAT (the sole trading egress). "
        "Scope it: terraform apply -target=<address> …; see AGENTS.md § Terraform / NAT egress.",
    ),
    (
        re.compile(r"\baws\b(?:\s+\S+)*?\s+ecs\s+stop-task\b"),
        ECS_TASK_REASON,
    ),
    (
        re.compile(GH + r"\s+auth\s+(token|login|logout|switch|refresh|setup-git|git-credential)\b"
                   + r"|" + GH + r"\s+auth\s+status\b[^;&|]*\s(-t|--show-token)\b"
                   + r"|\bagent_identity\.py['\"]?\s+credential\b"
                   + r"|" + GIT + r"\s+credential(?![-\w])"
                   + r"|" + GIT + r"\s+(?:-c\s+|config\s+(?![^;&|]*--get)[^;&|]*?\s)credential\."),
        "Agent sessions act as the pbtb-local-agent App; the person's gh accounts and git credentials "
        "are not theirs to use, switch or print. `python scripts/ops/agent_identity.py status` shows the identity.",
    ),
    (
        re.compile(GH + r"\s+(secret\b|variable\s+(set|delete)\b)"),
        "Repository secrets and variables stay with the person (the App is not granted them); "
        "hand the exact command to the owner to run in their own terminal.",
    ),
    (
        re.compile(r"(?:^|[\s;&|(])(?:export\s+)?" + IDENTITY_VARS + r"="
                   + r"|(?i:\$env:)" + IDENTITY_VARS + r"\s*="
                   + r"|\bunset\s+(?:\S+\s+)*" + IDENTITY_VARS + r"\b"
                   + r"|\benv\s+(-i|-u|--unset|--ignore-environment)\b"
                   + r"|(?i:env):\\?" + IDENTITY_VARS + r"\b"),
        "The identity env (GH_CONFIG_DIR, git's credential helpers, the tokens) is set by "
        "scripts/ops/agent_identity.py for the whole session; commands do not override it.",
    ),
    (
        re.compile(r"\.config[\\/]+pbtb-agent\b|\bpbtb-agent[\\/]"),
        "~/.config/pbtb-agent holds the App key and its tokens; nothing reads it but "
        "scripts/ops/agent_identity.py (status, refresh).",
    ),
]
DEREGISTER = re.compile(r"\baws\b(?:\s+\S+)*?\s+ecs\s+deregister-task-definition\b")
DEREGISTER_REASON = (
    "Deregistering a task-definition revision breaks any launcher still naming it (\"TaskDefinition is "
    "inactive\"). Chain it after the check: python scripts/ops/pbtb_ops.py engine-table-check "
    "--deregister <family>:<rev> && aws ecs deregister-task-definition --task-definition <family>:<rev>"
)
TERRAFORM_APPLY = re.compile(TERRAFORM + r"apply\b")
RUN_TASK = re.compile(r"\baws\b(?:\s+\S+)*?\s+ecs\s+run-task\b")
SHADOW_FAMILY = re.compile(r"(?:arn:aws:ecs:[^\s:]+:\d+:task-definition/)?[\w-]*-passivbot-v\d+-rs-shadow-[\w-]+(?::\d+)?")


# The only variables a shadow run-task may set before `aws`.
SHADOW_ENV = r"(?:MSYS_NO_PATHCONV|PYTHONUTF8|PYTHONIOENCODING|AWS_PROFILE|AWS_REGION)=[\w.-]*"
SHADOW_GLOBAL_OPTS = {"--profile": True, "--region": True, "--output": True, "--no-cli-pager": False}
SHADOW_RUN_OPTS = {"--cluster": True, "--task-definition": True, "--count": True,
                   "--profile": True, "--region": True, "--output": True, "--query": True,
                   "--no-cli-pager": False}


def _options(words: list[str], allowed: dict[str, bool]) -> list[tuple[str, str]] | None:
    """`words` as (option, value) pairs, or None when any word is not an allowed option spelled out."""
    pairs, i = [], 0
    while i < len(words):
        name, eq, value = words[i].partition("=")
        if name not in allowed:
            return None
        if allowed[name] and not eq:
            if i + 1 >= len(words):
                return None
            value = words[i + 1]
            i += 1
        elif not allowed[name] and eq:
            return None
        pairs.append((name, value))
        i += 1
    return pairs


def is_shadow_run(segment: str) -> bool:
    """Whether a run-task starts one dry-run shadow and nothing else.

    A shadow's task definition carries no `--live` and bakes USER_ID/BOT_ID
    into its env (passivbot-shadow.tf): run without overrides it cannot send
    orders, and the task-state Lambda, which reads a bot only from overrides,
    never relaunches it. Overrides could add `--live` or name a bot, and a
    count above 1 doubles the shadow, so either keeps the command a human's.

    Only a plain `aws ecs run-task` with the options listed above, each
    spelled out in full, passes: the AWS CLI takes any unique prefix of an
    option (`--override`), so anything else is refused.
    """
    words = segment.split()
    while words and re.fullmatch(SHADOW_ENV, words[0]):
        words = words[1:]
    if not words or words[0] != "aws" or "ecs" not in words:
        return False
    ecs = words.index("ecs")
    if words[ecs + 1:ecs + 2] != ["run-task"] or _options(words[1:ecs], SHADOW_GLOBAL_OPTS) is None:
        return False
    pairs = _options(words[ecs + 2:], SHADOW_RUN_OPTS)
    if pairs is None:
        return False
    defs = [v for k, v in pairs if k == "--task-definition"]
    counts = [v for k, v in pairs if k == "--count"]
    return (len(defs) == 1 and SHADOW_FAMILY.fullmatch(defs[0]) is not None
            and all(c == "1" for c in counts))


def unshadowed_run_task(command: str) -> bool:
    """Whether the command is anything but one plain shadow run-task.

    The exemption is judged on the whole command, never on a piece of it: a
    separator inside quotes or a substitution would let the shell hand `aws`
    words from beyond the piece the check read. So the command, with only
    bash's backslash line continuations joined, may hold only letters,
    digits, `_ . / : = -` and plain spaces: no quote, glob, separator,
    substitution or redirection in bash, and no comma, which PowerShell
    turns into separate arguments.
    """
    joined = re.sub(r"\\\r?\n", " ", command)
    if not re.fullmatch(r"[A-Za-z0-9_./:=-]+(?: +[A-Za-z0-9_./:=-]+)* *", joined.strip(" ")):
        return True
    return not is_shadow_run(" ".join(joined.split()))

# Only while the session lacks the identity env: then these act as the person.
NO_IDENTITY_RULE = (
    re.compile(GH + r"(?=\s|$)|" + GIT + r"\s+(?:--?[\w-]+(?:=\S+)?\s+)*(?:push|commit)\b"),
    "This session has no agent identity, so gh / git push / git commit would act as the person. "
    "On a set-up machine run `python scripts/ops/agent_identity.py env` in this checkout and retry; "
    "the first time, `python scripts/ops/agent_identity.py app-url` (docs/agents.md § Local agents).",
)

GIT_PUSH = re.compile(GIT + r"\s+(?:--?[\w-]+(?:=\S+)?\s+)*push\b([^;&|\n]*)")
# The same names as the gate's branch-name step (.github/scripts/gate.sh).
BRANCH_TYPES = "feat|fix|refactor|perf|test|chore|docs|infra|revert"
BRANCH_NAME = re.compile(rf"^(?:(?:{BRANCH_TYPES})/|claude/(?:{BRANCH_TYPES})-)[a-z0-9][a-z0-9.-]*$")
BRANCH_EXEMPT = re.compile(r"^(?:main|dependabot/.*|revert-\d.*|[^/]*-patch-\d.*)$")
PUSH_VALUE_OPTIONS = ("-o", "--push-option", "--repo", "--receive-pack", "--exec")


def pushed_branches(args: str, current: str | None) -> list[str]:
    """The branch names a `git push <args>` writes, as far as the words tell.

    Deletions and tags write none. A bare name with no `/` other than the
    checked-out branch may be a tag, so it is left out.
    """
    args = re.sub(r"\d*[<>]+(?:&\S*|\s*[^\s&]\S*)?", " ", args)
    words = [w.strip("'\"`()") for w in args.split()]
    if any(w in ("-d", "--delete", "--tags") for w in words):
        return []
    positional, skip = [], False
    for w in words:
        if skip:
            skip = False
        elif w in PUSH_VALUE_OPTIONS:
            skip = True
        elif w and not w.startswith("-"):
            positional.append(w)
    refspecs, kept, skip = positional[1:], [], False
    for spec in refspecs:
        if skip:
            skip = False
        elif spec == "tag":
            skip = True
        else:
            kept.append(spec)
    if not refspecs:
        return [current] if current else []
    names = []
    for spec in kept:
        src, colon, dst = spec.lstrip("+").partition(":")
        if colon and not src:
            continue
        name = dst or src
        if name in ("HEAD", "@"):
            name = current or ""
        name = name.removeprefix("refs/heads/")
        if not name or name.startswith("refs/") or ("/" not in name and name != current):
            continue
        names.append(name)
    return names


def badly_named_push(command: str, current: str | None) -> str | None:
    for m in GIT_PUSH.finditer(command):
        # `git -C <dir>` pushes from another checkout, whose branch the hook does not know.
        here = None if re.search(r"\s-C\s", m.group(0)) else current
        for name in pushed_branches(m.group(1), here):
            if not BRANCH_EXEMPT.match(name) and not BRANCH_NAME.match(name):
                return name
    return None


def current_branch() -> str | None:
    try:
        out = subprocess.run(["git", "branch", "--show-current"], capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout.strip() or None


def has_identity() -> bool:
    """Whether this session runs with the identity env; agent_identity.py owns the check.

    scripts/ops goes at the end of the path: a file there named like a standard
    module (argparse.py) is not code-owned, and first on the path it would run
    inside this hook and could change its verdict.
    """
    sys.path.append(str(Path(__file__).resolve().parents[2] / "scripts" / "ops"))
    try:
        import agent_identity
    except ImportError:
        return False
    return agent_identity.session_has_identity()


def unchecked_deregisters(command: str) -> bool:
    """Whether a deregister is not preceded, in its own `&&` chain, by a check of that revision.

    Read on the raw command: a newline, `;`, `|` or `||` ends a chain, so a
    check on one side does not vouch for a deregister on the other.
    """
    for chain in re.split(r"\n|;|\|\|?|(?<!&)&(?!&)", re.sub(r"\\\r?\n", " ", command)):
        checked: set[str] = set()
        for part in chain.split("&&"):
            if re.search(r"\bengine-table-check\b", part):
                checked.update(r.split("/")[-1] for r in
                               re.findall(r"--deregister[= ]['\"]?([^\s'\"]+)", part))
            if DEREGISTER.search(part):
                revs = re.findall(r"--task-definition[= ]['\"]?([^\s'\"]+)", part)
                if not revs or any(r.split("/")[-1] not in checked for r in revs):
                    return True
    return False


def missing_consumers(command: str) -> list[str]:
    """Engine-table consumers an apply leaves out; engine_consumers.py owns the rule.

    `scripts/ops` is not a package, so it is appended to the path before the
    import. A checkout without the module cannot be checked and is let through:
    the regex rules still apply.
    """
    sys.path.append(str(Path(__file__).resolve().parents[2] / "scripts" / "ops"))
    try:
        import engine_consumers
    except ImportError:
        return []
    return engine_consumers.missing_targets(command)


def verdict(command: str, identity: bool = True, branch: str | None = None) -> str | None:
    """The refusal reason for a command, or None when it may run; `branch` is the checked-out one."""
    flat = " ".join(command.split())
    rules = RULES if identity else RULES + [NO_IDENTITY_RULE]
    for pattern, reason in rules:
        if pattern.search(flat):
            return reason
    if RUN_TASK.search(flat) and unshadowed_run_task(command):
        return ECS_TASK_REASON
    bad = badly_named_push(command, branch)
    if bad:
        return (f"'{bad}' is not named for its change (docs/conventions.md § Branch Naming): "
                "<type>/<kebab-summary>, or claude/<type>-<kebab-summary> from a cloud session. "
                "Rename the local branch with `git branch -m <new-name>` and push that; if a PR is "
                "already open on it, cut a new branch and open a new PR instead.")
    if DEREGISTER.search(flat) and unchecked_deregisters(command):
        return DEREGISTER_REASON
    # Each apply is judged on its own -target flags: a plan beside it carries none of its scope.
    joined = re.sub(r"\\\r?\n", " ", command)
    applies = [seg for seg in re.split(r"\n|;|&&|\|\|?|(?<!&)&(?!&)", joined) if TERRAFORM_APPLY.search(seg)]
    for seg in applies:
        missing = missing_consumers(" ".join(seg.split()))
        if missing:
            return ("This apply re-registers a passivbot task definition and deregisters the old revision, "
                    "but leaves out launchers that hold the engine table; they would launch an inactive "
                    "revision. Add: " + " ".join(f"-target={m}" for m in missing)
                    + " (python scripts/ops/engine_consumers.py lists them all).")
    return None


def main() -> int:
    try:
        call = json.load(sys.stdin)
        command = call.get("tool_input", {}).get("command", "")
    except (ValueError, AttributeError):
        return 0
    if not isinstance(command, str):
        return 0
    branch = current_branch() if GIT_PUSH.search(command) else None
    reason = verdict(command, has_identity(), branch)
    if reason is None:
        return 0
    print(json.dumps({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    }))
    return 0


CASES: list[tuple[str, bool, bool]] = [
    # (command, allowed with the identity env, allowed without it)
    ("terraform plan -target=module.lambda_mcp_http", True, True),
    ("AWS_PROFILE=dev terraform -chdir=terraform/envs/dev plan -input=false -no-color", True, True),
    ("terraform apply -target=module.lambda_task_state_change_handler -target=module.lambda_mcp_http -target=module.lambda_telebot_webhook "
     "-target=aws_ssm_parameter.telebot_base_env", True, True),
    ("terraform apply -input=false -target module.chart_bucket", True, True),
    ("terraform -chdir=terraform/envs/dev apply -auto-approve -target=module.network.aws_instance.nat", True, True),
    ("terraform import 'module.x.aws_cloudwatch_log_group.this' /aws/lambda/x", True, True),
    ("terraform apply", False, False),
    ("cd terraform/envs/dev && terraform apply -auto-approve", False, False),
    ("AWS_PROFILE=dev terraform -chdir=terraform/envs/dev apply -input=false", False, False),
    ("terraform apply -target=module.x -destroy", False, False),
    ("terraform destroy -target=module.x", False, False),
    ("MSYS_NO_PATHCONV=1 docker exec app-node bash -lc 'cd /app && terraform apply'", False, False),
    ("terraform apply -replace=module.lambda_x.module.base.aws_lambda_function.this", False, False),
    # a passivbot line's apply must carry every consumer of the engine table
    ("terraform apply -target='module.passivbot_task[\"9\"]' -target=module.lambda_task_state_change_handler "
     "-target=aws_ssm_parameter.telebot_base_env", False, False),
    ("terraform apply -target='module.passivbot_task[\"9\"]' -target=module.lambda_task_state_change_handler "
     "-target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env", True, True),
    ("terraform apply -target=module.passivbot_task -target module.lambda_task_state_change_handler "
     "-target module.lambda_mcp_http -target module.lambda_telebot_webhook -target aws_ssm_parameter.telebot_base_env", True, True),
    ("terraform -chdir=terraform/envs/dev apply -target=module.passivbot_task.aws_ecs_task_definition.main", False, False),
    ("terraform plan -target='module.passivbot_task[\"9\"]'", True, True),
    # any one consumer drags a pending task-definition change in with it
    ("terraform apply -target=module.lambda_mcp_http", False, False),
    ("terraform apply -target=module.lambda_task_state_change_handler", False, False),
    ("terraform apply -target=module.lambda_daily_pnl_snapshot", True, True),
    # a block reading a consumer's output drags the consumer, and so the task definitions, in
    ("terraform apply -target=aws_lambda_permission.mcp_http_invoke", False, False),
    ("terraform apply \\\n  -target=module.passivbot_task \\\n  -target=module.lambda_mcp_http", False, False),
    ("terraform apply \\\n  -target=module.passivbot_task \\\n  -target=module.lambda_mcp_http \\\n  -target=module.lambda_telebot_webhook \\\n"
     "  -target=module.lambda_task_state_change_handler \\\n  -target=aws_ssm_parameter.telebot_base_env", True, True),
    ("terraform plan -target=module.passivbot_task -target=module.lambda_task_state_change_handler "
     "-target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env && "
     "terraform apply -target=module.passivbot_task", False, False),
    ("terraform apply -target=aws_iam_role_policy.gh_deploy", False, False),
    ("bash -lc 'cd /app/terraform/envs/dev && terraform apply -target=module.lambda_task_state_change_handler "
     "-target=module.passivbot_task'", False, False),
    ("terraform apply -target=module.passivbot_task -target=module.lambda_task_state_change_handler.aws_iam_role.x "
     "-target=module.lambda_mcp_http -target=module.lambda_telebot_webhook -target=aws_ssm_parameter.telebot_base_env", False, False),
    ("aws ecs deregister-task-definition --task-definition scalable-cluster-dev-passivbot-v9:1", False, False),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister scalable-cluster-dev-passivbot-v9:1 "
     "&& aws ecs deregister-task-definition --task-definition scalable-cluster-dev-passivbot-v9:1", True, True),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister x:1; "
     "aws ecs deregister-task-definition --task-definition x:1", False, False),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister x:1 || "
     "aws ecs deregister-task-definition --task-definition x:1", False, False),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister a:1 && "
     "aws ecs deregister-task-definition --task-definition b:2", False, False),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister arn:aws:ecs:r:1:task-definition/a:1 && "
     "aws ecs deregister-task-definition --task-definition a:1", True, True),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister a:1 && "
     "aws ecs deregister-task-definition --task-definition a:1; "
     "aws ecs deregister-task-definition --task-definition c:3", False, False),
    ("python scripts/ops/pbtb_ops.py engine-table-check --deregister x:1 && true\n"
     "aws ecs deregister-task-definition --task-definition x:1", False, False),
    ("aws ecs describe-tasks --cluster c --tasks t", True, True),
    ("aws ecs list-tasks --cluster c", True, True),
    ("python scripts/ops/pbtb_ops.py bot-status all --memory", True, True),
    ("aws ecs run-task --cluster c --task-definition td", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs", False, False),
    ("aws ecs run-task --profile dev --region ap-northeast-1 --cluster scalable-cluster-dev-cluster "
     "--task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus --count 1", True, True),
    ("aws ecs run-task --cluster c --task-definition=scalable-cluster-dev-passivbot-v8-rs-shadow-paper2:1", True, True),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--count 2", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--overrides '{\"containerOverrides\":[]}'", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--cli-input-json file://x.json", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus && "
     "aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-x "
     "--task-definition scalable-cluster-dev-passivbot-v9", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus `\n"
     "  --overrides '{}'", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus `\n"
     "  --count 5", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--override '{}'", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--cou 3", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--task-def scalable-cluster-dev-passivbot-v9", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "$ARGS", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "@a", False, False),
    ("echo --overrides x | xargs aws ecs run-task --task-definition "
     "scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--count 1 --query \"x;\" --overrides 'containerOverrides=[]' --count 3", False, False),
    ("aws ecs run-task --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--cluster `\ntrue\necho c --overrides x`", False, False),
    ("aws() { command aws \"$@\" --overrides x; }; aws ecs run-task --cluster c "
     "--task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus", False, False),
    ("PATH=/tmp/evil aws ecs run-task --cluster c "
     "--task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus", False, False),
    ("aws ecs run-task --cluster c --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--query 'tasks[0].taskArn'", False, False),
    ("aws ecs run-task --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--cluster scalable-cluster-dev-cluster,--overrides,file://o.json", False, False),
    ("aws ecs run-task --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--cluster c,--task-definition,scalable-cluster-dev-passivbot-v9", False, False),
    ("aws ecs run-task --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus "
     "--query x,--count,5", False, False),
    ("aws ecs run-task --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus\r--count 5", False, False),
    ("MSYS_NO_PATHCONV=1 aws --profile dev ecs run-task --cluster scalable-cluster-dev-cluster \\\n"
     "  --task-definition scalable-cluster-dev-passivbot-v9-rs-shadow-sisyphus --count 1 --no-cli-pager", True, True),
    ("PYTHONUTF8=1 aws --profile dev ecs stop-task --cluster c --task t", False, False),
    ("aws lambda invoke --function-name f out.json", True, True),
    ("echo 'terraform applying is fun'", True, True),
    # The words inside a quoted argument are not told apart from a command;
    # search with a pattern that does not spell the command out.
    ("grep -rn 'terraform apply' docs/", False, False),
    ("grep -rn 'terraform appl' docs/", True, True),
    # the local agent identity
    ("gh pr create --base main --head feat/x --title 'feat: x' --body-file b.md", True, False),
    ("gh pr view 12 --json author -q .author.login", True, False),
    ("cd site && npm run build && gh workflow run pages-publish.yml --ref main", True, False),
    ("'C:\\Program Files\\GitHub CLI\\gh.exe' pr list", True, False),
    ("git push -u origin feat/local-agent-identity", True, False),
    ("git -C ../other push --force-with-lease", True, False),
    ("git commit -F - <<'EOF'", True, False),
    ("git -c core.hooksPath=/dev/null commit -m 'x'", True, False),
    ("git status --short && git diff --stat", True, True),
    ("git log --oneline -5 origin/main", True, True),
    ("python scripts/ops/agent_identity.py status", True, True),
    ("python scripts/ops/nat_rebuild.py --dry-run", True, True),
    # A quoted `gh` is taken for a command, like the terraform cases above.
    ("grep -rn \"gh pr\" docs/", True, False),
    ("bash -c \"gh pr merge 1\"", True, False),
    ("bash -lc 'gh auth token'", False, False),
    ("echo `gh auth token`", False, False),
    ("gh auth status", True, False),
    ("gh auth token", False, False),
    ("gh auth switch --user iengai", False, False),
    ("gh auth setup-git", False, False),
    ("gh auth status --show-token", False, False),
    ("gh auth status -h github.com -t", False, False),
    ("printf 'protocol=https\\nhost=github.com\\n' | gh auth git-credential get", False, False),
    ("python scripts/ops/agent_identity.py credential get", False, False),
    ("git config --get credential.helper", True, True),
    ("git config user.email x && grep -n credential.helper docs/agents.md", True, True),
    ("printf 'protocol=https\\nhost=github.com\\n' | git credential fill", False, False),
    ("git -c credential.helper= push", False, False),
    ("git config --global credential.helper manager", False, False),
    ("git credential-manager --version", True, True),
    ("gh secret set SENTRY_AUTH_TOKEN --body x", False, False),
    ("gh variable set LOCAL_AGENT_USER_ID --body 1", False, False),
    ("gh variable list", True, False),
    ("GH_CONFIG_DIR= gh pr list", False, False),
    ("GH_TOKEN=abc gh api user", False, False),
    ("export GIT_CONFIG_COUNT=0", False, False),
    ("unset GH_CONFIG_DIR; gh pr list", False, False),
    ("env -u GH_CONFIG_DIR gh pr list", False, False),
    ("$env:GH_CONFIG_DIR = ''; gh pr list", False, False),
    ("Remove-Item Env:\\GH_CONFIG_DIR", False, False),
    ("$ENV:gh_config_dir = ''", False, False),
    ("cd ~/.config && cat pbtb-agent/private-key.pem", False, False),
    ("cat ~/.config/pbtb-agent/private-key.pem", False, False),
    ("Get-Content $HOME\\.config\\pbtb-agent\\gh\\hosts.yml", False, False),
    ("echo $GIT_AUTHOR_NAME", True, True),
]

# (command, checked-out branch, allowed) with the identity env
BRANCH_CASES: list[tuple[str, str | None, bool]] = [
    ("git push -u origin claude/fix-rate-limit", "claude/fix-rate-limit", True),
    ("git push", "feat/x", True),
    ("git push -u origin claude/project-thread-w1zuf3", "claude/project-thread-w1zuf3", False),
    ("git push", "worktree-abc", False),
    ("git push origin HEAD", "claude/project-thread-x", False),
    ("git push origin HEAD:refs/heads/fix/x", "claude/project-thread-x", True),
    ("git push origin x:claude/whatever", "fix/y", False),
    ("git push origin --delete claude/project-thread-x", "fix/y", True),
    ("git push origin :claude/project-thread-x", "fix/y", True),
    ("git push origin main", "fix/y", True),
    ("git fetch origin && git push -u origin docs/branch-naming", "docs/branch-naming", True),
    ("git status && git push", "Feat/X", False),
    ("git push", None, True),
    ("git log --oneline", "worktree-abc", True),
    ("git push -u origin claude/fix-x 2>&1 | tail -5", "claude/fix-x", True),
    ("git push origin fix/x > /tmp/log", "fix/x", True),
    ("(cd wt && git push origin fix/x)", "main", True),
    ("git push -o ci.skip origin fix/x", "fix/x", True),
    ("git push origin v1.2.0", "fix/x", True),
    ("git push origin tag v1.2.0", "fix/x", True),
    ("git push origin refs/tags/v1", "fix/x", True),
    ("git push origin revert-12-abc", "revert-12-abc", True),
    ("git push", "octo-patch-1", True),
    ("git push origin @", "worktree-abc", False),
    ("git push -u origin worktree-abc 2>&1", "worktree-abc", False),
    ("git -C ../wt push", "fix/x", True),
    ("git -C ../wt push origin claude/project-thread-x", "fix/x", False),
]


def self_test() -> int:
    bad = 0
    total = 0
    for command, with_identity, without_identity in CASES:
        for identity, allowed in ((True, with_identity), (False, without_identity)):
            total += 1
            got = verdict(command, identity) is None
            if got != allowed:
                bad += 1
                print(f"FAIL {'allowed' if got else 'denied'}, expected {'allowed' if allowed else 'denied'} "
                      f"({'with' if identity else 'without'} identity): {command}")
    for command, branch, allowed in BRANCH_CASES:
        total += 1
        if (verdict(command, True, branch) is None) != allowed:
            bad += 1
            print(f"FAIL branch case, expected {'allowed' if allowed else 'denied'}: {command} (on {branch})")
    print(f"{total - bad}/{total} cases pass")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(self_test() if "--self-test" in sys.argv[1:] else main())
