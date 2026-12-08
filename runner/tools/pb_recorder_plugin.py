"""pytest plugin: record every passivbot_rust.compute_ideal_orders_json call.

Accepted calls are written in the docs/RECORDER.md format
(`<utc_ms>_<hash>.in.json` / `.out.json`). Calls the extension rejects go to
`rejected/<utc_ms>_<hash>.in.json` with the exception's message in
`.err.txt`, so a replay can check that the same inputs are refused with the
same message. Inputs are keyed by the sha256 of their text: a repeat of an
input already seen is counted, not written again.
"""
import hashlib, json, os, subprocess, sys, time
# Load the extension from the checkout's src/ (freshly built), never from
# site-packages: pytest plugins import before tests/conftest.py fixes sys.path.
_root = os.getcwd()
sys.path.insert(0, os.path.join(_root, "src"))
import passivbot_rust as pbr

_dir = os.environ["PB_RUNNER_RECORD_DIR"]
_rejected_dir = os.path.join(_dir, "rejected")
os.makedirs(_rejected_dir, exist_ok=True)
_orig = pbr.compute_ideal_orders_json
_seen = set()
_count = {"calls": 0, "ok": 0, "rejected": 0, "duplicates": 0, "not_str": 0}


def _write(path, text):
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def _message(exc):
    # MissingEmaError carries (message, symbol_idx); every other error is a
    # ValueError whose only argument is the message.
    if exc.args and isinstance(exc.args[0], str):
        return exc.args[0]
    return str(exc)


def _rec(input_json):
    _count["calls"] += 1
    if not isinstance(input_json, str):
        _count["not_str"] += 1
        return _orig(input_json)
    digest = hashlib.sha256(input_json.encode("utf-8")).hexdigest()[:16]
    first = digest not in _seen
    _seen.add(digest)
    stem = "%d_%s" % (int(time.time() * 1000), digest)
    try:
        out = _orig(input_json)
    except Exception as exc:
        if first:
            _count["rejected"] += 1
            _write(os.path.join(_rejected_dir, stem + ".in.json"), input_json)
            _write(os.path.join(_rejected_dir, stem + ".err.txt"), _message(exc))
        else:
            _count["duplicates"] += 1
        raise
    if first:
        _count["ok"] += 1
        _write(os.path.join(_dir, stem + ".in.json"), input_json)
        _write(os.path.join(_dir, stem + ".out.json"), out)
    else:
        _count["duplicates"] += 1
    return out


pbr.compute_ideal_orders_json = _rec


def _git(*args):
    return subprocess.check_output(["git", *args], cwd=_root, text=True).strip()


_manifest = {
    "producer": "pytest + pb_recorder_plugin (passivbot's own orchestrator tests)",
    "passivbot_commit": _git("rev-parse", "HEAD"),
    "passivbot_describe": _git("describe", "--tags", "--always"),
    "extension_path": pbr.__file__,
    "runtime_build_info": pbr.runtime_build_info(),
    "python": sys.version.split()[0],
    "recorded_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
}


def pytest_sessionfinish(session, exitstatus):
    _manifest.update(
        test_files=sorted({os.path.relpath(str(item.fspath), str(session.config.rootpath)).replace(os.sep, "/") for item in session.items}),
        pytest_exitstatus=int(exitstatus),
        calls=_count["calls"],
        accepted_unique=_count["ok"],
        rejected_unique=_count["rejected"],
        duplicates=_count["duplicates"],
        non_str_calls=_count["not_str"],
    )
    with open(os.path.join(_dir, "MANIFEST.json"), "w", encoding="utf-8") as f:
        json.dump(_manifest, f, indent=2)
        f.write("\n")
    print(
        "\n[pb-recorder] calls=%(calls)d accepted=%(ok)d rejected=%(rejected)d "
        "duplicates=%(duplicates)d non_str=%(not_str)d" % _count
        + " -> " + _dir
    )
