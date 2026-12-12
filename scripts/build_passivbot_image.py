#!/usr/bin/env python3
"""Build + push the passivbot live image to ECR via the free ARM CodeBuild project.

The image is `linux/arm64` (the cluster is t4g/Graviton). We build it on a native
arm64 CodeBuild fleet — NOT locally under QEMU — using the one-time project
`pbtb-passivbot-image-builder` (see deploy/passivbot-image/README.md).

Our build files (Dockerfile.ecs, buildspec.yml, entrypoint.sh) live in this repo
under deploy/passivbot-image/ and are the source of truth. The upstream passivbot
code comes from --passivbot-dir. This script overlays the former onto a subset of
the latter, zips it, uploads it as the CodeBuild source, and starts the build.

The build files come from deploy/passivbot-image-v<major>/ when that directory
exists for the tag's major (v9 has its own: a different build and entrypoint),
else from deploy/passivbot-image/.

Usage:
  python scripts/build_passivbot_image.py --tag v8.1.0-arm64
  python scripts/build_passivbot_image.py --tag v8.2.0-arm64 --passivbot-dir E:/projects/passivbot
  python scripts/build_passivbot_image.py --tag v9.0.0-pbtb1-arm64 --passivbot-dir <iengai/passivbot checkout>
"""

import argparse
import json
import os
import posixpath
import subprocess
import sys
import tempfile
import time
import zipfile

REPO_ROOT = posixpath.dirname(posixpath.dirname(__file__.replace("\\", "/")))


def tag_major(tag: str) -> int:
    return int(tag.lstrip("vV").split(".")[0])


def deploy_dir(tag: str) -> str:
    versioned = posixpath.join(REPO_ROOT, "deploy", f"passivbot-image-v{tag_major(tag)}")
    if os.path.isdir(versioned):
        return versioned
    return posixpath.join(REPO_ROOT, "deploy", "passivbot-image")

# Our build files (overlaid from this repo) and the upstream subset we ship.
# Every regular file in the chosen deploy directory except its README is ours,
# through the same `_skip` filter as upstream's (keys, bytecode).
UPSTREAM_FLAT = [
    ".dockerignore", "broker_codes.hjson", "pyproject.toml", "setup.py",
    "requirements-dev.txt", "requirements-full.txt",
    "requirements-live.txt", "requirements-rust.txt",
]
UPSTREAM_TREES = ["src", "passivbot-rust/src"]
UPSTREAM_EXTRA = ["passivbot-rust/Cargo.toml", "passivbot-rust/Cargo.lock"]
# v9's wheel build reads these as well (rust-toolchain pin, packaged schema).
UPSTREAM_V9 = [
    "MANIFEST.in", "rust-toolchain.toml", "schemas/config-v9.schema.json",
    "passivbot-rust/build.rs",
]

PROJECT = "pbtb-passivbot-image-builder"
SRC_BUCKET = "scalable-cluster-dev-lambda-code"
SRC_KEY = "passivbot-build/source.zip"


def _skip(rel: str) -> bool:
    parts = rel.split("/")
    if "__pycache__" in parts:
        return True
    if rel.endswith((".pyd", ".pyc", ".pyo")):
        return True
    if posixpath.basename(rel) == "api-keys.json":  # never ship live keys
        return True
    return False


def stage_zip(passivbot_dir: str, out_zip: str, tag: str) -> int:
    added = 0
    ours = deploy_dir(tag)
    upstream = UPSTREAM_FLAT + UPSTREAM_EXTRA + (UPSTREAM_V9 if tag_major(tag) >= 9 else [])
    with zipfile.ZipFile(out_zip, "w", zipfile.ZIP_DEFLATED) as z:
        for f in sorted(os.listdir(ours)):
            if f == "README.md" or _skip(f) or not os.path.isfile(posixpath.join(ours, f)):
                continue
            z.write(posixpath.join(ours, f), f)
            added += 1
        for f in upstream:
            if os.path.isfile(posixpath.join(ours, f)):
                continue  # ours replaces upstream's (v9's .dockerignore)
            src = posixpath.join(passivbot_dir, f)
            if not os.path.isfile(src):
                if f in UPSTREAM_V9:
                    raise SystemExit(f"MISSING upstream file the v9 build needs: {f}")
                print(f"MISSING upstream file: {f}", file=sys.stderr)
                continue
            z.write(src, f)
            added += 1
        for tree in UPSTREAM_TREES:
            base = posixpath.join(passivbot_dir, tree)
            for dirpath, dirnames, filenames in os.walk(base):
                dirnames[:] = [d for d in dirnames if d != "__pycache__"]
                for name in filenames:
                    full = posixpath.join(dirpath.replace("\\", "/"), name)
                    rel = posixpath.relpath(full, passivbot_dir).replace("\\", "/")
                    if _skip(rel):
                        continue
                    z.write(full, rel)
                    added += 1
    return added


def aws(args: list[str], profile: str, region: str, capture=True):
    cmd = ["aws"] + args + ["--region", region]
    if profile:
        cmd += ["--profile", profile]
    return subprocess.run(cmd, check=True, capture_output=capture, text=True)


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--tag", required=True, help="image tag, dotted semver, e.g. v7.12.0-arm64")
    p.add_argument("--passivbot-dir", default="E:/projects/passivbot")
    p.add_argument("--profile", default="dev")
    p.add_argument("--region", default="ap-northeast-1")
    p.add_argument("--no-wait", action="store_true")
    args = p.parse_args()

    pdir = args.passivbot_dir.replace("\\", "/")
    with tempfile.NamedTemporaryFile(suffix=".zip", delete=False) as tmp:
        zip_path = tmp.name
    try:
        n = stage_zip(pdir, zip_path, args.tag)
        mb = round(os.path.getsize(zip_path) / (1024 * 1024), 2)
        print(f"staged {n} files from {deploy_dir(args.tag)}, {mb} MB")

        print(f"uploading s3://{SRC_BUCKET}/{SRC_KEY}")
        aws(["s3", "cp", zip_path, f"s3://{SRC_BUCKET}/{SRC_KEY}"], args.profile, args.region)

        print(f"starting build {PROJECT} (IMAGE_TAG={args.tag})")
        override = json.dumps([{"name": "IMAGE_TAG", "value": args.tag, "type": "PLAINTEXT"}])
        out = aws(["codebuild", "start-build", "--project-name", PROJECT,
                   "--environment-variables-override", override,
                   "--query", "build.id", "--output", "text"], args.profile, args.region)
        build_id = out.stdout.strip()
        print(f"build id: {build_id}")
    finally:
        os.unlink(zip_path)

    if args.no_wait:
        print("(--no-wait) not polling. Check the CodeBuild console.")
        return 0

    print("waiting for build to finish...")
    for _ in range(150):  # ~50 min cap
        out = aws(["codebuild", "batch-get-builds", "--ids", build_id,
                   "--query", "builds[0].buildStatus", "--output", "text"], args.profile, args.region)
        status = out.stdout.strip()
        if status != "IN_PROGRESS":
            print(f"FINAL: {status}")
            return 0 if status == "SUCCEEDED" else 1
        time.sleep(20)
    print("TIMEOUT still IN_PROGRESS")
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
