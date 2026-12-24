"""Prepare a release, or check and describe the one of a tag."""

import argparse
from datetime import datetime, timezone
from email.utils import format_datetime
from pathlib import Path
import re
import subprocess
import sys
import tomllib

MAINTAINER = "Illya Yalovyy <1623643+IllyaYalovyy@users.noreply.github.com>"
UNRELEASED = "## [Unreleased]\n"


def version_number(version):
    if not re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version):
        raise ValueError(f"expected a major.minor.patch version, got {version!r}")
    return tuple(map(int, version.split(".")))


def current_version():
    return tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]


def section(changelog, heading):
    """The text below the `## ` heading that starts with `heading`."""
    match = re.search(
        rf"^{re.escape(heading)}[^\n]*\n(.*?)(?=^## |\Z)", changelog, re.MULTILINE | re.DOTALL
    )
    return match.group(1).strip() if match else ""


def replace_once(path, old, new):
    text = Path(path).read_text()
    if text.count(old) != 1:
        raise ValueError(f"{path}: expected {old!r} exactly once")
    return Path(path), text.replace(old, new)


def prepare(version):
    old = current_version()
    if version_number(version) <= version_number(old):
        raise ValueError(f"{version} must be newer than {old}")
    if not section(Path("CHANGELOG.md").read_text(), UNRELEASED.strip()):
        raise ValueError("CHANGELOG.md: nothing is listed under Unreleased")
    now = datetime.now(timezone.utc)
    package = 'name = "astrofarer"\nversion = "{}"'
    debian = Path("debian/changelog")
    entry = (
        f"astrofarer ({version}) noble; urgency=medium\n\n"
        f"  * See /CHANGELOG.md in the source for the changes in {version}.\n\n"
        f" -- {MAINTAINER}  {format_datetime(now)}\n\n"
    )
    # All are checked before the first is written
    changes = [
        replace_once("Cargo.toml", package.format(old), package.format(version)),
        replace_once("Cargo.lock", package.format(old), package.format(version)),
        replace_once("CHANGELOG.md", UNRELEASED, f"{UNRELEASED}\n## [{version}] - {now:%Y-%m-%d}\n"),
        (debian, entry + debian.read_text()),
    ]
    for path, text in changes:
        path.write_text(text)
    print(f"Prepared {version}. Review, commit and push it, then push the tag v{version}.")


def notes(tag):
    version = tag.removeprefix("v")
    version_number(version)
    if tag != f"v{version}" or version != current_version():
        raise ValueError(f"tag {tag} does not match version {current_version()} in Cargo.toml")
    subprocess.run(["git", "merge-base", "--is-ancestor", "HEAD", "origin/main"], check=True)
    changes = section(Path("CHANGELOG.md").read_text(), f"## [{version}]")
    if not changes:
        raise ValueError(f"CHANGELOG.md has no section for {version}")
    print(changes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("prepare", help="set the version and date the changelog").add_argument("version")
    commands.add_parser("notes", help="check a tag and print its changes").add_argument("tag")
    args = parser.parse_args()
    if args.command == "prepare":
        prepare(args.version)
    else:
        notes(args.tag)


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Release failed: {error}")
