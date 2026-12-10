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
_ATTR = re.compile(r"^\s*([A-Za-z_][\w-]*)\s*=(?!=)")
_HEREDOC = re.compile(r"<<-?([A-Za-z_]\w*)[ \t]*\n")


def scan(text: str) -> tuple[str, str]:
    """Two views of an HCL source, both the length of the input.

    `code` has comments blanked and keeps everything else, so a reference
    inside `"${…}"` is still seen. `struct` additionally blanks every string
    and heredoc, interpolations included, so the braces and `=` left in it are
    the block structure. Newlines survive in both.
    """
    code, struct = [], []
    # Each frame is "code" with its own brace count (a `${` interpolation is
    # code inside a string) or "str".
    stack: list[list] = [["code", 0]]
    i, n = 0, len(text)

    def emit(s: str, structural: bool):
        code.append(s)
        struct.append(s if structural else "".join(ch if ch == "\n" else " " for ch in s))

    while i < n:
        c = text[i]
        top = stack[-1]
        in_string = top[0] == "str"
        if in_string:
            if c == "\\" and i + 1 < n:
                emit(text[i:i + 2], False)
                i += 2
            elif c == '"':
                emit(c, False)
                stack.pop()
                i += 1
            elif text.startswith("${", i) or text.startswith("%{", i):
                emit(text[i:i + 2], False)
                stack.append(["interp", 0])
                i += 2
            else:
                emit(c, False)
                i += 1
            continue
        nested = len(stack) > 1
        if c == '"':
            emit(c, False)
            stack.append(["str", 0])
            i += 1
        elif c == "#" or text.startswith("//", i):
            end = text.find("\n", i)
            end = n if end < 0 else end
            code.append(" " * (end - i))
            struct.append(" " * (end - i))
            i = end
        elif text.startswith("/*", i):
            end = text.find("*/", i + 2)
            end = n if end < 0 else end + 2
            blank = "".join(ch if ch == "\n" else " " for ch in text[i:end])
            code.append(blank)
            struct.append(blank)
            i = end
        elif (m := _HEREDOC.match(text, i)):
            # Heredoc body runs to the line holding only the marker.
            body_start = m.end()
            close = re.compile(r"^[ \t]*" + re.escape(m.group(1)) + r"[ \t]*$", re.M).search(text, body_start)
            end = n if close is None else close.end()
            emit(text[i:end], False)
            i = end
        elif c == "{":
            top[1] += 1
            emit(c, not nested)
            i += 1
        elif c == "}":
            if top[0] == "interp" and top[1] == 0:
                stack.pop()
                emit(c, False)
            else:
                top[1] -= 1
                emit(c, not nested)
            i += 1
        else:
            emit(c, not nested)
            i += 1
    return "".join(code), "".join(struct)


def strip_comments(text: str) -> str:
    """The source with comments blanked out, strings and heredocs kept."""
    return scan(text)[0]


def blocks(text: str) -> list[tuple[str, list[str], str, list[tuple[str, str]]]]:
    """Top-level blocks as (kind, labels, body, attributes at depth 1)."""
    code, struct = scan(text)
    result = []
    depth = 0
    cur = None
    attr = None
    for line, shape in zip(code.split("\n"), struct.split("\n")):
        if depth == 0:
            h = _HEADER.match(line)
            if h:
                cur = (h.group(1), re.findall(r'"([^"]*)"', h.group(2)), [line], [])
                attr = None
                inner = shape[shape.find("{") + 1:]
                if inner.count("{") - inner.count("}") == -1:
                    # A one-line block: `locals { t = expr }`.
                    a = _ATTR.match(inner)
                    if a:
                        cur[3].append((a.group(1), [line]))
        elif cur is not None:
            cur[2].append(line)
            a = _ATTR.match(shape) if depth == 1 else None
            if a:
                attr = (a.group(1), [line])
                cur[3].append(attr)
            elif attr is not None:
                attr[1].append(line)
        depth += shape.count("{") - shape.count("}")
        if depth == 0 and cur is not None:
            result.append((cur[0], cur[1], "\n".join(cur[2]),
                           [(name, "\n".join(body)) for name, body in cur[3]]))
            cur, attr = None, None
    return result


def _refs(body: str, tokens: set[str]) -> bool:
    return any(re.search(r"(?<![\w.-])" + re.escape(t) + r"(?![\w-])", body) for t in tokens)


def _parse(env_dir: Path) -> list:
    parsed = []
    for f in sorted(env_dir.glob("*.tf")):
        parsed.extend(blocks(f.read_text(encoding="utf-8")))
    return parsed


def _address(kind: str, labels: list[str]) -> str | None:
    if kind == "module" and labels:
        return f"module.{labels[0]}"
    if kind == "resource" and len(labels) == 2:
        return f"{labels[0]}.{labels[1]}"
    return None


def _derived_locals(parsed: list, tokens: set[str]) -> set[str]:
    """`tokens` plus every local computed from one of them, to a fixed point."""
    tokens = set(tokens)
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
    return tokens


def _readers(parsed: list, tokens: set[str]) -> set[str]:
    found = set()
    for kind, labels, body, _ in parsed:
        addr = _address(kind, labels)
        if addr and addr != SOURCE and _refs(body, tokens):
            found.add(addr)
    return found


def consumers(env_dir: Path = ENV_DIR) -> set[str]:
    """Terraform addresses of every block that reads the passivbot task definitions."""
    parsed = _parse(env_dir)
    return _readers(parsed, _derived_locals(parsed, {SOURCE}))


def dependents(env_dir: Path = ENV_DIR) -> set[str]:
    """Every block whose apply drags the task definitions in: the consumers and
    whatever reads them (a lambda permission naming the function, a policy
    naming the base-env parameter), to a fixed point."""
    parsed = _parse(env_dir)
    tokens = {SOURCE}
    found: set[str] = set()
    while True:
        tokens = _derived_locals(parsed, tokens)
        new = _readers(parsed, tokens) - found
        if not new:
            return found
        found |= new
        tokens |= new


def targets_of(command: str) -> list[str]:
    """The -target addresses of a terraform command, quotes and trailing shell syntax removed."""
    raw = re.findall(r"(?:^|\s)-target(?:=|\s+)('[^']*'|\"(?:[^\"\\]|\\.)*\"|\S+)", command)
    out = []
    for t in raw:
        if len(t) >= 2 and t[0] == t[-1] and t[0] in "'\"":
            t = t[1:-1]
        out.append(t.replace('\\"', '"').rstrip("'\"`;)&|"))
    return out


def covers(target: str, address: str) -> bool:
    """Whether -target=<target> applies the whole block at <address>."""
    return target == address or address.startswith(target + ".") or address.startswith(target + "[")


def touches(target: str, address: str) -> bool:
    """Whether -target=<target> applies any part of the block at <address>."""
    return covers(target, address) or target.startswith(address + ".") or target.startswith(address + "[")


def missing_targets(command: str, env_dir: Path = ENV_DIR) -> list[str]:
    """Consumers an apply leaves out when it can re-register a passivbot line, else [].

    A target drags in everything it depends on, so an apply of any block in
    dependents() re-registers a pending task-definition change too.
    """
    targets = targets_of(command)
    if not any(touches(t, a) for t in targets for a in dependents(env_dir) | {SOURCE}):
        return []
    return sorted(a for a in consumers(env_dir) if not any(covers(t, a) for t in targets))


if __name__ == "__main__":
    for a in sorted(consumers()):
        print(a)
