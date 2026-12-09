"""Compare main with the latest complete published nightly.

Usage: python3 scripts/nightly-source-gate.py <main SHA> < releases.jsonl
Each line is a GitHub release object, as emitted by gh api --paginate --jq '.[]'.
"""

from datetime import datetime
import json
import re
import subprocess
import sys


# Source comparison policy v1. New paths count as application changes until
# explicitly excluded. Keep packaging, embedded resources and build inputs.
IGNORED_DIRECTORIES = (b"docs/", b".github/assets/")
IGNORED_FILES = {
    b"README.md",
    b"CLAUDE.md",
    b".github/workflows/build.yml",
    b".github/workflows/windows-tests.yml",
    b".github/workflows/android.yml",
    b".github/workflows/ios.yml",
    b"scripts/nightly-gate.sh",
    b"scripts/nightly-release-gate.sh",
    b"scripts/nightly-resolve.sh",
    b"scripts/nightly-catch-up.sh",
    b".github/workflows/nightly-catch-up.yml",
    b"scripts/nightly-gate-test.sh",
    b"scripts/nightly-source-gate.py",
    b"scripts/nightly-source-gate-test.py",
    b"scripts/audit-daemon-client-gaps.sh",
}
NIGHTLY_TAG = re.compile(r"nightly-[0-9]{8}-[0-9a-f]{7}")
PUBLISHED_AT = re.compile(
    r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?"
    r"(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])"
)
REQUIRED_ASSETS = {
    "SHA256SUMS",
    "nightly.json",
    "okena-linux-x64.tar.gz",
    "okena-windows-x64.zip",
    "okena-macos-arm64.zip",
    "okena-macos-x64.zip",
}


def reject_non_json_constant(value):
    raise ValueError(f"{value} is not valid JSON")


def uploaded_asset_names(assets):
    if not isinstance(assets, list):
        raise ValueError("assets must be an array")
    uploaded = set()
    for asset in assets:
        if not isinstance(asset, dict):
            raise ValueError("expected an asset object")
        name = asset.get("name")
        state = asset.get("state")
        if not isinstance(name, str) or not name or not isinstance(state, str) or not state:
            raise ValueError("asset name and state must be nonempty strings")
        if state == "uploaded":
            uploaded.add(name)
    return uploaded


def latest_nightly_tag(lines):
    latest = None
    for line_number, line in enumerate(lines, start=1):
        try:
            record = json.loads(line.decode("utf-8"), parse_constant=reject_non_json_constant)
            if not isinstance(record, dict):
                raise ValueError("expected a release object")
            tag = record["tag_name"]
            draft = record["draft"]
            prerelease = record["prerelease"]
            published_at = record["published_at"]
            assets = uploaded_asset_names(record["assets"])
            if not isinstance(tag, str) or not tag:
                raise ValueError("tag_name must be a nonempty string")
            if not isinstance(draft, bool) or not isinstance(prerelease, bool):
                raise ValueError("draft and prerelease must be booleans")
            if draft and published_at is None:
                continue
            if not isinstance(published_at, str) or not PUBLISHED_AT.fullmatch(published_at):
                raise ValueError("published_at must be a timestamp with a time zone")
            published = datetime.fromisoformat(published_at.replace("Z", "+00:00"))
        except (KeyError, ValueError) as error:
            raise ValueError(f"invalid release record on line {line_number}: {error}") from error

        if draft or not prerelease or not NIGHTLY_TAG.fullmatch(tag) or not REQUIRED_ASSETS <= assets:
            continue
        candidate = (published, tag)
        if latest is None or candidate > latest:
            latest = candidate
    return latest[1] if latest is not None else None


def git(*args):
    result = subprocess.run(["git", *args], capture_output=True, check=False)
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"git {args[0]} failed: {detail or result.returncode}")
    return result.stdout


def resolve_commit(revision):
    return git("rev-parse", "--verify", "--end-of-options", f"{revision}^{{commit}}").decode("ascii").strip()


def application_changed(main_commit, tag):
    git("fetch", "--quiet", "--no-tags", "--depth=1", "origin", f"refs/tags/{tag}")
    nightly_commit = resolve_commit("FETCH_HEAD")
    paths = git(
        "diff", "--name-only", "-z", "--no-relative", "--no-ext-diff", "--no-renames",
        "--ignore-submodules=none", nightly_commit, main_commit, "--",
    )
    return any(
        path and path not in IGNORED_FILES and not path.startswith(IGNORED_DIRECTORIES)
        for path in paths.split(b"\0")
    )


def main(args):
    if len(args) != 1 or not re.fullmatch(r"[0-9a-f]{40}", args[0]):
        raise ValueError("expected one main SHA (40 lowercase hexadecimal digits)")
    main_commit = args[0]
    try:
        if resolve_commit(main_commit) != main_commit:
            raise ValueError("main SHA must identify a commit")
    except RuntimeError as error:
        raise RuntimeError(f"could not resolve main SHA: {error}") from error

    tag = latest_nightly_tag(sys.stdin.buffer)
    if tag is None or application_changed(main_commit, tag):
        print("build")
    else:
        print(f"skip: main has no application changes since {tag}")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, RuntimeError, ValueError) as error:
        print(f"nightly source gate: {error}", file=sys.stderr)
        sys.exit(1)
