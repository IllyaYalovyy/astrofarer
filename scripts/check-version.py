"""Check the Astrofarer version in a ktask candidate or a CI commit range."""

import argparse
from pathlib import Path
import re
import subprocess
import sys
import tomllib


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def read_toml(path, revision=None):
    text = Path(path).read_text() if revision is None else git("show", f"{revision}:{path}")
    return tomllib.loads(text)


def manifest_version(revision=None):
    return read_toml("Cargo.toml", revision)["package"]["version"]


def version_number(version):
    if not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version):
        raise ValueError(f"expected a major.minor.patch version, got {version!r}")
    return tuple(map(int, version.split(".")))


def check_version(base, revision=None):
    previous = manifest_version(base)
    current = manifest_version(revision)
    location = revision or "working tree"
    if version_number(current) <= version_number(previous):
        raise ValueError(
            f"{location}: increase the Astrofarer version in Cargo.toml and Cargo.lock "
            f"(found {current}, must be newer than {previous})"
        )
    packages = read_toml("Cargo.lock", revision)["package"]
    locked = [package["version"] for package in packages if package["name"] == "astrofarer"]
    if locked != [current]:
        raise ValueError(f"{location}: Cargo.lock must record Astrofarer {current}")


def required_part(message):
    """The first version part a commit must increase by its Conventional Commit message."""
    subject = message.partition("\n")[0]
    kind = re.match(r"([a-z]+)(?:\([^)]*\))?(!?):", subject)
    if (kind and kind[2]) or re.search(r"^BREAKING[ -]CHANGE:", message, re.MULTILINE):
        return "major"
    return "minor" if kind and kind[1] == "feat" else "patch"


def check_semantic_version(base, commit):
    check_version(base, commit)
    part = required_part(git("log", "-1", "--format=%B", commit))
    length = {"major": 1, "minor": 2, "patch": 3}[part]
    previous = version_number(manifest_version(base))
    current = version_number(manifest_version(commit))
    if current[:length] <= previous[:length]:
        raise ValueError(
            f"{commit}: this kind of commit needs a new {part} version "
            f"(found {'.'.join(map(str, current))} after {'.'.join(map(str, previous))})"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--worktree", metavar="BASE")
    mode.add_argument("--commits", nargs=2, metavar=("BASE", "TIP"))
    args = parser.parse_args()

    if args.worktree:
        base = git("rev-parse", args.worktree).strip()
        # ktask runs the same check on the clean starting tree and the candidate.
        if git("rev-parse", "HEAD").strip() != base or git("status", "--porcelain"):
            check_version(base)
    else:
        base, tip = args.commits
        for commit in git("rev-list", "--reverse", f"{base}..{tip}", "--").splitlines():
            check_semantic_version(f"{commit}^1", commit)


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Version check failed: {error}")
