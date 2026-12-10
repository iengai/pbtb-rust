"""Which terraform blocks consume the passivbot engine table.

Each launcher holds its own copy of the per-engine task-definition table
(terraform/envs/dev/main.tf, `local.td_passivbot_by_engine` and
`local.passivbot_families`). A revision bump registers a new revision and
deregisters the old one in the same apply, so an apply that leaves out one
consumer leaves that launcher pointing at an INACTIVE revision: its next
RunTask fails with "TaskDefinition is inactive".

This module reads the .tf sources (no terraform, no AWS) and returns the
addresses of every `module` / `resource` block that reads the task-definition
module, directly or through a local derived from it. The shell guard uses the
set to refuse an apply that targets a passivbot line without all of them, and
the ops tests pin pbtb_ops' launcher list to it, so a new consumer cannot be
added in terraform without both checks learning about it.
"""
from __future__ import annotations

import re
from pathlib import Path

ENV_DIR = Path(__file__).resolve().parents[2] / "terraform" / "envs" / "dev"
SOURCE = "module.passivbot_task"
_HEADER = re.compile(r'^\s*(module|resource|data|locals|output|variable|terraform|provider|moved|import|check)\b'
                     r'((?:\s+"[^"]*")*)\s*\{')
_ATTR = re.compile(r"^\s*([A-Za-z_][\w-]*)\s*=")
_HEREDOC = re.compile(r"<<-?\s*([A-Za-z_]\w*)")


def strip_comments(text: str) -> str:
    """The source with comments blanked out, strings and heredocs kept.

    Newlines survive so line structure (and thus attribute starts) is intact.
    """
    out, i, n = [], 0, len(text)
    in_str = False
    heredoc = None
    while i < n:
        c = text[i]
        if heredoc is not None:
            end = text.find("\n", i)
            stop = n if end < 0 else end + 1
            line = text[i:stop]
            out.append(line)
            if line.strip() == heredoc:
                heredoc = None
            i = stop
            continue
        if in_str:
            out.append(c)
            if c == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            out.append(c)
            i += 1
            continue
        if c == "#" or text.startswith("//", i):
            end = text.find("\n", i)
            i = n if end < 0 else end
            continue
        if text.startswith("/*", i):
            end = text.find("*/", i + 2)
            seg = text[i:n if end < 0 else end + 2]
            out.append("\n" * seg.count("\n"))
            i = n if end < 0 else end + 2
            continue
        m = _HEREDOC.match(text, i)
        if m:
            heredoc = m.group(1)
            end = text.find("\n", i)
            stop = n if end < 0 else end + 1
            out.append(text[i:stop])
            i = stop
            continue
        out.append(c)
        i += 1
    return "".join(out)


def _depth_changes(line: str) -> int:
    """Net brace depth of one comment-free line, braces inside strings ignored."""
    depth, in_str, i = 0, False, 0
    while i < len(line):
        c = line[i]
        if in_str:
            if c == "\\":
                i += 2
                continue
            if c == '"':
                in_str = False
        elif c == '"':
            in_str = True
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
        i += 1
    return depth


def blocks(text: str) -> list[tuple[str, list[str], str, list[tuple[str, str]]]]:
    """Top-level blocks as (kind, labels, body, attributes at depth 1).

    Heredoc lines are part of the body but do not move the depth.
    """
    result = []
    depth = 0
    cur = None
    attr = None
    heredoc = None
    for line in strip_comments(text).splitlines():
        if heredoc is not None:
            if cur is not None:
                cur[2].append(line)
                if attr is not None:
                    attr[1].append(line)
            if line.strip() == heredoc:
                heredoc = None
            continue
        m = _HEREDOC.search(line)
        if m and '"' not in line[:m.start()].replace('\\"', ""):
            heredoc = m.group(1)
        if depth == 0:
            h = _HEADER.match(line)
            if h:
                labels = re.findall(r'"([^"]*)"', h.group(2))
                cur = (h.group(1), labels, [line], [])
                attr = None
        elif cur is not None:
            cur[2].append(line)
            if depth == 1:
                a = _ATTR.match(line)
                if a:
                    attr = (a.group(1), [line])
                    cur[3].append(attr)
                elif attr is not None:
                    attr[1].append(line)
            elif attr is not None:
                attr[1].append(line)
        depth += _depth_changes(line)
        if depth == 0 and cur is not None:
            result.append((cur[0], cur[1], "\n".join(cur[2]),
                           [(name, "\n".join(body)) for name, body in cur[3]]))
            cur, attr = None, None
    return result


def _refs(body: str, tokens: set[str]) -> bool:
    return any(re.search(re.escape(t) + r"(?![\w-])", body) for t in tokens)


def consumers(env_dir: Path = ENV_DIR) -> set[str]:
    """Terraform addresses of every block that reads the passivbot task definitions."""
    parsed = []
    for f in sorted(env_dir.glob("*.tf")):
        parsed.extend(blocks(f.read_text(encoding="utf-8")))
    tokens = {SOURCE}
    changed = True
    while changed:
        changed = False
        for kind, _, _, attrs in parsed:
            if kind != "locals":
                continue
            for name, body in attrs:
                tok = f"local.{name}"
                if tok not in tokens and _refs(body, tokens):
                    tokens.add(tok)
                    changed = True
    found = set()
    for kind, labels, body, _ in parsed:
        if kind == "module" and labels:
            addr = f"module.{labels[0]}"
        elif kind == "resource" and len(labels) == 2:
            addr = f"{labels[0]}.{labels[1]}"
        else:
            continue
        if addr != SOURCE and _refs(body, tokens):
            found.add(addr)
    return found


def targets_of(command: str) -> list[str]:
    """The -target addresses of a terraform command, quotes removed."""
    raw = re.findall(r"(?:^|\s)-target(?:=|\s+)('[^']*'|\"(?:[^\"\\]|\\.)*\"|\S+)", command)
    out = []
    for t in raw:
        if len(t) >= 2 and t[0] == t[-1] and t[0] in "'\"":
            t = t[1:-1]
        out.append(t.replace('\\"', '"'))
    return out


def covers(target: str, address: str) -> bool:
    """Whether -target=<target> includes the block at <address>."""
    return (target == address or address.startswith(target + ".") or address.startswith(target + "[")
            or target.startswith(address + ".") or target.startswith(address + "["))


def missing_targets(command: str, env_dir: Path = ENV_DIR) -> list[str]:
    """Consumers an apply leaves out when it targets a passivbot line, else []."""
    targets = targets_of(command)
    if not any(covers(t, SOURCE) for t in targets):
        return []
    return sorted(a for a in consumers(env_dir) if not any(covers(t, a) for t in targets))


if __name__ == "__main__":
    for a in sorted(consumers()):
        print(a)
